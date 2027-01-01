//! Constructing an unused budget establishes no limits.
#![deny(unused_must_use)]

use std::num::NonZeroUsize;

use wireframe::layout::LayoutBudget;

fn main() {
    LayoutBudget::new(NonZeroUsize::MIN, NonZeroUsize::MIN);
}
