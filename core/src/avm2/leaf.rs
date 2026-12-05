//! Invocation shortcuts for verified methods that cannot call user code.
use super::Value;
use super::method::Method;
use super::object::TObject;
use super::op::Op;
use super::verify::VerifiedMethodInfo;

/// The caller must supply no arguments and preserve the method's entry timeout
/// check and call-stack entry. A miss must use the ordinary invocation path.
pub(super) fn try_call<'gc>(
    method: Method<'gc>,
    info: &VerifiedMethodInfo<'gc>,
    receiver: Value<'gc>,
) -> Option<Value<'gc>> {
    if !method.signature().is_empty() || method.is_variadic() || !info.exceptions.is_empty() {
        return None;
    }

    // Match immutable verified code directly; no per-method cache allocation.
    let (index, masked) = match info.parsed_code.as_slice() {
        [
            Op::GetLocal { index: 0 },
            Op::GetSlot { index },
            Op::ReturnValue { return_type: None },
        ] => (*index, None),
        [
            Op::GetLocal { index: 0 },
            Op::GetSlot { index },
            Op::PushShort { value: mask },
            Op::BitAnd,
            Op::PushShort { value: expected },
            Op::EqualsNumeric,
            Op::ReturnValue { return_type: None },
        ] => (*index, Some((*mask as i32, *expected as i32))),
        _ => return None,
    };

    // Verification of GetSlot depends on the class of local 0. Preserve the
    // regular invocation's receiver assertion before accessing its storage.
    let bound_class = method.bound_class()?;
    assert!(receiver.is_of_type(bound_class));
    let value = receiver.as_object()?.get_slot(index);
    match masked {
        None => Some(value),
        Some((mask, expected)) => match value {
            Value::Integer(_) | Value::Number(_) => {
                Some(((value.as_i32() & mask) == expected).into())
            }
            // Object valueOf/toString and other coercions need the callee's
            // activation. Never invoke them through the caller's activation.
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests;
