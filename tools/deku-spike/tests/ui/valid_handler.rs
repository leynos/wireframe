//! Exercise the generated dispatch signature from a downstream crate.
#![forbid(unsafe_code)]

use layout_spike as layouts;

layouts::register_request!(Read);

fn main() {
    let request = Read { start: 5, count: 1 };
    assert_eq!(request.dispatch(|body| body.start + body.count), 6);
}
