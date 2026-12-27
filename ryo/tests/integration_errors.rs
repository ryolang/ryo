mod common;
use common::*;

use std::process::Command;
use tempfile::TempDir;

const ERROR_RETURN: &str = "error NotFound\n\nfn fail() -> NotFound!int:\n\treturn NotFound\n\nfn main():\n\tresult = fail()\n\tprint(\"ok\\n\")\n";

#[test]
fn error_return_constructs_and_runs_jit() {
    assert_ryo_output("error_return_jit.ryo", ERROR_RETURN, "ok\n");
}

#[test]
fn unqualified_catch_and_local_bindings_resolve_jit() {
    assert_ryo_output(
        "unqualified_catch_and_local_bindings",
        "error NotFound\n\nfn fail() -> NotFound!int:\n\treturn NotFound\n\nfn identity(value: int) -> int:\n\treturn value\n\nfn main():\n\tcaught = fail() catch as err:\n\t\tmatch err:\n\t\t\tNotFound: 0\n\t\t\t_: 1\n\tprint(caught)\n\tprint(\"\\n\")\n\tprint(identity(7))\n\tprint(\"\\n\")\n",
        "0\n7\n",
    );
}

#[test]
fn error_return_constructs_and_runs_aot() {
    let temp_dir = TempDir::new().expect("temp");
    let test_file = create_test_file(temp_dir.path(), "error_return_aot.ryo", ERROR_RETURN);
    let build = run_ryo_build(&test_file, temp_dir.path());
    assert!(
        build.status.success(),
        "ryo build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(exe_path(temp_dir.path(), "error_return_aot"))
        .output()
        .expect("run AOT error-return binary");
    assert!(
        run.status.success(),
        "AOT binary failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "ok\n");
}

#[test]
fn rejected_missing_parens_span_renders_without_internal_error() {
    let src = "fn main():\n\tx = obj.field 1\n";
    let temp_dir = TempDir::new().expect("temp");
    let test_file = create_test_file(temp_dir.path(), "rejected_missing_parens.ryo", src);
    let output = run_ryo_command(&["run", "rejected_missing_parens.ryo"], &test_file)
        .expect("run rejected missing-parens source");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("E0100"), "unexpected diagnostics: {stderr}");
    assert!(
        !stderr.contains("internal compiler error"),
        "invalid rejected-token span: {stderr}"
    );
}

#[test]
fn lowercase_error_declaration_has_only_the_targeted_diagnostic() {
    let src = "error timeout\nfn main():\n\tvalue = timeout\n\tother = timeout()\n\tprint(value)\n\tprint(other)\n";
    let temp_dir = TempDir::new().expect("temp");
    let test_file = create_test_file(temp_dir.path(), "lowercase_error.ryo", src);
    let output = run_ryo_command(&["run", "lowercase_error.ryo"], &test_file)
        .expect("run lowercase error declaration");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr
            .matches("error declaration names must use PascalCase")
            .count(),
        1,
        "unexpected diagnostics: {stderr}"
    );
    assert!(stderr.contains(":1:7"), "wrong diagnostic span: {stderr}");
    assert!(!stderr.contains("undefined"), "cascading error: {stderr}");
}

#[test]
fn valid_error_name_field_access_keeps_undefined_variable_diagnostic() {
    let src = "error Timeout\nfn main():\n\tvalue = Timeout.unknown\n\tprint(value)\n";
    let temp_dir = TempDir::new().expect("temp");
    let test_file = create_test_file(temp_dir.path(), "error_field_access.ryo", src);
    let output = run_ryo_command(&["run", "error_field_access.ryo"], &test_file)
        .expect("run valid error field access");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("undefined variable: 'Timeout'").count(),
        1,
        "missing UndefinedVariable diagnostic: {stderr}"
    );
    assert!(stderr.contains("E0010"), "wrong diagnostic code: {stderr}");
    assert!(
        !stderr.contains("PascalCase"),
        "valid declaration must not be rejected: {stderr}"
    );
}

