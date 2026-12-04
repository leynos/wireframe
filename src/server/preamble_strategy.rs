//! Paired typed decoding and rejection handling behind the server's stable type.
//!
//! Server configuration installs a decoder and its callback together here,
//! erasing the consumer's rejection type while retaining the matching callback
//! with each failure. The typed connection spawner uses this strategy without
//! adding a generic parameter to `WireframeServer`.

use std::{fmt, io, sync::Arc};

use futures::future::BoxFuture;
use tokio::net::TcpStream;

use crate::{
    metrics::{DecodeRejectionReason, PreambleRejectionReason},
    preamble::{Preamble, PreambleDecoder, PreambleRejection, read_preamble_with_decoder},
};

/// Handler paired with a typed preamble decoder.
///
/// Receives the typed consumer or framework rejection and exclusive access to
/// the stream before it closes. It may write a reason-dependent reply or no
/// reply. A read deadline does not bound this callback; server shutdown can
/// cancel it before a best-effort reply completes.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use wireframe::server::PreambleRejectionHandler;
///
/// let handler: PreambleRejectionHandler<u8> = Arc::new(|rejection, _stream| {
///     let silent = rejection.reason() == Some(&0);
///     Box::pin(async move {
///         if silent {
///             return Ok(());
///         }
///         // Write a protocol-specific response here if required.
///         Ok(())
///     })
/// });
/// ```
pub type PreambleRejectionHandler<R> = Arc<
    dyn for<'a> Fn(&'a PreambleRejection<R>, &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>>
        + Send
        + Sync
        + 'static,
>;

/// Owned failure retaining the handler that understands its erased reason.
pub(super) type ErasedRejection = Box<dyn RejectionAction>;

/// Object-safe strategy retaining a decoder and its paired rejection handler.
pub(super) trait PreambleStrategy<T>: Send + Sync {
    /// Read a bounded preamble and retain the correct handler on failure.
    fn read<'a>(
        &'a self,
        stream: &'a mut TcpStream,
    ) -> BoxFuture<'a, Result<(T, Vec<u8>), ErasedRejection>>;

    /// Construct a framework timeout with the same paired handler.
    fn timed_out(&self) -> ErasedRejection;
}

/// Bounded metric destination distinguishing policy from decoding failures.
#[derive(Clone, Copy, Debug)]
pub(super) enum RejectionCategory {
    /// A consumer policy decision uses the semantic preamble counter.
    Semantic(PreambleRejectionReason),
    /// Framework decoding and transport failures use the decode counter.
    Decode(DecodeRejectionReason),
}

impl RejectionCategory {
    /// Return the fixed reason label used by metrics and structured logs.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Semantic(reason) => reason.as_str(),
            Self::Decode(reason) => reason.as_str(),
        }
    }
}

/// Type-erased failure operations that never recover a value by downcasting.
pub(super) trait RejectionAction: fmt::Debug + Send + Sync {
    /// Fixed metric category, independent of consumer values.
    fn category(&self) -> RejectionCategory;

    /// Invoke only the handler paired with this rejection's decoder.
    fn handle<'a>(&'a self, stream: &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>>;
}

/// Decoder and handler retained together for every accepted connection.
struct TypedStrategy<D, R> {
    /// Synchronous, I/O-free decoder.
    decoder: D,
    /// Callback that understands this decoder's rejection type.
    handler: PreambleRejectionHandler<R>,
}

/// Construct the strategy without adding a server generic parameter.
pub(super) fn paired_strategy<T, D>(
    decoder: D,
    handler: PreambleRejectionHandler<D::Rejection>,
) -> Arc<dyn PreambleStrategy<T>>
where
    T: Preamble,
    D: PreambleDecoder<T>,
{
    Arc::new(TypedStrategy { decoder, handler })
}

impl<T, D> PreambleStrategy<T> for TypedStrategy<D, D::Rejection>
where
    T: Preamble,
    D: PreambleDecoder<T>,
{
    fn read<'a>(
        &'a self,
        stream: &'a mut TcpStream,
    ) -> BoxFuture<'a, Result<(T, Vec<u8>), ErasedRejection>> {
        Box::pin(async move {
            read_preamble_with_decoder(stream, |bytes| self.decoder.decode(bytes))
                .await
                .map_err(|rejection| erase_rejection(rejection, Arc::clone(&self.handler)))
        })
    }

    fn timed_out(&self) -> ErasedRejection {
        erase_rejection(PreambleRejection::TimedOut, Arc::clone(&self.handler))
    }
}

/// Typed failure and callback whose reason is erased only as an owned pair.
struct TypedRejection<R> {
    /// Consumer or framework failure delivered to the callback.
    rejection: PreambleRejection<R>,
    /// Paired callback retained even if the server configuration changes.
    handler: PreambleRejectionHandler<R>,
}

/// Erase an owned rejection together with the callback that understands it.
pub(super) fn erase_rejection<R>(
    rejection: PreambleRejection<R>,
    handler: PreambleRejectionHandler<R>,
) -> ErasedRejection
where
    R: fmt::Debug + Send + Sync + 'static,
{
    Box::new(TypedRejection { rejection, handler })
}

impl<R: fmt::Debug> fmt::Debug for TypedRejection<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TypedRejection")
            .field("rejection", &self.rejection)
            .finish_non_exhaustive()
    }
}

impl<R> RejectionAction for TypedRejection<R>
where
    R: fmt::Debug + Send + Sync + 'static,
{
    fn category(&self) -> RejectionCategory {
        match &self.rejection {
            PreambleRejection::Rejected(_) => {
                RejectionCategory::Semantic(PreambleRejectionReason::DecoderRejection)
            }
            PreambleRejection::LimitExceeded { .. } => {
                RejectionCategory::Decode(DecodeRejectionReason::LimitExceeded)
            }
            PreambleRejection::Malformed(_)
            | PreambleRejection::TimedOut
            | PreambleRejection::Io { .. }
            | PreambleRejection::InvalidDecoderOutput { .. } => {
                RejectionCategory::Decode(DecodeRejectionReason::DecodeError)
            }
        }
    }

    fn handle<'a>(&'a self, stream: &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>> {
        (self.handler)(&self.rejection, stream)
    }
}
