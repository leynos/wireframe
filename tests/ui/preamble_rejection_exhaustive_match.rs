//! External exhaustive matches cannot assume the rejection variants are closed.

use wireframe::preamble::PreambleRejection;

fn match_known_variants(rejection: PreambleRejection<()>) {
    match rejection {
        PreambleRejection::Rejected(_) => {}
        PreambleRejection::TimedOut => {}
        PreambleRejection::Io { .. } => {}
        PreambleRejection::LimitExceeded { .. } => {}
        PreambleRejection::Malformed(_) => {}
        PreambleRejection::InvalidDecoderOutput { .. } => {}
    }
}

fn main() {
    let _ = match_known_variants as fn(PreambleRejection<()>);
}
