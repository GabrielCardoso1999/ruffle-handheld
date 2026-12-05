//! Native basic-block implementations selected by complete verified structure.
//! No movie identity, class name, or assumed physical field layout is used.
use super::Value;
use super::activation::Activation;
use super::op::Op;
use gc_arena::Collect;
pub(super) mod fast;
mod shapes;
mod support_layout;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Distance,
    Support,
    ProcessTwo,
    ProcessThree,
    SynchronizeTransform,
    MatrixSet,
    SweepTransform,
    DistancePC,
    TimeOfImpact,
    Velocity,
    Position,
    BroadQuery,
    BinarySearch,
    Overlap,
    MoveProxy,
    Island,
    World,
}

#[derive(Collect)]
#[collect(require_static)]
pub(super) struct Plan {
    pub kind: Kind,
    pub locals: Box<[u32]>,
    support: Option<SupportPlan>,
    #[cfg(test)]
    calls: std::cell::Cell<u64>,
    #[cfg(test)]
    fast_calls: std::cell::Cell<u64>,
}

impl Plan {
    #[cfg(feature = "avm2_native_diagnostics")]
    pub(super) fn diagnostic_name(&self) -> String {
        format!("{:?} support_kernel={}", self.kind, self.support.is_some())
    }
    pub fn recognize(code: &[Op<'_>], num_locals: u32, extended: bool) -> Option<Box<Self>> {
        let mut plan = shapes::recognize(code, num_locals, extended)?;
        if plan.kind == Kind::Support {
            plan.support = SupportLayout::bind(code).map(|layout| SupportPlan {
                layout,
                points: std::cell::RefCell::new(Vec::new()),
            });
        }
        Some(Box::new(plan))
    }

    fn bind(
        kind: Kind,
        parameters: u32,
        count: usize,
        num_locals: u32,
        pairs: &[(usize, u32)],
    ) -> Option<Self> {
        let mut locals = vec![u32::MAX; count];
        for i in 0..=parameters {
            *locals.get_mut(i as usize)? = i;
        }
        for &(logical, actual) in pairs {
            if actual >= num_locals {
                return None;
            }
            if locals[logical] != u32::MAX && locals[logical] != actual {
                return None;
            }
            if locals
                .iter()
                .enumerate()
                .any(|(i, &v)| i != logical && v == actual)
            {
                return None;
            }
            locals[logical] = actual;
        }
        Some(Self {
            kind,
            locals: locals.into_boxed_slice(),
            support: None,
            #[cfg(test)]
            calls: std::cell::Cell::new(0),
            #[cfg(test)]
            fast_calls: std::cell::Cell::new(0),
        })
    }

    pub fn local<'gc>(&self, activation: &mut Activation<'_, 'gc>, logical: usize) -> Value<'gc> {
        let index = self.locals[logical];
        if index == u32::MAX {
            Value::Undefined
        } else {
            activation.local_register(index)
        }
    }
}

struct SupportPlan {
    layout: SupportLayout,
    points: std::cell::RefCell<Vec<[f64; 2]>>,
}

#[derive(Clone, Copy)]
struct SupportLayout {
    output: usize,
    vertices: usize,
    count: usize,
    position: usize,
    rotation: usize,
    column0: usize,
    column1: usize,
    x: usize,
    y: usize,
    coerce_at: usize,
}

fn slot_id(code: &[Op<'_>], at: usize) -> Option<usize> {
    match code.get(at)? {
        Op::GetSlot { index } | Op::SetSlotNoCoerce { index } => Some(*index),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
