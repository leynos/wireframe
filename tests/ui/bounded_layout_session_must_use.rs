//! Dropping a fresh session loses the unit's work allowance.
#![deny(unused_must_use)]

use std::num::NonZeroUsize;

use wireframe::layout::{LayoutBudget, LayoutLimits, LayoutSession};

fn main() {
    let one = NonZeroUsize::MIN;
    let budget = LayoutBudget::new(one, one);
    let limits = LayoutLimits {
        input: one,
        output: one,
        elements: one,
        depth: one,
        work: one,
    };
    LayoutSession::new(limits, &budget);
}
