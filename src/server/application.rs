//! Application boundary hosted by [`WireframeServer`](super::WireframeServer).
//!
//! A server application is anything a startup factory can produce and prepare
//! once into a shared [`ConnectionService`]. [`WireframeApp`] is the envelope
//! implementation; the native adapter supplies its own prepared application
//! through the same trait, which is why the server no longer carries the
//! serializer, packet, codec or connection-state type parameters.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::ConnectionService;
use crate::{
    app::{Envelope, Packet, PrepareError, PreparedApp, WireframeApp},
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

pub(crate) mod sealed {
    //! Prevent implementations outside this crate.

    /// Private supertrait sealing
    /// [`ServerApplication`](super::ServerApplication).
    pub trait Sealed {}
}

/// An application the server can prepare once and share across connections.
///
/// The trait is sealed: the server hosts the envelope
/// [`WireframeApp`] and the native adapter's application, and nothing else.
pub trait ServerApplication: sealed::Sealed + Send + Sync + 'static {
    /// Prepare the application once for a server run.
    ///
    /// # Errors
    ///
    /// Returns [`PrepareError`] when preparation fails.
    fn prepare(self) -> BoxFuture<'static, Result<Arc<dyn ConnectionService>, PrepareError>>;
}

impl<S, C, E, F> sealed::Sealed for WireframeApp<S, C, E, F>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    C: Send + 'static,
    E: Packet + 'static,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
}

impl<S, C, E, F> ServerApplication for WireframeApp<S, C, E, F>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    C: Send + 'static,
    E: Packet + 'static,
    F: FrameCodec,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    fn prepare(self) -> BoxFuture<'static, Result<Arc<dyn ConnectionService>, PrepareError>> {
        Box::pin(async move {
            let prepared: PreparedApp<S, C, E, F> = Self::prepare(self).await?;
            Ok(Arc::new(prepared) as Arc<dyn ConnectionService>)
        })
    }
}
