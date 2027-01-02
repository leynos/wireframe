//! Erased connection service served by the accept loop.
//!
//! The accept loop and connection spawner are protocol-neutral: they read the
//! optional preamble and hand the rewind stream to a prepared
//! [`ConnectionService`]. [`PreparedApp`] is the envelope path's implementation;
//! a native application supplies its own through
//! [`ServerApplication`](super::ServerApplication). Erasing the frame type here
//! keeps the serializer, codec and envelope bounds out of the spawner.

use std::io;

use futures::future::BoxFuture;
use tokio::net::TcpStream;

use crate::{
    app::{Envelope, Packet, PreparedApp},
    close::ConnectionStop,
    codec::FrameCodec,
    frame::FrameMetadata,
    hooks::ConnectionOrigin,
    message::{DecodeWith, EncodeWith},
    rewind_stream::RewindStream,
    serializer::Serializer,
};

/// Accept-side facts the server resolved before handing a connection over.
///
/// The fields stay crate-private so a service implementation receives the
/// stop signals and origin the server built without being able to forge them.
pub struct ConnectionServiceContext {
    /// Stop and drain signals the connection observes.
    pub(crate) stop: ConnectionStop,
    /// Peer address and accepted preamble the handshake resolved.
    pub(crate) origin: ConnectionOrigin,
}

impl ConnectionServiceContext {
    /// Pair the accept-side stop signals with the resolved origin.
    pub(crate) const fn new(stop: ConnectionStop, origin: ConnectionOrigin) -> Self {
        Self { stop, origin }
    }
}

pub(crate) mod sealed {
    //! Prevent implementations outside this crate.

    /// Private supertrait sealing [`ConnectionService`](super::ConnectionService).
    pub trait Sealed {}
}

/// A prepared application that can serve one handshaken connection.
///
/// Implemented by [`PreparedApp`] for the envelope path and by the native
/// adapter's prepared application. The accept loop holds an
/// `Arc<dyn ConnectionService>` and never sees the frame type.
pub trait ConnectionService: sealed::Sealed + Send + Sync + 'static {
    /// Serve one connection to completion, including its teardown.
    fn serve(
        &self,
        stream: RewindStream<TcpStream>,
        context: ConnectionServiceContext,
    ) -> BoxFuture<'_, io::Result<()>>;
}

impl<S, C, E, F> sealed::Sealed for PreparedApp<S, C, E, F>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    C: Send + 'static,
    E: Packet + 'static,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
}

impl<S, C, E, F> ConnectionService for PreparedApp<S, C, E, F>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    C: Send + 'static,
    E: Packet + 'static,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    fn serve(
        &self,
        stream: RewindStream<TcpStream>,
        context: ConnectionServiceContext,
    ) -> BoxFuture<'_, io::Result<()>> {
        let ConnectionServiceContext { stop, origin } = context;
        Box::pin(self.handle_connection_with_shutdown(stream, stop, origin))
    }
}
