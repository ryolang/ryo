use ryo_backend::codegen::Codegen;
use ryo_core::compilation::CompilationContext;
use ryo_core::diag::{DiagSink, Severity};
use ryo_core::flow::cleanup::{CleanupPlan, ReleaseStorage};
use ryo_core::flow::fire_points::{FirePoints, FireVerdict};
use ryo_core::flow::{DropPosition, Flow, ValueId};
use ryo_core::ownership::OwnershipSidecar;
use ryo_core::tir::{Tir, TirRef, TirTag};
use ryo_core::types::InternPool;
use tempfile::TempDir;

const LOOP_INOUT_BINDING_CLEANUP: &str = "fn bump(inout value: int):\n\tvalue += 1\n\nfn main():\n\tmut i = 40\n\tmut counter = 0\n\tvalue = \"outer_012345678901234567890123456789\" + \"!\"\n\tfor i in range(0, 2):\n\t\tmut value = \"inner_012345678901234567890123456789\" + int_to_str(i)\n\t\tmut j = 0\n\t\twhile j < 1:\n\t\t\tprint(value)\n\t\t\tprint(\"\\n\")\n\t\t\tj += 1\n\t\tbump(&counter)\n\tbump(&i)\n\tprint(i)\n\tprint(\"\\n\")\n\tprint(counter)\n\tprint(\"\\n\")\n\tprint(value)\n\tprint(\"\\n\")\n";

const CONDITIONAL_INOUT_CLEANUP: &str = r#"fn update(inout value: str):
	value = "updated_012345678901234567890123456789" + "!"
fn run(flag: bool):
	mut value = "original_012345678901234567890123456789" + "?"
	update(&value)
	if flag:
		print("kept\n")
	else:
		value = "other_012345678901234567890123456789" + "?"
	print("done\n")
fn main():
	run(true)
	run(false)
"#;

const SHORT_CIRCUIT_LOCAL_CLEANUP: &str = "fn consume(move value: str) -> bool:\n\treturn true\n\nfn run_and(choice: bool) -> bool:\n\towned = \"and local heap payload that needs cleanup\" + \"!\"\n\treturn choice and consume(owned)\n\nfn run_or(choice: bool) -> bool:\n\towned = \"or local heap payload that needs cleanup\" + \"!\"\n\treturn choice or consume(owned)\n\nfn main():\n\tassert(run_and(false) == false, \"and retained\")\n\tassert(run_and(true), \"and transferred\")\n\tassert(run_or(true), \"or retained\")\n\tassert(run_or(false), \"or transferred\")\n";
const SHORT_CIRCUIT_PARAMETER_CLEANUP: &str = "fn consume(move value: str) -> bool:\n\treturn true\n\nfn run_and(choice: bool, move owned: str) -> bool:\n\treturn choice and consume(owned)\n\nfn run_or(choice: bool, move owned: str) -> bool:\n\treturn choice or consume(owned)\n\nfn main():\n\tassert(run_and(false, \"and retained heap payload\" + \"!\") == false, \"and retained\")\n\tassert(run_and(true, \"and transferred heap payload\" + \"!\"), \"and transferred\")\n\tassert(run_or(true, \"or retained heap payload\" + \"!\"), \"or retained\")\n\tassert(run_or(false, \"or transferred heap payload\" + \"!\"), \"or transferred\")\n";

const DISJOINT_AGGREGATE_PARAMETER_MATCHES: &str = "struct Person:\n\tname: str\n\nfn single(move person: Person) -> str:\n\treturn match true:\n\t\ttrue: person.name\n\t\tfalse: \"single fallback\"\n\nfn disjoint(move person: Person, choice: bool) -> str:\n\tif choice:\n\t\treturn match true:\n\t\t\ttrue: person.name\n\t\t\tfalse: \"then fallback\"\n\treturn match false:\n\t\ttrue: \"else fallback\"\n\t\tfalse: person.name\n\nfn local(choice: bool) -> str:\n\tperson = Person{name=\"local heap payload\" + \"!\"}\n\tif choice:\n\t\treturn match true:\n\t\t\ttrue: person.name\n\t\t\tfalse: \"local then fallback\"\n\treturn match false:\n\t\ttrue: \"local else fallback\"\n\t\tfalse: person.name\n\nfn main():\n\tprint(single(Person{name=\"single heap payload\" + \"!\"}) + \"\\n\")\n\tprint(disjoint(Person{name=\"then heap payload\" + \"!\"}, true) + \"\\n\")\n\tprint(disjoint(Person{name=\"else heap payload\" + \"!\"}, false) + \"\\n\")\n\tprint(local(true) + \"\\n\")\n\tprint(local(false) + \"\\n\")\n";