const ERROR_HANDLING_EXAMPLE: &str = include_str!("../../examples/error_handling.ryo");
const ERROR_REFERENCE: &str = include_str!("../../landing/reference/index.html");

#[test]
fn flagship_error_example_uses_the_shared_handler_and_preserves_output() {
    let error_example = ERROR_HANDLING_EXAMPLE.replace("\r\n", "\n");
    let error_reference = ERROR_REFERENCE.replace("\r\n", "\n");
    assert!(error_example.contains("user = load_user(42) catch as err:"));
    assert!(error_example.contains("missing = load_user(0) catch:"));
    for guidance in [
        "# Use try to propagate the error.",
        "# Use bare catch: when no shared binding is needed.",
        "# Use catch as err: for shared message or log access.",
        "# Use nested match only for compatibility or specialized handling.",
    ] {
        assert!(
            error_example.contains(guidance),
            "missing source decision guidance {guidance:?}"
        );
    }
    assert!(
        error_example.contains("invalid = load_user(-1) catch as err:\n\t\terr.message()"),
        "the third example must use the ordinary shared-error handler"
    );
    assert!(
        error_reference.contains("invalid = load_user(-1) catch as err:\n\t\terr.message()"),
        "the landing example must match the source example"
    );
    for guidance in [
        "<code>try</code> to propagate",
        "<code>catch:</code> when no shared binding is needed",
        "<code>catch as err:</code> for shared message or log access",
        "nested match only for compatibility or specialized handling",
    ] {
        assert!(
            error_reference.contains(guidance),
            "missing decision guidance {guidance:?}"
        );
    }
    assert_ryo_output(
        "error_handling_example_jit.ryo",
        &error_example,
        "user_42\nNotFound\nid must be non-negative\n",
    );
}

#[test]
fn error_reference_covers_named_construction_and_message_rules() {
    let error_reference = ERROR_REFERENCE.replace("\r\n", "\n");
    for required in [
        "error HttpError(status: int, message: str)",
        "HttpError(status=404, message=\"not found\")",
        "Unit errors use the error name",
        "A payload whose only field is a string uses that field’s value.",
        "A string field named <code>message</code> takes precedence",
        "Other payloads use debug formatting, including multi-field payloads without a string <code>message</code> field",
    ] {
        assert!(
            error_reference.contains(required),
            "missing error reference content {required:?}"
        );
    }
    let src = r#"error HttpError(status: int, message: str)
fn main():
	err = HttpError(status=404, message="not found")
	print(err.message() + "\n")
"#;
    assert_ryo_output("named_error_reference_jit.ryo", src, "not found\n");
}

#[test]
fn active_union_alternatives_widen_with_heap_payload_jit() {
    let pad = "a".repeat(40);
    let src = format!(
        "error A(str)\nerror B(int)\n\
         fn narrow(fail: bool) -> A!int:\n\tif fail:\n\t\treturn A(int_to_str(7) + \"{pad}\")\n\treturn 7\n\
         fn widen(fail: bool) -> (A | B)!int:\n\tresult: A!int = narrow(fail)\n\treturn result\n\
         fn main():\n\tok = widen(false)\n\terr = widen(true)\n\tprint(\"ok\\n\")\n"
    );
    assert_ryo_output("error_widening_jit.ryo", &src, "ok\n");
}

#[test]
fn void_success_return_runs_jit() {
    let src = "error A\nfn succeed() -> A!void:\n\treturn\nfn main():\n\tresult = succeed()\n\tprint(\"ok\\n\")\n";
    assert_ryo_output("error_void_success_jit.ryo", src, "ok\n");
}

const DECLARED_ERROR_MATCH: &str = "error NotFound(str)\n\
     fn main():\n\terr = NotFound(int_to_str(7) + \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\")\n\tmatch err:\n\t\tNotFound(message): print(message)\n";
