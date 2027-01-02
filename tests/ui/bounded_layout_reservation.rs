//! A reservation must live as long as the storage it charges.
#![deny(unused_must_use)]

use std::num::NonZeroUsize;

use wireframe::layout::LayoutBudget;

fn main() {
    let budget = LayoutBudget::new(NonZeroUsize::MIN, NonZeroUsize::MIN);
    budget.reserve(1, 1).expect("one byte and one item");
}
