//! Property tests for the fence rules behind the `rust,ignore` ledger.
//!
//! The ledger relies on the rustdoc info-string rule for ignored Rust fences
//! and on top-level-only counting across nested blocks and shorter closers.
//! These properties exercise both over generated spellings, rather than only
//! the checked-in examples.

#[path = "properties/info.rs"]
mod info;

#[path = "properties/count.rs"]
mod count;

#[path = "properties/reference.rs"]
mod reference;
