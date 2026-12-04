//! Downstream matches must allow future preamble decoding outcomes.

use wireframe::preamble::PreambleDecodeStep;

fn match_known_steps(step: PreambleDecodeStep<(), ()>) {
    match step {
        PreambleDecodeStep::Complete { .. } => {}
        PreambleDecodeStep::NeedMore { .. } => {}
        PreambleDecodeStep::Reject(_) => {}
        PreambleDecodeStep::Malformed(_) => {}
    }
}

fn main() {
    let _ = match_known_steps as fn(PreambleDecodeStep<(), ()>);
}
