//! Exercise the generated dispatch signature from a downstream crate.
#![forbid(unsafe_code)]

use layout_spike as layouts;

layouts::register_request!(Read);

fn main() {
    Read { start: 5, count: 1 }.dispatch(|request| {
        let _: String = request;
        1
    });
}
