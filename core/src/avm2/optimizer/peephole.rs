use crate::avm2::op::Op;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod entry_tests {
    use super::*;
    #[test]
    fn constants_preserve_swap_and_refuse_later_mutation_or_entry() {
        for write in [
            Op::SetLocal { index: 2 },
            Op::StoreLocal { index: 2 },
            Op::Kill { index: 2 },
            Op::IncLocal { index: 2 },
            Op::IncLocalI { index: 2 },
            Op::DecLocal { index: 2 },
            Op::DecLocalI { index: 2 },
            Op::HasNext2 {
                object_register: 2,
                index_register: 3,
            },
        ] {
            let ops = [
                Op::PushTrue,
                Op::SetLocal { index: 2 },
                Op::GetLocal { index: 2 },
                write,
            ]
            .map(Cell::new);
            propagate_entry_booleans(&ops, &HashSet::new());
            assert!(matches!(ops[2].get(), Op::GetLocal { index: 2 }));
        }
        let ops = [
            Op::PushFalse,
            Op::PushTrue,
            Op::Swap,
            Op::SetLocal { index: 2 },
            Op::SetLocal { index: 3 },
            Op::GetLocal { index: 0 },
            Op::GetLocal { index: 2 },
            Op::GetLocal { index: 3 },
        ]
        .map(Cell::new);
        propagate_entry_booleans(&ops, &HashSet::from([2]));
        assert!(matches!(ops[6].get(), Op::GetLocal { .. }));
        propagate_entry_booleans(&ops, &HashSet::new());
        assert!(matches!(ops[6].get(), Op::PushFalse));
        assert!(matches!(ops[7].get(), Op::PushTrue));
    }
    #[test]
    fn unused_prefix_can_expose_scope_but_never_remove_a_live_local() {
        let ops = [
            Op::PushTrue,
            Op::SetLocal { index: 2 },
            Op::GetLocal { index: 2 },
        ]
        .map(Cell::new);
        eliminate_unused_boolean_prefix(&ops, &HashSet::new());
        assert!(matches!(ops[0].get(), Op::PushTrue));
        let ops = [
            Op::PushTrue,
            Op::SetLocal { index: 2 },
            Op::GetLocal { index: 0 },
            Op::PushScope,
            Op::GetScopeObject { index: 0 },
            Op::ReturnValue { return_type: None },
        ]
        .map(Cell::new);
        eliminate_unused_boolean_prefix(&ops, &HashSet::new());
        postprocess_peephole(&ops, &HashSet::new(), false);
        assert!(ops[3].get().is_nop());
        assert!(matches!(ops[4].get(), Op::GetLocal { index: 0 }));
    }

    #[test]
    fn repeated_passes_keep_original_scope_when_local_zero_is_overwritten() {
        let ops = [
            Op::GetLocal { index: 0 },
            Op::PushScope,
            Op::GetLocal { index: 1 },
            Op::Dup,
            Op::SetLocal { index: 0 },
            Op::GetScopeObject { index: 0 },
            Op::ReturnValue { return_type: None },
        ]
        .map(Cell::new);
        postprocess_peephole(&ops, &HashSet::new(), false);
        assert!(matches!(ops[4].get(), Op::StoreLocal { index: 0 }));
        postprocess_peephole(&ops, &HashSet::new(), false);
        assert!(matches!(ops[1].get(), Op::PushScope));
        assert!(matches!(ops[5].get(), Op::GetScopeObject { index: 0 }));
    }
}