const BOTH_ARMS_YIELD_PARAMETER: &str = "fn choose(move value: str, choice: bool) -> str:\n\treturn match choice:\n\t\ttrue: value\n\t\tfalse: value\n\nfn main():\n\tprint(choose(\"true heap payload\" + \"!\", true) + \"\\n\")\n\tprint(choose(\"false heap payload\" + \"!\", false) + \"\\n\")\n";

const NESTED_RESEAT_WRITE_OWNER: &str = "fn make(tag: int) -> str:\n\treturn int_to_str(tag) + \" heap payload that needs cleanup\"\n\nfn choose(move p: str, outer: bool, inner: bool):\n\tmut source = p\n\tmut destination = make(0)\n\tif outer:\n\t\tif inner:\n\t\t\tdestination = source\n\t\tsource = make(1)\n\nfn main():\n\tchoose(\"outer and inner\" + \"!\", true, true)\n\tchoose(\"outer without inner\" + \"!\", true, false)\n\tchoose(\"inner without outer\" + \"!\", false, true)\n\tchoose(\"neither branch\" + \"!\", false, false)\n";

const NOMINAL_IDENTITY_SMOKE: &str = r#"struct Point:
	value: int
enum Choice:
	Number(int)
errors Io:
	Failed(str)
fn inferred(flag: bool) -> !int:
	if flag:
		return Io.Failed("bad")
	return 7
fn main():
	point = Point{value=7}
	choice = Choice.Number(point.value)
	match choice:
		Number(value): print(int_to_str(value) + "\n")
	first = inferred(false) catch:
		Io.Failed(message): 1
	second = inferred(true) catch:
		Io.Failed(message): 2
	print(int_to_str(first) + "\n")
	print(int_to_str(second) + "\n")
	text = b"\xff".to_str() catch:
		Utf8Error(_): "utf8-error"
	print(text + "\n")
"#;

const ERROR_FAMILY_WIDENING_SMOKE: &str = r#"errors Io:
	Failed(str)
errors Net:
	Other
fn inner() -> Io!str:
	return Io.Failed("bad")
fn explicit() -> (Io.Failed)!str:
	return "explicit"
fn outer(flag: bool) -> (Io | Net)!str:
	if flag:
		return "ok"
	return try inner()
fn take(move value: (Io.Failed)!str) -> str:
	return value catch:
		Io.Failed(message): message
fn error_alias() -> Io!str:
	return Io.Failed("disk")
errors Single:
	A(int)
fn payload(value: Single) -> int:
	return match value:
		Single.A(item): item
fn singleton_family() -> Single:
	return Single.A(9)
fn family_union() -> Single!int:
	return 1
fn member_union() -> Single.A!int:
	return 2
fn forward_pair(value: (Single!int, int)) -> (Single.A!int, int):
	return value
fn take_value(value: {value: Single.A!int}) -> int:
	return value.value catch:
		Single.A(_): 0
fn take_pair(value: (Single.A!int, int)) -> int:
	return unwrap(value.0) + value.1
fn member_first() -> !int:
	return match true:
		true: member_union()
		false: family_union()
fn alias_first() -> !int:
	return match true:
		true: family_union()
		false: member_union()
fn unwrap(value: Single.A!int) -> int:
	return value catch:
		Single.A(_): 0
fn overwrite(inout value: Single.A!int):
	value = 2
fn overwrite_alias(inout value: Single!int):
	value = 4
fn member_error() -> Single.A!int:
	return Single.A(7)
fn family_error() -> Single!int:
	return Single.A(8)
fn member_error_first(flag: bool) -> !int:
	return match flag:
		true: member_error()
		false: family_error()
fn family_error_first(flag: bool) -> !int:
	return match flag:
		true: family_error()
		false: member_error()
fn unwrap_payload(value: Single.A!int) -> int:
	return value catch:
		Single.A(item): item
fn alias_struct_success() -> Single!{value: Single!int}:
	return {value = family_union()}
