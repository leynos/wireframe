//! Multiplexed client sessions with native, frame-borne correlation keys.
//!
//! [`WireframeClient`](crate::client::WireframeClient) correlates through
//! [`Packet::correlation_id`](crate::app::Packet), a field inside the
//! serialized message, and borrows the client mutably for the whole exchange.
//! That suits envelope protocols with one outstanding request per connection.
//! Protocols such as FixedHeader, Modbus TCP, Kafka, DNS, SMB2, and 9P instead put
//! the correlation key in the frame header and answer several requests
//! concurrently on one connection.
//!
//! [`multiplex`] adds that model without changing the sequential client:
//!
//! - A [`FrameCorrelation`] adapter stamps an outbound key into a decoded frame's header and reads
//!   the key of an inbound reply. Keys stay native; none is cast or hashed into a `u64`.
//! - A [`MultiplexDriver`] owns the transport and routes replies to waiters through a bounded
//!   pending table. The host runs it as one future.
//! - A [`MultiplexHandle`] is cloneable and takes `&self`, so one connection carries as many
//!   outstanding requests as [`MultiplexConfig`] admits.
//!
//! The session is additive and deliberately does not demultiplex through the
//! client pool or the envelope path. It is the interim initiating-role API
//! until a role-neutral driver from RFC 0004 supersedes it.
//!
//! # Examples
//!
//! ```no_run
//! use wireframe::{
//!     client::{FrameCorrelation, MultiplexConfig, multiplex},
//!     codec::examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
//! };
//!
//! #[derive(Clone)]
//! struct FixedHeaderIds;
//!
//! impl FrameCorrelation for FixedHeaderIds {
//!     type Frame = FixedHeaderFrame;
//!     type Key = u32;
//!
//!     fn stamp_key(&self, frame: &mut FixedHeaderFrame, key: &u32) {
//!         frame.transaction_id = *key;
//!     }
//!
//!     fn reply_key(&self, frame: &FixedHeaderFrame) -> Option<u32> { Some(frame.transaction_id) }
//! }
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), wireframe::client::ClientError> {
//! let stream = tokio::net::TcpStream::connect("127.0.0.1:7878").await?;
//! let (handle, driver) = multiplex(
//!     stream,
//!     FixedHeaderFrameCodec::new(1024),
//!     FixedHeaderIds,
//!     MultiplexConfig::default().max_pending(16),
//! );
//!
//! // The session does not exchange a preamble; do that before this point.
//! let driver_task = tokio::spawn(driver.run());
//! let reply = handle
//!     .call_payload(10, bytes::Bytes::from_static(b"ping"))
//!     .await?;
//! assert!(!reply.payload.is_empty());
//! handle.close();
//! driver_task.await.expect("driver task should finish")?;
//! # Ok(())
//! # }
//! ```
//!
//! # Termination
//!
//! The driver settles every retained waiter with
//! [`ClientError::SessionClosed`](crate::client::ClientError::SessionClosed)
//! when it ends, whether that is a clean end of
//! file, an explicit [`MultiplexHandle::close`], the loss of every handle, a
//! decode or write failure, or the host dropping the driver future.

mod adapter;
mod config;
mod driver;
mod handle;
pub(crate) mod pending;

use std::sync::Arc;

pub use adapter::FrameCorrelation;
pub use config::MultiplexConfig;
pub use driver::MultiplexDriver;
pub use handle::MultiplexHandle;
use pending::PendingTable;
use tokio::{
    io::{AsyncRead, AsyncWrite, split},
    sync::{Notify, mpsc},
};
use tokio_util::codec::{FramedRead, FramedWrite};

use crate::codec::FrameCodec;

/// Build a multiplexed session over an already-connected stream.
///
/// Returns a cloneable handle and the driver future that owns the stream. The
/// host must run the driver, normally by spawning it, for requests to make
/// progress; dropping the future settles every waiter with
/// [`ClientError::SessionClosed`](crate::client::ClientError::SessionClosed).
///
/// The stream must already have completed any preamble or handshake: the
/// session frames immediately and runs none of
/// [`WireframeClient`](crate::client::WireframeClient)'s lifecycle hooks.
///
/// The submission channel is sized from `config.max_pending_value()`, so the
/// pending bound is the only admission control. One adapter instance is shared
/// by the handle and the driver, so state the adapter keeps is observed by
/// both directions.
///
/// # Examples
///
/// The module documentation carries a complete session over a connected
/// stream.
pub fn multiplex<T, C, A>(
    stream: T,
    codec: C,
    adapter: A,
    config: MultiplexConfig,
) -> (MultiplexHandle<C, A>, MultiplexDriver<T, C, A>)
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    let max_pending = config.max_pending_value();
    let table = Arc::new(PendingTable::new(max_pending));
    let (commands, command_rx) = mpsc::channel(max_pending);
    let (handle_loss, handle_loss_rx) = mpsc::channel(1);
    let close = Arc::new(Notify::new());
    let shared_adapter = Arc::new(adapter);
    let (read_half, write_half) = split(stream);
    let reader = Box::pin(FramedRead::new(read_half, codec.decoder()));
    let writer = Box::pin(FramedWrite::new(write_half, codec.encoder()));
    let handle = MultiplexHandle {
        table: Arc::clone(&table),
        commands,
        codec,
        adapter: Arc::clone(&shared_adapter),
        close: Arc::clone(&close),
        handle_loss,
    };
    let driver = MultiplexDriver {
        reader,
        writer,
        adapter: shared_adapter,
        table,
        commands: command_rx,
        close,
        handle_loss: handle_loss_rx,
        terminated: false,
    };
    (handle, driver)
}
