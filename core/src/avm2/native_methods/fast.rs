//! Guard complete pure call chains before making any visible change. Numeric
//! scratch storage contains no GC references and is reused across invocations.
use super::*;
use crate::avm2::method::Method;
use crate::avm2::object::{Object, TObject};
use crate::avm2::verify::VerifiedMethodInfo;
use crate::avm2::{Error, FunctionArgs};

fn slot<'gc>(object: Object<'gc>, id: usize) -> Option<Value<'gc>> {
    (id < object.vtable().slot_count()).then(|| object.get_slot(id))
}

pub(in crate::avm2) fn could_call(info: &VerifiedMethodInfo<'_>, arguments: usize) -> bool {
    info.parsed_code.len() == 3
        || (arguments == 1 && info.parsed_code.len() == 9)
        || (arguments == 3 && info.native.as_ref().is_some_and(|p| p.support.is_some()))
}

fn pure_argument<'gc>(value: Value<'gc>, class: crate::avm2::Class<'gc>) -> bool {
    if class.is_builtin_number() || class.is_builtin_int() || class.is_builtin_uint() {
        return matches!(
            value,
            Value::Number(_) | Value::Integer(_) | Value::Bool(_) | Value::Null | Value::Undefined
        );
    }
    if class.is_builtin_boolean()
        || class.is_builtin_object()
        || matches!(value, Value::Null | Value::Undefined)
    {
        return true;
    }
    if class.is_builtin_string() {
        return matches!(value, Value::String(_));
    }
    value.as_object().is_some_and(|o| o.is_of_type(class))
}

