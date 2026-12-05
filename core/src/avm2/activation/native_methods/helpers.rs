//! Primitive fast paths for the generated whole-method basic blocks.
//! Unusual values use the same opcode handlers, including coercion order.
use super::*;

macro_rules! binary {
    ($name:ident, $handler:ident, $op:tt) => {
        #[inline]
        pub(super) fn $name(&mut self, left: Value<'gc>, right: Value<'gc>) -> Result<Value<'gc>, Error<'gc>> {
            if let (Value::Number(a), Value::Number(b)) = (left, right) {
                return Ok(Value::Number(a $op b));
            }
            self.push_stack(left);
            self.push_stack(right);
            self.$handler()?;
            Ok(self.pop_stack())
        }
    };
}
impl<'a, 'gc> Activation<'a, 'gc> {
    binary!(aot_add, op_add, +);
    binary!(aot_subtract, op_subtract, -);
    binary!(aot_multiply, op_multiply, *);
    binary!(aot_divide, op_divide, /);
}

// Less common, potentially coercing operations retain the interpreter's exact
// handler and evaluation order. The generated caller materializes all inputs.
macro_rules! unary_handler {
    ($name:ident, $handler:ident) => {
        #[inline]
        pub(super) fn $name(&mut self, value: Value<'gc>) -> Result<Value<'gc>, Error<'gc>> {
            self.push_stack(value);
            self.$handler()?;
            Ok(self.pop_stack())
        }
    };
}
macro_rules! binary_handler {
    ($name:ident, $handler:ident) => {
        #[inline]
        pub(super) fn $name(
            &mut self,
            left: Value<'gc>,
            right: Value<'gc>,
        ) -> Result<Value<'gc>, Error<'gc>> {
            self.push_stack(left);
            self.push_stack(right);
            self.$handler()?;
            Ok(self.pop_stack())
        }
    };
}
impl<'a, 'gc> Activation<'a, 'gc> {
    unary_handler!(nm_increment_i, op_increment_i);
    unary_handler!(nm_decrement_i, op_decrement_i);
    unary_handler!(nm_increment, op_increment);
    unary_handler!(nm_decrement, op_decrement);
    unary_handler!(nm_coerce_i, op_coerce_i);
    unary_handler!(nm_coerce_u, op_coerce_u);
    unary_handler!(nm_not, op_not);
    unary_handler!(nm_bit_not, op_bitnot);
    binary_handler!(nm_bit_and, op_bitand);
    binary_handler!(nm_bit_or, op_bitor);
    binary_handler!(nm_as_type_late, op_as_type_late);
    binary_handler!(nm_equals, op_equals);
    binary_handler!(nm_less_equals, op_less_equals);

    pub(super) fn nm_construct(
        &mut self,
        code: &[Op<'gc>],
        at: usize,
        receiver: Value<'gc>,
        args: &[Value<'gc>],
    ) -> Result<Value<'gc>, Error<'gc>> {
        let Op::ConstructSlot { index, num_args } = code[at] else {
            unreachable!()
        };
        self.push_stack(receiver);
        for &arg in args {
            self.push_stack(arg);
        }
        self.op_construct_slot(index, num_args)?;
        Ok(self.pop_stack())
    }

    pub(super) fn nm_set_index(
        &mut self,
        code: &[Op<'gc>],
        at: usize,
        receiver: Value<'gc>,
        key: Value<'gc>,
        value: Value<'gc>,
    ) -> Result<(), Error<'gc>> {
        let Op::SetPropertyFast { multiname } = code[at] else {
            unreachable!()
        };
        self.push_stack(receiver);
        self.push_stack(key);
        self.push_stack(value);
        self.op_set_property_fast(multiname)
    }
}