fn forward_success() -> Single.A!{value: Single.A!int}:
	return alias_struct_success()
fn unwrap_success(value: Single.A!{value: Single.A!int}) -> Single.A!int:
	return (try value).value
errors Ordered:
	Z(str)
	A(int)
fn ordered_z() -> (Ordered.Z | Ordered.A)!str:
	return Ordered.Z("z")
fn ordered_a() -> (Ordered.A | Ordered.Z)!str:
	return Ordered.A(7)
fn take_ordered(move value: Ordered) -> str:
	return match value:
		Ordered.Z(text): text
		Ordered.A(number): int_to_str(number)
fn call_ordered_z() -> str:
	return ordered_z() catch as err:
		take_ordered(err)
fn call_ordered_a() -> str:
	return ordered_a() catch as err:
		take_ordered(err)
fn main():
	good = outer(true) catch:
		Io.Failed(message): "error"
		Net.Other: "other"
	print(good + "\n")
	message = outer(false) catch:
		Io.Failed(message): message
		Net.Other: "other"
	print(message + "\n")
	print("done\n")
	print(int_to_str(payload(Single.A(42))) + "\n")
	joined = match true:
		true: inner()
		false: explicit()
	print(joined catch:
		Io.Failed(message): message
	)
	print("\n")
	print(take(error_alias()) + "\n")
	print(call_ordered_z() + "\n")
	print(call_ordered_a() + "\n")
	singleton = singleton_family()
	first = match true:
		true: singleton
		false: Single.A(9)
	second = match true:
		true: Single.A(9)
		false: singleton
	print(int_to_str(payload(first)) + "\n")
	print(int_to_str(payload(second)) + "\n")
	first_pair = match true:
		true: {value = family_union()}
		false: {value = member_union()}
	second_pair = match true:
		true: {value = member_union()}
		false: {value = family_union()}
	print(int_to_str(take_value(first_pair)) + "\n")
	print(int_to_str(take_value(second_pair)) + "\n")
	print(int_to_str(take_pair(forward_pair((family_union(), 3)))) + "\n")
	print(int_to_str(unwrap(member_first())) + "\n")
	print(int_to_str(unwrap(alias_first())) + "\n")
	mut input = family_union()
	overwrite(&input)
	print(int_to_str(unwrap(input)) + "\n")
	mut explicit_input = member_union()
	overwrite_alias(&explicit_input)
	print(int_to_str(unwrap(explicit_input)) + "\n")
	print(int_to_str(unwrap_payload(member_error_first(true))) + "\n")
	print(int_to_str(unwrap_payload(member_error_first(false))) + "\n")
	print(int_to_str(unwrap_payload(family_error_first(true))) + "\n")
	print(int_to_str(unwrap_payload(family_error_first(false))) + "\n")
	print(int_to_str(unwrap(unwrap_success(forward_success()))) + "\n")
	mut inout_member = member_union()
	overwrite_alias(&inout_member)
	print(int_to_str(unwrap(inout_member)) + "\n")
"#;

type BindingArtifacts = (Vec<Tir>, Vec<Flow>, CompilationContext, OwnershipSidecar);

fn binding_execution_artifacts(source: &str, optimized: bool) -> BindingArtifacts {
    let mut context = CompilationContext::new();
    let source_id = context.register_source(std::path::PathBuf::from("binding.ryo"), source.into());
    let (program, parse_diags) = {
        let (registered, pool) = context.source_and_pool_mut(source_id).expect("source");
        ryo_frontend::parse::parse_source(registered, pool).expect("parse")
    };
    assert!(
        parse_diags
            .iter()
            .all(|diag| diag.severity != Severity::Error),
        "parse diagnostics: {parse_diags:?}"
    );
    let uir = ryo_frontend::astgen::generate(&program, context.pool_mut(), &mut DiagSink::new());
    let mut sema_sink = DiagSink::new();
    let tirs = ryo_frontend::sema::analyze(
        &uir,
        &mut sema_sink,
        source,
        std::path::Path::new("binding.ryo"),
        &mut context,
    );
    assert!(!sema_sink.has_errors(), "sema: {sema_sink:?}");
    let flows: Vec<_> = tirs
        .iter()
        .map(|tir| Flow::build(tir, context.pool()))
        .collect();
    let cleanup = if optimized {
        ryo_frontend::ownership::check(&tirs, &flows, context.pool(), &mut DiagSink::new())
    } else {
        ryo_frontend::ownership::check_without_optimizations(
            &tirs,
            &flows,
            context.pool(),
            &mut DiagSink::new(),
        )
        .expect("unoptimized cleanup")
    };
    (tirs, flows, context, cleanup)
}

