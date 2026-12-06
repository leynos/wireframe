//! Packet types carried inside the example's inner frame payload.

use std::collections::HashMap;

/// Packet variants demonstrate dispatch after deserialization at the edge.
#[derive(bincode::Encode, bincode::BorrowDecode, Debug)]
pub(crate) enum ExamplePacket {
    /// Health-style message with no payload.
    Ping,
    /// User-authored chat text, retained as owned strings for async handling.
    Chat {
        /// Display name used when logging the message.
        user: String,
        /// Message body carried through the decoded frame.
        msg: String,
    },
    /// A collection of counters decoded as one logical statistics message.
    Stats(Vec<u32>),
}

/// Wire payload combining transport metadata with one typed packet.
#[derive(bincode::Encode, bincode::BorrowDecode, Debug)]
pub(crate) struct Frame {
    /// Metadata available to middleware for logging or routing decisions.
    pub(crate) headers: HashMap<String, String>,
    /// Deserialized application message selected by the packet discriminator.
    pub(crate) packet: ExamplePacket,
}