pub(in crate::avm2) fn try_call<'gc>(
    method: Method<'gc>,
    info: &VerifiedMethodInfo<'gc>,
    receiver: Value<'gc>,
    args: FunctionArgs<'_, 'gc>,
    activation: &mut Activation<'_, 'gc>,
) -> Option<Result<Value<'gc>, Error<'gc>>> {
    if cfg!(any(feature = "avm_debug", feature = "tracy_avm"))
        || !activation.avm2().optimizer_enabled()
        || !info.exceptions.is_empty()
        || method.is_variadic()
        || activation.avm2().show_debug_output()
    {
        return None;
    }
    let signature = method.resolved_param_config();
    if args.len() != signature.len() {
        return None;
    }
    let object = receiver.as_object()?;
    if !receiver.is_of_type(method.bound_class()?) {
        return None;
    }
    if let [
        Op::GetLocal { index: 0 },
        Op::GetSlot { index },
        Op::ReturnValue { return_type: None },
    ] = info.parsed_code.as_slice()
    {
        // Arguments are unused, but their coercions must not call user code or
        // raise an error. In particular a Point.Support transform may be unused.
        for (i, parameter) in signature.iter().enumerate() {
            if parameter
                .param_type
                .is_some_and(|class| !pure_argument(args.get_at(i), class))
            {
                return None;
            }
        }
        if *index >= object.vtable().slot_count() {
            return None;
        }
        let mc = activation.gc();
        activation.context.avm2.push_call(mc, method);
        let result = activation.timeout_check().map(|()| object.get_slot(*index));
        activation.context.avm2.pop_call(mc);
        return Some(result);
    }
    if args.len() == 1 {
        // The exact two-slot copy, with arbitrary source/destination layout.
        let [
            Op::GetLocal { index: 0 },
            Op::GetLocal { index: 1 },
            Op::GetSlot { index: x },
            Op::SetSlotNoCoerce { index: dx },
            Op::GetLocal { index: 0 },
            Op::GetLocal { index: 1 },
            Op::GetSlot { index: y },
            Op::SetSlotNoCoerce { index: dy },
            Op::ReturnVoid { return_type },
        ] = info.parsed_code.as_slice()
        else {
            return None;
        };
        if return_type.is_some_and(|c| !c.is_builtin_void()) {
            return None;
        }
        let value = args.get_at(0);
        let source = value.as_object()?;
        let class = signature[0].param_type?;
        if class.is_builtin_string() || class.is_builtin_non_null() || !value.is_of_type(class) {
            return None;
        }
        // Keep read/write order even when the two objects or fields alias.
        if [*x, *y].iter().any(|&s| s >= source.vtable().slot_count())
            || [*dx, *dy]
                .iter()
                .any(|&s| s >= object.vtable().slot_count())
        {
            return None;
        }
        let mc = activation.gc();
        activation.context.avm2.push_call(mc, method);
        let result = (|| {
            activation.timeout_check()?;
            object.set_slot_no_coerce(*dx, source.get_slot(*x), mc);
            object.set_slot_no_coerce(*dy, source.get_slot(*y), mc);
            Ok(Value::Undefined)
        })();
        activation.context.avm2.pop_call(mc);
        return Some(result);
    }
    if args.len() != 3 {
        return None;
    }
    let plan = info.native.as_ref()?;
    let support = plan.support.as_ref()?;
    let layout = support.layout;
    let Op::Coerce {
        class: vector_class,
    } = info.parsed_code[layout.coerce_at]
    else {
        return None;
    };
    if !matches!(
        info.parsed_code.last(),
        Some(Op::ReturnValue { return_type: None })
    ) {
        return None;
    }
    let transform_value = args.get_at(0);
    let transform = transform_value.as_object()?;
    let transform_class = signature[0].param_type?;
    if transform_class.is_builtin_string()
        || transform_class.is_builtin_non_null()
        || !transform_value.is_of_type(transform_class)
        || signature[1..]
            .iter()
            .any(|p| !p.param_type.is_some_and(|c| c.is_builtin_number()))
    {
        return None;
    }
    let (Value::Number(dx), Value::Number(dy)) = (args.get_at(1), args.get_at(2)) else {
        return None;
    };
    let rotation = slot(transform, layout.rotation)?.as_object()?;
    let position = slot(transform, layout.position)?.as_object()?;
    let column0 = slot(rotation, layout.column0)?.as_object()?;
    let column1 = slot(rotation, layout.column1)?.as_object()?;
    let output = slot(object, layout.output)?.as_object()?;
    let array = slot(object, layout.vertices)?
        .as_object()?
        .as_array_object()?;
    if array.instance_class() != activation.avm2().classes().array.inner_class_definition() {
        return None;
    }
    let count = slot(object, layout.count)?.try_as_index()?;
    if !(1..=64).contains(&count) {
        return None;
    }
    let point = |object: Object<'gc>| {
        if object.instance_class() != vector_class {
            return None;
        }
        let (Value::Number(x), Value::Number(y)) =
            (slot(object, layout.x)?, slot(object, layout.y)?)
        else {
            return None;
        };
        Some([x, y])
    };
    // No original write may affect an input used by the second output row.
    if [
        object,
        transform,
        rotation,
        position,
        column0,
        column1,
        array.into(),
    ]
    .contains(&output)
    {
        return None;
    }
    point(output)?;
    let p = point(position)?;
    let a = point(column0)?;
    let b = point(column1)?;
    let mut points = support.points.try_borrow_mut().ok()?;
    points.clear();
    for i in 0..count {
        let vertex = array.storage().get(i)?.as_object()?;
        if vertex == output {
            return None;
        }
        points.push(point(vertex)?);
    }
    let mc = activation.gc();
    activation.context.avm2.push_call(mc, method);
    #[cfg(test)]
    plan.record_fast_call();
    let result = (|| {
        activation.timeout_check()?; // method entry
        let fx = dx * a[0] + dy * a[1];
        let fy = dx * b[0] + dy * b[1];
        let mut winner = points[0];
        let mut best = winner[0] * fx + winner[1] * fy;
        activation.timeout_check()?; // original initial jump
        for &candidate in &points[1..] {
            activation.timeout_check()?; // original loop condition
            let value = candidate[0] * fx + candidate[1] * fy;
            activation.timeout_check()?; // original comparison
            if value > best {
                best = value;
                winner = candidate;
            }
        }
        activation.timeout_check()?; // final loop condition
        let x = p[0] + (a[0] * winner[0] + b[0] * winner[1]);
        let y = p[1] + (a[1] * winner[0] + b[1] * winner[1]);
        output.set_slot_no_coerce(layout.x, Value::Number(x), mc);
        output.set_slot_no_coerce(layout.y, Value::Number(y), mc);
        Ok(output.into())
    })();
    activation.context.avm2.pop_call(mc);
    Some(result)
}