/// Propagate boolean locals initialized in a straight-line entry prefix and
/// never written again. Keep the stores intact (including debugger-visible
/// locals); only substitute subsequent reads. Exception handlers are excluded.
pub fn propagate_entry_booleans(ops: &[Cell<Op<'_>>], targets: &HashSet<usize>) {
    let mut stack = Vec::new();
    let mut constants = HashMap::new();
    let mut end = 0;
    for (i, op) in ops.iter().enumerate() {
        match op.get() {
            op if op.is_nop() => {}
            Op::PushTrue => stack.push(true),
            Op::PushFalse => stack.push(false),
            Op::Swap if stack.len() >= 2 => {
                let len = stack.len();
                stack.swap(len - 1, len - 2);
            }
            Op::SetLocal { index } if index != 0 && !stack.is_empty() => {
                constants.insert(index, stack.pop().unwrap());
            }
            _ => break,
        }
        end = i + 1;
    }
    if !stack.is_empty() || constants.is_empty() || targets.iter().any(|&i| i < end) {
        return;
    }
    // Include every opcode which can mutate a register, even unreachable writes.
    // A later control-flow pass may prove more, but is not needed for safety.
    for op in &ops[end..] {
        match op.get() {
            Op::SetLocal { index }
            | Op::StoreLocal { index }
            | Op::Kill { index }
            | Op::IncLocal { index }
            | Op::IncLocalI { index }
            | Op::DecLocal { index }
            | Op::DecLocalI { index } => {
                constants.remove(&index);
            }
            Op::HasNext2 {
                object_register,
                index_register,
            } => {
                constants.remove(&object_register);
                constants.remove(&index_register);
            }
            _ => {}
        }
    }
    for op in &ops[end..] {
        if let Op::GetLocal { index } = op.get() {
            if let Some(&value) = constants.get(&index) {
                op.set(if value { Op::PushTrue } else { Op::PushFalse });
            }
        }
    }
}

/// Discard a balanced boolean prologue only when all its registers are unused.
/// This can expose the ordinary local-0/pushscope prologue to the next pass.
pub fn eliminate_unused_boolean_prefix(ops: &[Cell<Op<'_>>], targets: &HashSet<usize>) {
    let mut locals = HashSet::new();
    let mut depth = 0usize;
    let mut end = 0;
    for (i, op) in ops.iter().enumerate() {
        match op.get() {
            op if op.is_nop() => {}
            Op::PushTrue | Op::PushFalse => depth += 1,
            Op::Swap if depth >= 2 => {}
            Op::SetLocal { index } if index != 0 && depth > 0 => {
                locals.insert(index);
                depth -= 1;
            }
            _ => break,
        }
        end = i + 1;
    }
    if depth != 0 || locals.is_empty() || targets.iter().any(|&i| i < end) {
        return;
    }
    if ops[end..].iter().any(|op| match op.get() {
        Op::GetLocal { index }
        | Op::IncLocal { index }
        | Op::IncLocalI { index }
        | Op::DecLocal { index }
        | Op::DecLocalI { index } => locals.contains(&index),
        Op::HasNext2 {
            object_register,
            index_register,
        } => locals.contains(&object_register) || locals.contains(&index_register),
        _ => false,
    }) {
        return;
    }
    for op in &ops[..end] {
        op.set(Op::Nop);
    }
}

/// A peephole optimizer to run before type-aware optimizations. This should be
/// called once on the entire code slice.
pub fn preprocess_peephole(ops: &[Cell<Op<'_>>]) {
    for (i, op) in ops.iter().enumerate() {
        match op.get() {
            Op::Jump { offset } if offset == i + 1 => {
                op.set(Op::Nop);
            }
            Op::IfTrue { offset } | Op::IfFalse { offset } if offset == i + 1 => {
                op.set(Op::Pop);
            }
            _ => {}
        }
    }
}

/// A peephole optimizer to run after type-aware optimizations. This should be
/// called once on the entire code slice.
pub fn postprocess_peephole(
    ops: &[Cell<Op<'_>>],
    jump_targets: &HashSet<usize>,
    has_exceptions: bool,
) {
    let fold_booleans = !has_exceptions && !cfg!(feature = "avm_debug");
    if fold_booleans {
        propagate_entry_booleans(ops, jump_targets);
    }
    // Gather some information...
    let mut sets_local_0 = false;

    for op in ops {
        match op.get() {
            Op::SetLocal { index }
            | Op::StoreLocal { index }
            | Op::Kill { index }
            | Op::DecLocal { index }
            | Op::DecLocalI { index }
            | Op::IncLocal { index }
            | Op::IncLocalI { index }
                if index == 0 =>
            {
                sets_local_0 = true;
                break;
            }
            Op::HasNext2 {
                object_register,
                index_register,
            } if object_register == 0 || index_register == 0 => {
                sets_local_0 = true;
                break;
            }

            _ => {}
        }
    }

    let simple_scope_op_positions =
        simple_scope_structure(ops, jump_targets).filter(|_| !has_exceptions);

    // Now actually run the peephole optimizer.
    let mut last_op = None;

    for (i, current_op) in ops.iter().enumerate() {
        if jump_targets.contains(&i) {
            // If this op was a jump target, we don't know what the last op was
            last_op = None;
        }

        match (last_op, last_op.map(Cell::get), current_op.get()) {
            (
                Some(last_op),
                Some(value @ (Op::PushTrue | Op::PushFalse)),
                branch @ (Op::IfTrue { offset } | Op::IfFalse { offset }),
            ) if fold_booleans => {
                last_op.set(Op::Nop);
                current_op.set(
                    if matches!(value, Op::PushTrue) == matches!(branch, Op::IfTrue { .. }) {
                        Op::Jump { offset }
                    } else {
                        Op::Nop
                    },
                );
            }
            (Some(last_op), Some(push_op), Op::Pop) if push_op.is_pure_push() => {
                // Eliminate PushXXX+Pop and GetLocal+Pop
                last_op.set(Op::Nop);
                current_op.set(Op::Nop);
            }
            (Some(last_op), Some(push_op), Op::PopJump { offset }) if push_op.is_pure_push() => {
                // PushXXX+PopJump becomes Nop+Jump
                last_op.set(Op::Nop);
                current_op.set(Op::Jump { offset });
            }
            (
                Some(last_op),
                Some(Op::CoerceB),
                Op::IfTrue { .. } | Op::IfFalse { .. } | Op::Not,
            ) => {
                // Remove CoerceB before IfTrue, IfFalse, and Not
                last_op.set(Op::Nop);
            }
            (_, _, Op::GetScopeObject { index: 0 })
                if simple_scope_op_positions.is_some() && !sets_local_0 =>
            {
                // Replace `getscopeobject 0` with `getlocal 0` if possible
                current_op.set(Op::GetLocal { index: 0 })
            }
            (Some(last_op), Some(Op::Dup), Op::SetLocal { index }) => {
                // Dup+SetLocal becomes Nop+StoreLocal
                last_op.set(Op::Nop);
                current_op.set(Op::StoreLocal { index });
            }
            (
                Some(last_op),
                Some(comparison),
                branch @ (Op::IfTrue { offset } | Op::IfFalse { offset }),
            ) => {
                let jump_if_true = matches!(branch, Op::IfTrue { .. });
                let fused = match comparison {
                    Op::EqualsNumeric => Some(Op::IfEqualsNumeric {
                        offset,
                        jump_if_true,
                    }),
                    Op::LessThanNumeric => Some(Op::IfLessThanNumeric {
                        offset,
                        jump_if_true,
                    }),
                    Op::LessEqualsNumeric => Some(Op::IfLessEqualsNumeric {
                        offset,
                        jump_if_true,
                    }),
                    Op::GreaterThanNumeric => Some(Op::IfGreaterThanNumeric {
                        offset,
                        jump_if_true,
                    }),
                    Op::GreaterEqualsNumeric => Some(Op::IfGreaterEqualsNumeric {
                        offset,
                        jump_if_true,
                    }),
                    _ => None,
                };
                if let Some(fused) = fused {
                    // No script code or conversion can run between numeric
                    // operands and the branch. Keep the branch at its old PC.
                    last_op.set(Op::Nop);
                    current_op.set(fused);
                }
            }
            (
                Some(last_op),
                Some(Op::SetLocal { index: index1 }),
                Op::GetLocal { index: index2 },
            ) if index1 == index2 => {
                // SetLocal+GetLocal becomes Nop+StoreLocal
                last_op.set(Op::Nop);
                current_op.set(Op::StoreLocal { index: index1 });
            }
            _ => {}
        }

        // Don't set last_op to the current_op if the current op does nothing.
        // This allows us to peephole-optimize sequences such as
        // `getlocal0`-`nop`-`pop`, as when the `pop` op is being processed,
        // `last_op` will still be set to the `getlocal0`.
        if !current_op.get().is_nop() {
            last_op = Some(current_op);
        }
    }

    // Gather some more information...
    let mut uses_scope_ops = false;

    for op in ops {
        match op.get() {
            Op::GetScopeObject { .. }
            | Op::SetGlobalSlot { .. }
            | Op::FindProperty { .. }
            | Op::FindPropStrict { .. }
            | Op::NewFunction { .. }
            | Op::NewClass { .. } => {
                uses_scope_ops = true;
                break;
            }

            _ => {}
        }
    }

    // Eliminate the `getlocal0` and `pushscope` ops at the beginning of the
    // method, if possible.
    if let Some((getlocal0_pos, pushscope_pos)) = simple_scope_op_positions {
        if !uses_scope_ops {
            ops[getlocal0_pos].set(Op::Nop);
            ops[pushscope_pos].set(Op::Nop);
        }
    }
}

/// Checks if the method fits the following pattern:
///
/// ```text
/// [Debug/DebugFile/DebugLine] zero or more times
/// GetLocal { index: 0 }
/// [Debug/DebugFile/DebugLine] zero or more times
/// PushScope
/// ...
/// ```
///
/// along with the following conditions:
/// * No jumps to that initial PushScope opcode, or anything before it
/// * No additional scope-related opcodes (PushScope, PushWith, PopScope)
///
/// If all these conditions are met, the method will return the positions of
/// the GetLocal { 0 } and PushScope ops. Otherwise, it will return None.
fn simple_scope_structure(
    ops: &[Cell<Op<'_>>],
    jump_targets: &HashSet<usize>,
) -> Option<(usize, usize)> {
    let mut getlocal0_pos = None;
    for (i, op) in ops.iter().enumerate() {
        match op.get() {
            // Ignore any initial debug opcodes
            Op::Nop | Op::Debug { .. } | Op::DebugFile { .. } | Op::DebugLine { .. } => {}
            // Look for an initial getlocal0
            Op::GetLocal { index: 0 } => {
                getlocal0_pos = Some(i);
                break;
            }
            // Anything else doesn't fit the pattern, so give up
            _ => return None,
        }
    }
    // Give up if we didn't find it
    let getlocal0_pos = getlocal0_pos?;

    let mut pushscope_pos = None;
    for (i, op) in ops.iter().enumerate().skip(getlocal0_pos + 1) {
        match op.get() {
            // Ignore any debug opcodes
            Op::Nop | Op::Debug { .. } | Op::DebugFile { .. } | Op::DebugLine { .. } => {}
            // Look for a pushscope
            Op::PushScope => {
                pushscope_pos = Some(i);
                break;
            }
            // Anything else doesn't fit the pattern, so give up
            _ => return None,
        }
    }
    // Give up if we didn't find it
    let pushscope_pos = pushscope_pos?;

    for i in 0..=pushscope_pos {
        if jump_targets.contains(&i) {
            return None;
        }
    }

    for op in &ops[pushscope_pos + 1..] {
        match op.get() {
            Op::PushScope | Op::PushWith | Op::PopScope => {
                return None;
            }
            _ => {}
        }
    }

    Some((getlocal0_pos, pushscope_pos))
}