fn require_inner_loop_exit_cleanup(
    tirs: &[Tir],
    flows: &[Flow],
    pool: &mut InternPool,
    sidecar: &OwnershipSidecar,
) -> Result<(), String> {
    let main = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "main")
        .ok_or_else(|| "main body missing".to_string())?;
    let tir = &tirs[main];
    let flow = &flows[main];
    let cleanup = sidecar
        .function(tirs[main].decl)
        .expect("main cleanup artifact");
    let plan = CleanupPlan::resolve(flow, cleanup, pool)?;
    let value_name = pool.intern_str("value");
    let declarations: Vec<_> = tir
        .instructions
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, inst)| inst.tag == TirTag::VarDecl)
        .map(|(index, _)| {
            let declaration = TirRef::from_raw(index as u32);
            let view = tir.var_decl_view(declaration);
            (declaration, view.id, view.initializer)
        })
        .filter(|(_, id, _)| tir.binding_name(*id) == value_name)
        .collect();
    if declarations.len() != 2 {
        return Err(format!(
            "expected outer and inner value declarations, got {}",
            declarations.len()
        ));
    }
    let (_, outer_id, outer_initializer) = declarations[0];
    let (_, inner_id, inner_initializer) = declarations[1];
    if outer_id == inner_id {
        return Err("same-spelled declarations share a BindingId".into());
    }
    let outer_place = flow
        .resolve(outer_id)
        .ok_or_else(|| "outer binding has no Flow place".to_string())?;
    let inner_place = flow
        .resolve(inner_id)
        .ok_or_else(|| "inner binding has no Flow place".to_string())?;
    if outer_place == inner_place {
        return Err("same-spelled bindings share a Flow place".into());
    }
    let loop_inst = tir
        .instructions
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, inst)| inst.tag == TirTag::WhileLoop)
        .map(|(index, _)| TirRef::from_raw(index as u32))
        .ok_or_else(|| "nested loop missing".to_string())?;
    let inner_drop = cleanup
        .drops
        .iter()
        .position(|drop| {
            drop.target == inner_initializer
                && matches!(
                    drop.position,
                    DropPosition::AfterStep { inst } if inst == loop_inst
                )
        })
        .ok_or_else(|| {
            format!(
                "inner binding has no cleanup at loop exit: init={inner_initializer:?} loop={loop_inst:?} drops={:?}",
                cleanup.drops
            )
        })?;
    let inner: Vec<_> = plan
        .releases_for(inner_drop)
        .map(|release| release.storage)
        .collect();
    if inner != [ReleaseStorage::Binding(inner_place)] {
        return Err("inner loop-exit release resolves to the wrong binding".into());
    }
    let outer_drop = cleanup
        .drops
        .iter()
        .position(|drop| {
            drop.target == outer_initializer
                && drop.position.anchor_inst() != Some(ValueId::from_tir(loop_inst))
        })
        .ok_or_else(|| "outer binding has no later cleanup".to_string())?;
    if outer_drop == inner_drop {
        return Err("inner and outer cleanup entries are conflated".into());
    }
    let outer: Vec<_> = plan
        .releases_for(outer_drop)
        .map(|release| release.storage)
        .collect();
    if outer != [ReleaseStorage::Binding(outer_place)] {
        return Err("outer later release resolves to the wrong binding".into());
    }
    let final_read = tir
        .instructions
        .iter()
        .enumerate()
        .skip(1)
        .rev()
        .find_map(|(index, inst)| match inst.data {
            ryo_core::tir::TirData::Var(id) if id == outer_id => {
                Some(TirRef::from_raw(index as u32))
            }
            _ => None,
        })
        .ok_or_else(|| "outer binding has no final read".to_string())?;
    let read_block = flow
        .step_block_of(final_read)
        .ok_or_else(|| "final outer read has no Flow step".to_string())?;
    let read_step = flow
        .step_index_of(final_read)
        .ok_or_else(|| "final outer read has no Flow ordinal".to_string())?;
    let read_ordinal = read_step - flow.blocks[read_block.0 as usize].steps_start;
    let read_rank = flow
        .forward_order()
        .position(|block| block == read_block)
        .ok_or_else(|| "final outer read block is not in forward order".to_string())?;
    let release_points = match FirePoints::new(flow).resolve(cleanup.drops[outer_drop].position) {
        FireVerdict::Resolved(point) => vec![point],
        FireVerdict::ResolvedPerArm(points) if !points.is_empty() => points,
        verdict => {
            return Err(format!(
                "outer release has no exact resolved fire point after final outer read: {verdict:?}"
            ));
        }
    };
    for point in release_points {
        let follows_read = if point.block == read_block {
            point.ordinal > read_ordinal
        } else {
            flow.forward_order()
                .position(|block| block == point.block)
                .is_some_and(|release_rank| release_rank > read_rank)
        };
        if !follows_read {
            return Err(format!(
                "outer release must resolve after final outer read {final_read:?}; read=({read_block:?}, {read_ordinal}), release=({:?}, {})",
                point.block, point.ordinal
            ));
        }
    }
    Ok(())
}

