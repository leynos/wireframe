//! Native protocol adapter boundary.
//!
//! A protocol that does not fit Wireframe's [`Envelope`](crate::app::Envelope)
//! shape plugs in here: framing turns bounded bytes into complete native
//! frames, an adapter decides what each frame means, and a handler receives a
//! typed request. Replies are encoded by the adapter from its own reply
//! context, so header fields such as a Modbus transaction identifier or a
//! Hotline transaction identifier are preserved without a serializer, a numeric
//! route or an integer correlation value.
//!
//! Nothing in this module depends on `Envelope`, `PacketParts`, `Serializer` or
//! the `message` module. The public surface is the contract
//! ([`NativeAdapter`], [`NativeHandler`], [`NativeFraming`]), the action and
//! ticket vocabulary ([`Action`], [`OperationTicket`], [`Disposition`]), the
//! driver limits, and the typed errors ([`NativeSessionError`],
//! [`AdapterContractError`]).
//!
//! # Examples
//!
//! A framing value is independent of any server:
//!
//! ```
//! use bytes::BytesMut;
//! use wireframe::adapter::{Decoded, FrameLimits, NativeDecoder, NativeEncoder};
//!
//! #[derive(Debug, Eq, PartialEq)]
//! struct ByteFrame(u8);
//!
//! struct ByteDecoder;
//! impl NativeDecoder for ByteDecoder {
//!     type Frame = ByteFrame;
//!     type Error = std::convert::Infallible;
//!     fn decode(&mut self, src: &mut BytesMut) -> Result<Decoded<ByteFrame>, Self::Error> {
//!         if src.is_empty() {
//!             return Ok(Decoded::NeedMoreBytes);
//!         }
//!         Ok(Decoded::Frame(ByteFrame(
//!             src.split_to(1).first().copied().unwrap_or(0),
//!         )))
//!     }
//! }
//!
//! struct ByteEncoder;
//! impl NativeEncoder for ByteEncoder {
//!     type Frame = ByteFrame;
//!     type Error = std::convert::Infallible;
//!     fn encode(&mut self, frame: ByteFrame, dst: &mut BytesMut) -> Result<(), Self::Error> {
//!         dst.extend_from_slice(&[frame.0]);
//!         Ok(())
//!     }
//! }
//!
//! let _ = FrameLimits::default();
//! ```

mod action;
mod app;
mod contract;
mod driver;
pub(crate) mod error;
mod framing;
mod ledger;
mod pending;
mod prepared;
mod ticket;

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod diagnostics_tests;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(all(any(test, feature = "test-support"), not(loom)))]
pub use self::prepared::ConnectionDrain;
pub use self::{
    action::{AbandonCause, Action, ActionSink, CloseMode, Disposition, OutboundSink},
    app::{NativeApp, NativeLimits},
    contract::{NativeAdapter, NativeHandler, NativeRequestContext, Operation},
    error::{AdapterContractError, NativeConfigError, NativeSessionError, ResourceKind},
    framing::{
        DEFAULT_MAX_FRAME_BYTES,
        Decoded,
        FrameLimits,
        NativeDecoder,
        NativeEncoder,
        NativeFraming,
    },
    pending::DEFAULT_MAX_PENDING_OPERATIONS,
    prepared::PreparedNativeApp,
    ticket::OperationTicket,
};
