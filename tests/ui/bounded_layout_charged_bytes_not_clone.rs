//! Duplicating a charged view requires a fallible reservation.
use wireframe::layout::ChargedBytes;

fn assert_clone<T: Clone>() {}

fn main() {
    assert_clone::<ChargedBytes>();
}