#[test]
fn loop_exit_cleanup_releases_inner_binding_at_loop_exit() {
    for optimized in [true, false] {
        let (tirs, flows, mut context, cleanup) =
            binding_execution_artifacts(LOOP_INOUT_BINDING_CLEANUP, optimized);
        let pool = context.pool_mut();
        require_inner_loop_exit_cleanup(&tirs, &flows, pool, &cleanup)
            .unwrap_or_else(|error| panic!("optimized={optimized}: {error}"));
    }
}

#[test]
fn outer_cleanup_assertion_rejects_release_before_final_read() {
    for optimized in [true, false] {
        let (tirs, flows, mut context, mut cleanup) =
            binding_execution_artifacts(LOOP_INOUT_BINDING_CLEANUP, optimized);
        let pool = context.pool_mut();
        let main = tirs
            .iter()
            .position(|tir| pool.str(tir.name) == "main")
            .expect("main body");
        let tir = &tirs[main];
        let value_name = pool.intern_str("value");
        let (outer_id, outer_initializer) = tir
            .instructions
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, inst)| inst.tag == TirTag::VarDecl)
            .map(|(index, _)| tir.var_decl_view(TirRef::from_raw(index as u32)))
            .filter(|view| tir.binding_name(view.id) == value_name)
            .map(|view| (view.id, view.initializer))
            .next()
            .expect("outer declaration");
        let final_read = tir
            .instructions
            .iter()
            .enumerate()
            .skip(1)
            .rev()
            .find_map(|(index, inst)| match inst.data {
                ryo_core::tir::TirData::Var(id) if id == outer_id => {
                    Some(TirRef::from_raw(index as u32))
                }
                _ => None,
            })
            .expect("final outer read");
        cleanup
            .function_mut(tirs[main].decl)
            .unwrap()
            .drops
            .iter_mut()
            .find(|drop| drop.target == outer_initializer)
            .expect("outer release")
            .position = DropPosition::BeforeStep {
            inst: ValueId::from_tir(final_read),
        };
        cleanup.function_mut(tirs[main].decl).unwrap().seal();
        let error = require_inner_loop_exit_cleanup(&tirs, &flows, pool, &cleanup)
            .expect_err("predicate accepted a release before the final outer read");
        assert!(error.contains("after final outer read"), "{error}");
    }
}

const SHADOWED_LITERAL_CLEANUP: &str = "fn main():\n\tvalue = \"outer\"\n\tif true:\n\t\tmut value = \"inner\"\n\t\tprint(value)\n\t\tprint(\"\\n\")\n\tprint(value)\n\tprint(\"\\n\")\n";
const SHADOWED_HEAP_CLEANUP: &str = "fn main():\n\tvalue = \"outer_012345678901234567890123456789\" + \"!\"\n\tfor i in range(0, 1):\n\t\tmut value = \"inner_012345678901234567890123456789\" + \"?\"\n\t\tprint(value)\n\t\tprint(\"\\n\")\n\tprint(value)\n\tprint(\"\\n\")\n";
const DUPLICATE_MOVE_PARAMS: &str = "fn dup(move x: str, x: str):\n\treturn\n\nfn main():\n\tdup(\"first_012345678901234567890123456789\" + \"!\", \"second_012345678901234567890123456789\" + \"?\")\n\tprint(\"ok\\n\")\n";
const DUPLICATE_MOVE_INOUT_PARAMS: &str = "fn dup(move x: str, inout x: str):\n\treturn\n\nfn main():\n\tmut second = \"second_012345678901234567890123456789\" + \"?\"\n\tdup(\"first_012345678901234567890123456789\" + \"!\", &second)\n\tprint(second)\n\tprint(\"\\n\")\n";

