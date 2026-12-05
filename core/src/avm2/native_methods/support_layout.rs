// Generated from Support.ir; all physical slot ids are captured.
use super::*;
impl SupportLayout {
    pub(super) fn bind(code: &[Op<'_>]) -> Option<Self> {
        let rotation = slot_id(code, 7)?;
        if slot_id(code, 81)? != rotation {
            return None;
        }
        let column0 = slot_id(code, 11)?;
        if slot_id(code, 16)? != column0 {
            return None;
        }
        if slot_id(code, 95)? != column0 {
            return None;
        }
        if slot_id(code, 115)? != column0 {
            return None;
        }
        let x = slot_id(code, 12)?;
        if slot_id(code, 24)? != x {
            return None;
        }
        if slot_id(code, 41)? != x {
            return None;
        }
        if slot_id(code, 59)? != x {
            return None;
        }
        if slot_id(code, 93)? != x {
            return None;
        }
        if slot_id(code, 96)? != x {
            return None;
        }
        if slot_id(code, 98)? != x {
            return None;
        }
        if slot_id(code, 102)? != x {
            return None;
        }
        if slot_id(code, 108)? != x {
            return None;
        }
        if slot_id(code, 118)? != x {
            return None;
        }
        let y = slot_id(code, 17)?;
        if slot_id(code, 29)? != y {
            return None;
        }
        if slot_id(code, 45)? != y {
            return None;
        }
        if slot_id(code, 63)? != y {
            return None;
        }
        if slot_id(code, 104)? != y {
            return None;
        }
        if slot_id(code, 113)? != y {
            return None;
        }
        if slot_id(code, 116)? != y {
            return None;
        }
        if slot_id(code, 122)? != y {
            return None;
        }
        if slot_id(code, 124)? != y {
            return None;
        }
        if slot_id(code, 128)? != y {
            return None;
        }
        let column1 = slot_id(code, 23)?;
        if slot_id(code, 28)? != column1 {
            return None;
        }
        if slot_id(code, 101)? != column1 {
            return None;
        }
        if slot_id(code, 121)? != column1 {
            return None;
        }
        let vertices = slot_id(code, 36)?;
        if slot_id(code, 54)? != vertices {
            return None;
        }
        if slot_id(code, 84)? != vertices {
            return None;
        }
        let count = slot_id(code, 78)?;
        let output = slot_id(code, 90)?;
        if slot_id(code, 110)? != output {
            return None;
        }
        if slot_id(code, 130)? != output {
            return None;
        }
        let position = slot_id(code, 92)?;
        if slot_id(code, 112)? != position {
            return None;
        }
        let Op::Coerce {
            class: vector_class,
        } = code[39]
        else {
            return None;
        };
        if !matches!(code[57], Op::Coerce { class } if class == vector_class) {
            return None;
        }
        if !matches!(code[87], Op::Coerce { class } if class == vector_class) {
            return None;
        }
        Some(Self {
            output,
            vertices,
            count,
            position,
            rotation,
            column0,
            column1,
            x,
            y,
            coerce_at: 39,
        })
    }
}
