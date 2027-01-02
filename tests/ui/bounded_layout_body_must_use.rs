//! Silently discarding the extracted body would release its storage permit.
#![deny(unused_must_use)]

use wireframe::message_assembler::{AssembledMessage, EnvelopeRouting, MessageKey};

fn main() {
    let message = AssembledMessage::new(MessageKey(1), EnvelopeRouting::default(), vec![], vec![7]);
    message.into_body();
}