fn execute_binding_mode(source: &str, mode: &str) {
    let optimized = mode.ends_with("opt") && !mode.ends_with("unopt");
    let (tirs, flows, context, cleanup) = binding_execution_artifacts(source, optimized);
    let pool = context.pool();
    if mode.starts_with("jit") {
        let mut jit = Codegen::new_jit_with_optimizations(optimized).expect("JIT initialization");
        let (main, _) = jit
            .compile(&tirs, &flows, pool, &cleanup, false)
            .expect("JIT emission");
        assert_eq!(jit.execute(main, &[]).expect("JIT execution"), 0);
        return;
    }

    let temp = TempDir::new().expect("AOT tempdir");
    let mut aot = Codegen::new_aot_with_optimizations(target_lexicon::Triple::host(), optimized)
        .expect("AOT initialization");
    aot.compile(&tirs, &flows, pool, &cleanup, false)
        .expect("AOT emission");
    let object = temp.path().join(if cfg!(windows) {
        "binding.obj"
    } else {
        "binding.o"
    });
    std::fs::write(&object, aot.finish().expect("object emission")).expect("write object");
    let executable = temp
        .path()
        .join(format!("binding{}", std::env::consts::EXE_SUFFIX));
    let (runtime, runtime_lock) =
        ryo_backend::runtime_lib::extract_runtime_to_cache().expect("runtime archive");
    ryo_backend::linker::link_executable(
        &object,
        &executable,
        &runtime,
        ryo_backend::linker::LinkMode::Musl,
    )
    .expect("AOT link");
    drop(runtime_lock);
    let run = std::process::Command::new(executable)
        .output()
        .expect("run AOT binary");
    assert!(
        run.status.success(),
        "AOT execution failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    use std::io::Write as _;
    std::io::stdout()
        .write_all(&run.stdout)
        .expect("forward stdout");
}

fn run_binding_execution_child(case: usize) -> bool {
    let Ok(selected) = std::env::var("RYO_BINDING_EXECUTION_CASE") else {
        return false;
    };
    if selected != case.to_string() {
        return false;
    }
    let mode = std::env::var("RYO_BINDING_EXECUTION_MODE").expect("execution mode");
    let source = match case {
        0 => SHADOWED_LITERAL_CLEANUP,
        1 => SHADOWED_HEAP_CLEANUP,
        2 => LOOP_INOUT_BINDING_CLEANUP,
        3 => DUPLICATE_MOVE_PARAMS,
        4 => DUPLICATE_MOVE_INOUT_PARAMS,
        5 => CONDITIONAL_INOUT_CLEANUP,
        6 => NOMINAL_IDENTITY_SMOKE,
        7 => ERROR_FAMILY_WIDENING_SMOKE,
        8 => SHORT_CIRCUIT_LOCAL_CLEANUP,
        9 => SHORT_CIRCUIT_PARAMETER_CLEANUP,
        10 => DISJOINT_AGGREGATE_PARAMETER_MATCHES,
        11 => BOTH_ARMS_YIELD_PARAMETER,
        12 => NESTED_RESEAT_WRITE_OWNER,
        _ => return false,
    };
    execute_binding_mode(source, &mode);
    true
}

fn libtest_success_trailer_len(trailer: &str) -> Option<usize> {
    let rest =
        trailer.strip_prefix("\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")?;
    let (result, remainder) = rest.split_once("s\n\n")?;
    let (filtered, seconds) = result.split_once(" filtered out; finished in ")?;
    if filtered.parse::<usize>().is_err() || seconds.parse::<f64>().is_err() {
        return None;
    }
    Some(trailer.len() - remainder.len())
}

fn binding_program_output<'a>(captured: &'a str, test_name: &str) -> Result<&'a str, String> {
    let output = captured
        .trim_start_matches(['\r', '\n'])
        .strip_prefix("running 1 test\n")
        .ok_or_else(|| "missing single-test libtest header".to_string())?;
    let success_marker = format!("test {test_name} ... ok");
    let mut wrappers = output.match_indices(&success_marker).filter(|(index, _)| {
        libtest_success_trailer_len(&output[index + success_marker.len()..]).is_some()
    });
    let (wrapper, _) = wrappers
        .next()
        .ok_or_else(|| "missing valid libtest success wrapper".to_string())?;
    if wrappers.next().is_some() {
        return Err("multiple valid libtest success wrappers".into());
    }
    let trailer = &output[wrapper + success_marker.len()..];
    if libtest_success_trailer_len(trailer) != Some(trailer.len()) {
        return Err("output follows the libtest success trailer".into());
    }
    Ok(&output[..wrapper])
}

