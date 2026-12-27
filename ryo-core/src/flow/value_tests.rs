use super::*;
use crate::declaration::DeclId;
use crate::tir::{ParamMode, TirBuilder, TirData, TirTag};
use crate::types::InternPool;

#[test]
fn values_decode_inline_and_wire_operands_without_tir() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let sum = b.binary(TirTag::IAdd, int, one, two, Span::EMPTY);
    let callee = pool.intern_str("callee");
    let call = b.call(
        DeclId::NONE,
        callee,
        &[sum],
        &[ParamMode::Borrow],
        int,
        Span::EMPTY,
    );
    let tir = b.finish(&[call]);

    let flow = Flow::build(&tir, &pool);
    let values = flow.values();
    let sum_id = ValueId::from_tir(sum);
    assert!(matches!(
        values.inst(sum_id).data,
        TirData::BinOp { lhs, rhs } if lhs == ValueId::from_tir(one) && rhs == ValueId::from_tir(two)
    ));
    let call = values.call_view(ValueId::from_tir(call));
    assert_eq!(call.args.at(0), sum_id);
    assert_eq!(call.modes.at(0), ParamMode::Borrow);
    assert_eq!(values.source(sum_id), sum);
}
