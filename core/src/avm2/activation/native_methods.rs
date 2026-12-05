//! Runtime bindings for generated native blocks. All GC references remain in
//! the existing verified-code allocation; plans only retain register indices.
use super::*;
use crate::avm2::native_methods::{Kind, Plan};
mod generated;
mod helpers;

impl<'a, 'gc> Activation<'a, 'gc> {
    pub(super) fn run_native_method(
        &mut self,
        plan: &Plan,
        code: &[Op<'gc>],
    ) -> Result<Value<'gc>, Error<'gc>> {
        #[cfg(test)]
        plan.record_call();
        match plan.kind {
            Kind::Distance => self.native_distance(plan, code),
            Kind::Support => self.native_support(plan, code),
            Kind::ProcessTwo => self.native_processtwo(plan, code),
            Kind::ProcessThree => self.native_processthree(plan, code),
            Kind::SynchronizeTransform => self.native_synchronizetransform(plan, code),
            Kind::MatrixSet => self.native_matrixset(plan, code),
            Kind::SweepTransform => self.native_sweeptransform(plan, code),
            Kind::DistancePC => self.native_distancepc(plan, code),
            Kind::TimeOfImpact => self.native_timeofimpact(plan, code),
            Kind::Velocity => self.native_velocity(plan, code),
            Kind::Position => self.native_position(plan, code),
            Kind::BroadQuery => self.native_broadquery(plan, code),
            Kind::BinarySearch => self.native_binarysearch(plan, code),
            Kind::Overlap => self.native_overlap(plan, code),
            Kind::MoveProxy => self.native_moveproxy(plan, code),
            Kind::Island => self.native_island(plan, code),
            Kind::World => self.native_world(plan, code),
        }
    }

    fn nm_get(
        &mut self,
        code: &[Op<'gc>],
        at: usize,
        receiver: Value<'gc>,
    ) -> Result<Value<'gc>, Error<'gc>> {
        let Op::GetSlot { index } = code[at] else {
            unreachable!()
        };
        Ok(receiver
            .null_check(self, None)?
            .as_object()
            .expect("verified slot receiver")
            .get_slot(index))
    }

    fn nm_set(
        &mut self,
        code: &[Op<'gc>],
        at: usize,
        receiver: Value<'gc>,
        value: Value<'gc>,
    ) -> Result<(), Error<'gc>> {
        let object = receiver
            .null_check(self, None)?
            .as_object()
            .expect("verified slot receiver");
        match code[at] {
            Op::SetSlotNoCoerce { index } => object.set_slot_no_coerce(index, value, self.gc()),
            Op::SetSlot { index } => object.set_slot(index, value, self)?,
            _ => unreachable!(),
        }
        Ok(())
    }

    fn nm_coerce(
        &mut self,
        code: &[Op<'gc>],
        at: usize,
        value: Value<'gc>,
    ) -> Result<Value<'gc>, Error<'gc>> {
        let Op::Coerce { class } = code[at] else {
            unreachable!()
        };
        value.coerce_to_type(self, class)
    }

    fn nm_index(
        &mut self,
        code: &[Op<'gc>],
        at: usize,
        receiver: Value<'gc>,
        index: Value<'gc>,
    ) -> Result<Value<'gc>, Error<'gc>> {
        if let Value::Object(object) = receiver {
            if let Some(index) = index.try_as_index() {
                if let Some(value) = object.get_index_property(index) {
                    return Ok(value);
                }
            }
        }
        let Op::GetPropertyFast { multiname } = code[at] else {
            unreachable!()
        };
        self.push_stack(receiver);
        self.push_stack(index);
        self.op_get_property_fast(multiname)?;
        Ok(self.pop_stack())
    }

    fn nm_call(
        &mut self,
        code: &[Op<'gc>],
        at: usize,
        receiver: Value<'gc>,
        args: &[Value<'gc>],
    ) -> Result<Value<'gc>, Error<'gc>> {
        if let Op::CallMethod { index, .. } = code[at] {
            return receiver.null_check(self, None)?.call_method_with_args(
                index,
                FunctionArgs::from_slice(args),
                self,
            );
        }
        self.push_stack(receiver);
        for &arg in args {
            self.push_stack(arg);
        }
        match code[at] {
            Op::CallProperty {
                multiname,
                num_args,
            } => self.op_call_property(multiname, num_args)?,
            Op::CallNative {
                method,
                num_args,
                push_return_value,
            } => {
                self.op_call_native(method, num_args, push_return_value)?;
                if !push_return_value {
                    return Ok(Value::Undefined);
                }
            }
            _ => unreachable!(),
        }
        Ok(self.pop_stack())
    }
}
