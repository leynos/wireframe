//! Downstream consumers can inspect decoding steps with a wildcard fallback.

use wireframe::preamble::PreambleDecodeStep;

fn is_complete(step: PreambleDecodeStep<(), ()>) -> bool {
    match step {
        PreambleDecodeStep::Complete { .. } => true,
        _ => false,
    }
}

fn main() {
    let _ = is_complete as fn(PreambleDecodeStep<(), ()>) -> bool;
}
