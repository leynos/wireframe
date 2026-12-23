//! Reject lending state that cannot be shared between connection tasks.
//!
//! The view stores the erased state as `dyn Any + Send + Sync`, so a value
//! that is not `Sync` cannot be attached. `Cell` is `Send` but not `Sync`,
//! which isolates the missing bound.
use std::cell::Cell;

use wireframe::app::ConnectionView;

fn main() {
    let state = Cell::new(1_u32);
    let _view = ConnectionView::detached().with_state(&state);
}