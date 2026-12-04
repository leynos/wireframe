//! Downstream consumers can classify typed rejections with a wildcard fallback.

use wireframe::preamble::PreambleRejection;

fn should_reply(rejection: PreambleRejection<u8>) -> bool {
    match rejection {
        PreambleRejection::Rejected(0) | PreambleRejection::TimedOut => false,
        _ => true,
    }
}

fn main() {
    let _ = should_reply as fn(PreambleRejection<u8>) -> bool;
}
