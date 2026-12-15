use super::{ArmClass, Sema, Span, TypeId, TypedArm};

pub(super) fn join_arm_types(
    sema: &mut Sema<'_>,
    candidate: &mut Option<TypeId>,
    arms: &[TypedArm],
    void: TypeId,
) -> Vec<(Span, TypeId)> {
    let mut offenders = Vec::new();
    for arm in arms {
        match arm.class {
            ArmClass::Value(ty) => {
                let current = candidate.expect("value candidate exists");
                if current == ty {
                    continue;
                }
                match sema.pool.join_compatible(current, ty) {
                    Some(joined) => *candidate = Some(joined),
                    None => offenders.push((arm.span, ty)),
                }
            }
            ArmClass::VoidExpr => offenders.push((arm.span, void)),
            _ => {}
        }
    }
    offenders
}
