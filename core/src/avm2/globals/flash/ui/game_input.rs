//! Optional empty GameInput API for keyboard-only frontends.

use crate::avm2::{Activation, Error, Value};

pub fn get_is_supported<'gc>(
    activation: &mut Activation<'_, 'gc>,
    _this: Value<'gc>,
    _args: &[Value<'gc>],
) -> Result<Value<'gc>, Error<'gc>> {
    Ok(activation.context.ui.empty_game_input_enabled().into())
}