const DECLARED_ERROR_MATCH_OUTPUT: &str = "7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn declared_error_match_moves_heap_payload_jit() {
    assert_ryo_output(
        "declared_error_match_jit.ryo",
        DECLARED_ERROR_MATCH,
        DECLARED_ERROR_MATCH_OUTPUT,
    );
}

#[test]
fn declared_error_match_moves_heap_payload_aot() {
    let temp_dir = TempDir::new().expect("temp");
    let test_file = create_test_file(
        temp_dir.path(),
        "declared_error_match_aot.ryo",
        DECLARED_ERROR_MATCH,
    );
    let build = run_ryo_build(&test_file, temp_dir.path());
    assert!(
        build.status.success(),
        "ryo build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(exe_path(temp_dir.path(), "declared_error_match_aot"))
        .output()
        .expect("run AOT declared-error match binary");
    assert!(
        run.status.success(),
        "AOT binary failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        DECLARED_ERROR_MATCH_OUTPUT
    );
}

fn assert_aot_output(name: &str, src: &str, expected: &str) {
    let temp_dir = TempDir::new().expect("temp");
    let test_file = create_test_file(temp_dir.path(), &format!("{name}.ryo"), src);
    let build = run_ryo_build(&test_file, temp_dir.path());
    assert!(
        build.status.success(),
        "ryo build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(exe_path(temp_dir.path(), name))
        .output()
        .expect("run AOT catch binary");
    assert!(
        run.status.success(),
        "AOT binary failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected);
}

const DIRECT_CATCH: &str = r#"error NotFound
error Denied

fn find_user(id: int) -> (NotFound | Denied)!str:
	if id == 0:
		return NotFound
	return "user_" + int_to_str(id)

fn main():
	user = find_user(42) catch as err:
		NotFound: "unknown"
		_: "denied"
	print(user + "\n")
	missing = find_user(0) catch as err:
		NotFound: "unknown"
		_: "denied"
	print(missing + "\n")
"#;

#[test]
fn direct_catch_runs_jit() {
    assert_ryo_output("direct_catch_jit.ryo", DIRECT_CATCH, "user_42\nunknown\n");
}

#[test]
fn direct_catch_runs_aot() {
    assert_aot_output("direct_catch_aot", DIRECT_CATCH, "user_42\nunknown\n");
}

#[test]
fn bare_direct_catch_runs_jit() {
    let src = r#"error NotFound
error Denied
fn find_user(id: int) -> (NotFound | Denied)!str:
	if id == 0:
		return NotFound
	return "user_" + int_to_str(id)
fn main():
	user = find_user(0) catch:
		NotFound: "unknown"
		_: "denied"
	print(user + "\n")
"#;
    assert_ryo_output("bare_direct_catch_jit.ryo", src, "unknown\n");
}

#[test]
fn nested_match_catch_remains_compatible_jit() {
    let src = r#"error NotFound
fn find_user(id: int) -> NotFound!str:
	if id == 0:
		return NotFound
	return "user_" + int_to_str(id)
fn main():
	user = find_user(0) catch as err:
		match err:
			NotFound: "unknown"
	print(user + "\n")
"#;
    assert_ryo_output("nested_match_catch_jit.ryo", src, "unknown\n");
}

#[test]
fn wildcard_arm_reads_shared_binding_jit() {
    let src = r#"error NotFound
fn fallback(err: NotFound) -> str:
	return "unknown"
fn find() -> NotFound!str:
	return NotFound
fn main():
	user = find() catch as err:
		_: fallback(err)
	print(user + "\n")
"#;
    assert_ryo_output("catch_wildcard_binding_jit.ryo", src, "unknown\n");
}

const REPEATED_HEAP_CATCH: &str = r#"error NotFound(str)
fn find(id: int) -> NotFound!str:
	if id == 0:
		return NotFound(int_to_str(id) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
	return int_to_str(id) + "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
fn main():
	for i in range(0, 8):
		value = find(i % 2) catch as err:
			NotFound(message): message
		print(value)
"#;
const REPEATED_HEAP_CATCH_OUTPUT: &str = "0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn repeated_heap_payload_catch_runs_jit() {
    assert_ryo_output(
        "repeated_heap_catch_jit.ryo",
        REPEATED_HEAP_CATCH,
        REPEATED_HEAP_CATCH_OUTPUT,
    );
}

#[test]
fn repeated_heap_payload_catch_runs_aot() {
    assert_aot_output(
        "repeated_heap_catch_aot",
        REPEATED_HEAP_CATCH,
        REPEATED_HEAP_CATCH_OUTPUT,
    );
}

#[test]
fn diverging_catch_handler_preserves_success_jit() {
    let src = r#"error NotFound
fn find() -> NotFound!str:
	return "user_42"
fn main():
	user = find() catch as err:
		panic("unexpected failure")
	print(user + "\n")
"#;
    assert_ryo_output("diverging_catch_jit.ryo", src, "user_42\n");
}

#[test]
fn ordinary_handler_unused_non_copy_binding_warns_once_at_catch_binding() {
    let src = r#"error A(str)
fn find() -> A!int:
	return A(int_to_str(1) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
fn main():
	value = find() catch as err:
		0
	print(value)
"#;
    let temp_dir = TempDir::new().expect("temp");
    let test_file = create_test_file(temp_dir.path(), "catch_handler_warning.ryo", src);
    let output = run_ryo_command(&["run", "catch_handler_warning.ryo"], &test_file)
        .expect("run ordinary catch handler");
    assert!(
        output.status.success(),
        "ordinary handler failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "0");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("W0001").count(),
        1,
        "expected exactly one unused-binding warning: {stderr}"
    );
    assert!(
        stderr.contains(":5:26"),
        "warning must point at the `as err` identifier: {stderr}"
    );
}

#[test]
fn direct_payload_arm_can_read_shared_non_copy_error_jit() {
    let src = r#"error A(str)
fn describe(err: A, move message: str) -> str:
	return message
fn find() -> A!str:
	return A(int_to_str(7) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
fn main():
	value = find() catch as err:
		A(message): describe(err, message)
	print(value + "\n")
"#;
    assert_ryo_output(
        "catch_payload_shared_read_jit.ryo",
        src,
        "7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
    );
}

const DIRECT_CATCH_CONSUME_THEN_MESSAGE: &str = r#"error A(str)
fn consume(move message: str):
	print(message + "\n")
fn describe(err: A, move message: str) -> str:
	consume(message)
	return err.message()
fn find() -> A!str:
	return A(int_to_str(7) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
fn main():
	value = find() catch as err:
		A(message): describe(err, message)
	print(value + "\n")
"#;
const DIRECT_CATCH_CONSUME_THEN_MESSAGE_OUTPUT: &str =
    "7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n";

#[test]
fn direct_catch_payload_consume_then_shared_message_jit() {
    assert_ryo_output(
        "catch_payload_consume_then_message_jit.ryo",
        DIRECT_CATCH_CONSUME_THEN_MESSAGE,
        DIRECT_CATCH_CONSUME_THEN_MESSAGE_OUTPUT,
    );
}

#[test]
fn direct_catch_payload_consume_then_shared_message_aot() {
    assert_aot_output(
        "catch_payload_consume_then_message_aot",
        DIRECT_CATCH_CONSUME_THEN_MESSAGE,
        DIRECT_CATCH_CONSUME_THEN_MESSAGE_OUTPUT,
    );
}

const DIRECT_CATCH_AGGREGATE_CONSUME_THEN_MESSAGE: &str = r#"struct Payload:
	text: str
error A(Payload)
fn consume(move payload: Payload):
	assert(payload.text.len() == 41, "payload")
fn describe(err: A, move payload: Payload) -> int:
	consume(payload)
	return err.message().len()
fn find() -> A!int:
	return A(Payload{text=int_to_str(7) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"})
fn main():
	value = find() catch as err:
		A(payload): describe(err, payload)
	print(int_to_str(value) + "\n")
"#;

#[test]
fn direct_catch_aggregate_payload_consume_then_shared_message_jit() {
    assert_ryo_output(
        "catch_aggregate_payload_consume_then_message_jit.ryo",
        DIRECT_CATCH_AGGREGATE_CONSUME_THEN_MESSAGE,
        "60\n",
    );
}

#[test]
fn direct_catch_aggregate_payload_consume_then_shared_message_aot() {
    assert_aot_output(
        "catch_aggregate_payload_consume_then_message_aot",
        DIRECT_CATCH_AGGREGATE_CONSUME_THEN_MESSAGE,
        "60\n",
    );
}

const ERROR_UNION_BOUNDARIES: &str = r#"error A
error B
struct Holder:
	value: (A | B)!int
fn narrow(value: int) -> A!int:
	if value < 0:
		return A
	return value
fn wide(value: int) -> (A | B)!int:
	if value < 0:
		return B
	return value
fn take(value: (A | B)!int) -> int:
	return value catch:
		A: 100
		B: 200
fn error_set_boundaries() -> int:
	mut x: (A | B)!int = 0
	mut h = Holder{value=wide(0)}
	ignored = wide(-1) catch as err:
		if true:
			x = err
			h.value = err
			return take(err) + take(x) + take(h.value)
		else:
			return 0
	return ignored
fn main():
	mut x: A!int = 1
	x = 2
	print(int_to_str(take(x)) + "\n")
	x = A
	print(int_to_str(take(x)) + "\n")
	mut y: (A | B)!int = 0
	y = x
	print(int_to_str(take(y)) + "\n")
	y = B
	print(int_to_str(take(y)) + "\n")
	mut h = Holder{value=wide(0)}
	h.value = 5
	print(int_to_str(take(h.value)) + "\n")
	h.value = A
	print(int_to_str(take(h.value)) + "\n")
	h.value = narrow(8)
	print(int_to_str(take(h.value)) + "\n")
	print(int_to_str(take(6)) + "\n")
	print(int_to_str(take(B)) + "\n")
	print(int_to_str(take(narrow(7))) + "\n")
	print(int_to_str(error_set_boundaries()) + "\n")
"#;
const ERROR_UNION_BOUNDARIES_OUTPUT: &str = "2\n100\n100\n200\n5\n100\n8\n6\n200\n7\n600\n";

#[test]
fn error_union_assignment_field_and_call_boundaries_run_jit() {
    assert_ryo_output(
        "error_union_boundaries_jit.ryo",
        ERROR_UNION_BOUNDARIES,
        ERROR_UNION_BOUNDARIES_OUTPUT,
    );
}

#[test]
fn error_union_assignment_field_and_call_boundaries_run_aot() {
    assert_aot_output(
        "error_union_boundaries_aot",
        ERROR_UNION_BOUNDARIES,
        ERROR_UNION_BOUNDARIES_OUTPUT,
    );
}

#[test]
fn nested_match_non_copy_payload_move_rejects_later_shared_read() {
    let src = r#"error A(str)
fn describe(err: A, move message: str) -> str:
	return message
fn find() -> A!str:
	return A(int_to_str(7) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
fn main():
	value = find() catch as err:
		match err:
			A(message): describe(err, message)
	print(value + "\n")
"#;
    let temp_dir = TempDir::new().expect("temp");
    let test_file = create_test_file(temp_dir.path(), "nested_catch_move_rejected.ryo", src);
    let output = run_ryo_command(&["run", "nested_catch_move_rejected.ryo"], &test_file)
        .expect("run nested catch match");
    assert!(
        !output.status.success(),
        "a read after the nested match's move must be rejected"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("use of moved value `err`"),
        "unexpected diagnostics: {stderr}"
    );
}

#[test]
fn nested_match_non_copy_payload_move_without_shared_read_runs_jit() {
    let src = r#"error A(str)
fn find() -> A!str:
	return A(int_to_str(7) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
fn main():
	value = find() catch as err:
		match err:
			A(message): message
	print(value + "\n")
"#;
    assert_ryo_output(
        "nested_catch_move_cleanup_jit.ryo",
        src,
        "7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
    );
}

const TRY_PROPAGATION: &str = r#"error A
error B
fn inner(fail: bool) -> A!str:
	print("inner\n")
	if fail:
		return A
	return "ok"
fn outer(fail: bool) -> (A | B)!str:
	value = try inner(fail)
	return value
fn main():
	ok = outer(false) catch:
		A: "caught A"
		B: "caught B"
	print(ok + "\n")
	err = outer(true) catch:
		A: "caught A"
		B: "caught B"
	print(err + "\n")
"#;
const TRY_PROPAGATION_OUTPUT: &str = "inner\nok\ninner\ncaught A\n";

#[test]
fn try_success_and_subset_error_propagation_run_jit() {
    assert_ryo_output(
        "try_propagation_jit.ryo",
        TRY_PROPAGATION,
        TRY_PROPAGATION_OUTPUT,
    );
}

#[test]
fn try_success_and_subset_error_propagation_run_aot() {
    assert_aot_output(
        "try_propagation_aot",
        TRY_PROPAGATION,
        TRY_PROPAGATION_OUTPUT,
    );
}

#[test]
fn bare_try_void_success_runs_jit() {
    let src = r#"error A
fn inner() -> A!void:
	return
fn outer() -> A!void:
	try inner()
	return
fn main():
	outer()
	print("ok\n")
"#;
    assert_ryo_output("try_void_success_jit.ryo", src, "ok\n");
}

const TRY_NESTED_HEAP: &str = r#"struct Envelope:
	message: str
struct Payload:
	envelope: Envelope
	suffix: str
error Narrow(Payload)
error Other(int)
error Largest(str, str, str, str)
fn make(label: str) -> Payload:
	return Payload{envelope=Envelope{message=label + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}, suffix="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}
fn inner(fail: bool) -> Narrow!Payload:
	if fail:
		return Narrow(make("error"))
	return make("success")
fn outer(fail: bool) -> (Narrow | Other | Largest)!Payload:
	value = try inner(fail)
	return value
fn main():
	for i in range(0, 4):
		value = outer(i % 2 == 0) catch:
			Narrow(payload): payload
			_: make("other")
		print(value.envelope.message + "\n")
"#;
const TRY_NESTED_HEAP_OUTPUT: &str = "erroraaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nsuccessaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nerroraaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nsuccessaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n";

#[test]
fn try_nested_heap_widening_and_early_return_run_jit() {
    assert_ryo_output(
        "try_nested_heap_jit.ryo",
        TRY_NESTED_HEAP,
        TRY_NESTED_HEAP_OUTPUT,
    );
}

#[test]
fn try_nested_heap_widening_and_early_return_run_aot() {
    assert_aot_output(
        "try_nested_heap_aot",
        TRY_NESTED_HEAP,
        TRY_NESTED_HEAP_OUTPUT,
    );
}

const ERROR_FAMILY_END_TO_END: &str = r#"errors IoError:
	Eof
	ReadFailed(str)
	InvalidUtf8(code: int, message: str)

errors NetworkError:
	Eof
	Timeout

fn read_line(mode: int) -> IoError!str:
	if mode == 0:
		return IoError.Eof
	if mode == 1:
		return IoError.ReadFailed(int_to_str(mode) + ":read failed:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
	if mode == 2:
		return IoError.InvalidUtf8(code=mode, message="invalid utf8:" + int_to_str(mode))
	return "line"

fn eof_only() -> IoError.Eof!str:
	return IoError.Eof

fn inferred_eof() -> !str:
	return IoError.Eof

fn consume_narrow(move value: IoError.Eof!str) -> str:
	return value catch:
		IoError.Eof: "narrow eof"

fn describe(mode: int) -> str:
	return read_line(mode) catch:
		IoError.Eof: "caught eof"
		IoError.ReadFailed(message): message
		IoError.InvalidUtf8(code, message): message + ":" + int_to_str(code)

fn fail_with_heap_payload() -> IoError!str:
	return IoError.ReadFailed("direct heap payload:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")

fn print_twice(err: IoError) -> str:
	print(err.message() + "\n")
	print(err.message() + "\n")
	return "reported"

fn main():
	io_eof = IoError.Eof
	network_eof = NetworkError.Eof
	assert(io_eof.message() == "IoError.Eof", "qualified IO message")
	assert(network_eof.message() == "NetworkError.Eof", "qualified network message")
	print(io_eof.message() + "\n")
	print(network_eof.message() + "\n")
	print(consume_narrow(eof_only()) + "\n")
	print(consume_narrow(inferred_eof()) + "\n")
	for mode in range(0, 3):
		message = describe(mode)
		print(message + "\n")
		print(message + "\n")
	reported = fail_with_heap_payload() catch as err:
		_: print_twice(err)
	print(reported + "\n")
"#;

const ERROR_FAMILY_END_TO_END_OUTPUT: &str = "IoError.Eof\nNetworkError.Eof\nnarrow eof\nnarrow eof\ncaught eof\ncaught eof\n1:read failed:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n1:read failed:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ninvalid utf8:2:2\ninvalid utf8:2:2\ndirect heap payload:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\ndirect heap payload:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\nreported\n";

#[test]
fn error_family_end_to_end_runs_jit() {
    assert_ryo_output(
        "error_family_end_to_end_jit.ryo",
        ERROR_FAMILY_END_TO_END,
        ERROR_FAMILY_END_TO_END_OUTPUT,
    );
}

#[test]
fn error_family_end_to_end_runs_aot() {
    assert_aot_output(
        "error_family_end_to_end_aot",
        ERROR_FAMILY_END_TO_END,
        ERROR_FAMILY_END_TO_END_OUTPUT,
    );
}

#[test]
fn error_field_type_mismatch_preserves_source_diagnostic() {
    let temp_dir = TempDir::new().expect("temp");
    let src = "error Invalid(value: int)\nfn main():\n\terr = Invalid(value=true)\n\tprint(err)\n";
    let test_file = create_test_file(temp_dir.path(), "error_field_mismatch.ryo", src);
    let output = run_ryo_command(&["run", "error_field_mismatch.ryo"], &test_file)
        .expect("run error field mismatch");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("expected 'int', found 'bool'"), "{stderr}");
    assert!(
        !stderr.contains("internal compiler error") && !stderr.contains("incompatible artifacts"),
        "{stderr}"
    );
}

const ERROR_UNION_PARAMETER_CATCH: &str = "error E\n\nfn inspect(move value: E!str):\n\tresult = value catch as err:\n\t\tE: \"caught\"\n\tprint(result + \"\\n\")\n\nfn main():\n\tinspect(E)\n";

#[test]
fn error_union_parameter_with_unused_catch_binding_jit() {
    assert_ryo_output(
        "error_union_parameter_catch.ryo",
        ERROR_UNION_PARAMETER_CATCH,
        "caught\n",
    );
}

#[test]
fn error_union_parameter_with_unused_catch_binding_aot() {
    assert_aot_output(
        "error_union_parameter_catch_aot",
        ERROR_UNION_PARAMETER_CATCH,
        "caught\n",
    );
}