#[test]
fn stdout_parser_preserves_marker_like_program_output() {
    let marker = "test sample ... ok";
    let trailer = "\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.00s\n\n";
    let program = format!("{marker}\nactual\n");
    let captured = format!("running 1 test\n{program}{marker}{trailer}");
    assert_eq!(
        binding_program_output(&captured, "sample"),
        Ok(program.as_str())
    );
}

#[test]
fn stdout_parser_rejects_missing_duplicate_and_invalid_wrappers() {
    let marker = "test sample ... ok";
    let trailer = "\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.00s\n\n";
    assert!(binding_program_output("running 1 test\nactual\n", "sample").is_err());
    let duplicate = format!("running 1 test\n{marker}{trailer}actual\n{marker}{trailer}");
    assert!(binding_program_output(&duplicate, "sample").is_err());
    let invalid = format!("running 1 test\nactual\n{marker}\n\nnot a result trailer\n");
    assert!(binding_program_output(&invalid, "sample").is_err());
    let trailing = format!("running 1 test\nactual\n{marker}{trailer}extra\n");
    assert!(binding_program_output(&trailing, "sample").is_err());
}

fn assert_binding_execution_matrix(test_name: &str, case: usize, expected: &str) {
    for mode in ["jit-opt", "jit-unopt", "aot-opt", "aot-unopt"] {
        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args([test_name, "--exact", "--nocapture", "--test-threads=2"])
            .env("RYO_BINDING_EXECUTION_CASE", case.to_string())
            .env("RYO_BINDING_EXECUTION_MODE", mode)
            .output()
            .expect("spawn binding execution child");
        assert!(
            output.status.success(),
            "{mode} case {case} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let captured = String::from_utf8_lossy(&output.stdout);
        let program_output = binding_program_output(&captured, test_name)
            .expect("successful libtest wrapper around program output");
        assert_eq!(program_output, expected, "{mode} case {case} stdout");
    }
}

#[test]
fn shadowed_owned_value_cleanup_matches_optimized_and_unoptimized() {
    if run_binding_execution_child(0) || run_binding_execution_child(1) {
        return;
    }
    assert_binding_execution_matrix(
        "shadowed_owned_value_cleanup_matches_optimized_and_unoptimized",
        0,
        "inner\nouter\n",
    );
    assert_binding_execution_matrix(
        "shadowed_owned_value_cleanup_matches_optimized_and_unoptimized",
        1,
        "inner_012345678901234567890123456789?\nouter_012345678901234567890123456789!\n",
    );
}

#[test]
fn loop_exit_and_inout_writeback_preserve_binding_identity() {
    if run_binding_execution_child(2) {
        return;
    }
    assert_binding_execution_matrix(
        "loop_exit_and_inout_writeback_preserve_binding_identity",
        2,
        "inner_0123456789012345678901234567890\ninner_0123456789012345678901234567891\n41\n2\nouter_012345678901234567890123456789!\n",
    );
}

#[test]
fn duplicate_parameter_modes_preserve_cleanup_identity() {
    if run_binding_execution_child(3) || run_binding_execution_child(4) {
        return;
    }
    assert_binding_execution_matrix(
        "duplicate_parameter_modes_preserve_cleanup_identity",
        3,
        "ok\n",
    );
    assert_binding_execution_matrix(
        "duplicate_parameter_modes_preserve_cleanup_identity",
        4,
        "second_012345678901234567890123456789?\n",
    );
}

#[test]
fn branch_exit_cleanup_releases_current_inout_storage() {
    for optimized in [true, false] {
        let (tirs, flows, context, mut cleanup) =
            binding_execution_artifacts(CONDITIONAL_INOUT_CLEANUP, optimized);
        let pool = context.pool();
        let run = tirs
            .iter()
            .position(|tir| pool.str(tir.name) == "run")
            .expect("run body");
        let tir = &tirs[run];
        let flow = &flows[run];
        let cleanup = cleanup
            .function_mut(tirs[run].decl)
            .expect("run cleanup artifact");
        let plan = CleanupPlan::resolve(flow, cleanup, pool).expect("cleanup plan");
        let home = flow
            .steps
            .iter()
            .find_map(|step| step.facts.write.map(|write| write.place))
            .expect("local binding home");
        let edge_releases: Vec<_> = plan
            .releases
            .iter()
            .filter(|release| matches!(release.position, DropPosition::PreTerminator { .. }))
            .map(|release| release.storage)
            .collect();
        assert_eq!(edge_releases, [ReleaseStorage::Binding(home)]);

        let flag = flow.resolve(tir.params[0].id).expect("flag binding");
        let edge = cleanup
            .drops
            .iter_mut()
            .find(|drop| matches!(drop.position, DropPosition::PreTerminator { .. }))
            .expect("branch exit drop");
        edge.binding = Some(flag);
        cleanup.seal();
        let error = CleanupPlan::resolve(flow, cleanup, pool)
            .err()
            .expect("a drop may not point to a different binding");
        assert!(error.contains("does not belong"), "{error}");
    }
}

#[test]
fn branch_exit_cleanup_after_inout_runs_in_jit_and_aot() {
    if run_binding_execution_child(5) {
        return;
    }
    assert_binding_execution_matrix(
        "branch_exit_cleanup_after_inout_runs_in_jit_and_aot",
        5,
        "kept\ndone\ndone\n",
    );
}

#[test]
fn nominal_identity_execution_matches_optimized_and_unoptimized() {
    if run_binding_execution_child(6) {
        return;
    }
    assert_binding_execution_matrix(
        "nominal_identity_execution_matches_optimized_and_unoptimized",
        6,
        "7\n7\n2\nutf8-error\n",
    );
}

#[test]
fn error_family_widening_execution_matches_optimized_and_unoptimized() {
    if run_binding_execution_child(7) {
        return;
    }
    assert_binding_execution_matrix(
        "error_family_widening_execution_matches_optimized_and_unoptimized",
        7,
        "ok\nbad\ndone\n42\nbad\ndisk\nz\n7\n9\n9\n1\n2\n4\n2\n1\n2\n4\n7\n8\n8\n7\n1\n4\n",
    );
}

#[test]
fn short_circuit_local_rhs_moves_execute_in_jit_and_aot() {
    if run_binding_execution_child(8) {
        return;
    }
    assert_binding_execution_matrix(
        "short_circuit_local_rhs_moves_execute_in_jit_and_aot",
        8,
        "",
    );
}

#[test]
fn short_circuit_parameter_rhs_moves_execute_in_jit_and_aot() {
    if run_binding_execution_child(9) {
        return;
    }
    assert_binding_execution_matrix(
        "short_circuit_parameter_rhs_moves_execute_in_jit_and_aot",
        9,
        "",
    );
}

#[test]
fn disjoint_aggregate_parameter_matches_execute_in_jit_and_aot() {
    if run_binding_execution_child(10) {
        return;
    }
    assert_binding_execution_matrix(
        "disjoint_aggregate_parameter_matches_execute_in_jit_and_aot",
        10,
        "single heap payload!\nthen heap payload!\nelse heap payload!\nlocal heap payload!\nlocal heap payload!\n",
    );
}

#[test]
fn both_arms_yielding_parameter_execute_in_jit_and_aot() {
    if run_binding_execution_child(11) {
        return;
    }
    assert_binding_execution_matrix(
        "both_arms_yielding_parameter_execute_in_jit_and_aot",
        11,
        "true heap payload!\nfalse heap payload!\n",
    );
}

#[test]
fn nested_reseat_write_owner_executes_all_branch_combinations() {
    if run_binding_execution_child(12) {
        return;
    }
    assert_binding_execution_matrix(
        "nested_reseat_write_owner_executes_all_branch_combinations",
        12,
        "",
    );
}
