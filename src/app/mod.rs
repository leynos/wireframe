//! Application builder and supporting types.
//!
//! Re-exports:
//! - [`WireframeApp`] and builder traits ([`Handler`], [`Middleware`], [`ConnectionSetup`],
//!   [`ConnectionTeardown`])
//! - Envelope primitives ([`Envelope`], [`Packet`], [`PacketParts`])
//! - Error handling types ([`SendError`], [`Result`])
//!
//! See the `examples/` directory for end-to-end usage.

mod builder;
mod builder_defaults;
mod codec_driver;
/// Adapter pairing codec halves for `Framed` now serves the test suites only;
/// connection framing builds its read and write halves separately.
#[cfg(test)]
mod combined_codec;
pub(crate) mod connection_lifecycle;
pub(crate) mod connection_runtime;
mod connection_view;
mod envelope;
pub mod error;
pub mod fragment_utils;
mod fragmentation_state;
mod frame_handling;
// The client assembly layer is compiled only off Loom, so these re-exports
// are unused in the Loom library build that denies warnings.
#[cfg(not(loom))]
pub(crate) use frame_handling::new_message_assembly_state;
mod inbound_handler;
#[cfg(not(loom))]
pub(crate) use inbound_handler::dispatch::parse_envelope;
pub(crate) use inbound_handler::{PublishedConnection, report_outcome};
mod lifecycle;
mod memory_budgets;
mod message_assembly_config;
mod middleware_types;
mod outbound_encoding;
mod outbound_response;
mod prepared_app;
mod prepared_push;
mod push_diagnostics;
mod recovery_codec;

pub use builder::WireframeApp;
#[cfg(not(loom))]
pub(crate) use builder_defaults::default_fragmentation;
pub use connection_view::ConnectionView;
pub use envelope::{Envelope, Packet, PacketParts};
pub use error::{PrepareError, Result, SendError};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use inbound_handler::benchmark_decode_envelope;
pub(crate) use lifecycle::SetupHook;
pub use lifecycle::{ConnectionSetup, ConnectionTeardown};
pub use memory_budgets::{BudgetBytes, MemoryBudgets};
pub use message_assembly_config::{
    MAX_MESSAGE_ASSEMBLY_EXPIRY,
    MIN_MESSAGE_ASSEMBLY_EXPIRY,
    MessageAssemblyConfig,
};
pub(crate) use middleware_types::Route;
pub use middleware_types::{Handler, Middleware, ResponseHandler, StreamingHandler};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use outbound_encoding::benchmark_encode_message_frame;
pub use prepared_app::PreparedApp;
pub(crate) use push_diagnostics::PushWriteDiagnostics;
