//! Bounds that make one write abandonable without discarding ready output.
//!
//! A write is raced against the server stop token and a caller-supplied grace
//! deadline, and a ready write is always preferred: a cancellation observed
//! while the transport still accepts frames must not discard output it would
//! have taken. These helpers live apart from the actor's own write scheduling
//! so both the actor and the app layer share one bound definition.

use std::future::Future;

use tokio_util::sync::CancellationToken;

/// How a write ended when it was raced against its bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WriteBound {
    /// The write completed; its own result reports success or failure.
    Finished,
    /// The server stopped while the write was still pending.
    Stopped,
    /// The peer stayed unobservable for a whole grace interval.
    GraceExpired,
}

impl WriteBound {
    /// Whether the write reached the transport.
    ///
    /// Every caller treats both remaining outcomes as "abandon the write", so
    /// they ask this rather than matching all three variants themselves.
    #[must_use]
    pub(crate) const fn is_finished(self) -> bool { matches!(self, Self::Finished) }

    /// Whether the idle grace, rather than a shutdown, abandoned the write.
    ///
    /// Only this outcome means the peer stopped reading, which is what the
    /// callers warn about.
    #[must_use]
    pub(crate) const fn is_grace_expired(self) -> bool { matches!(self, Self::GraceExpired) }
}

/// Outcome of a bounded write that keeps what the write itself reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BoundedWrite<T> {
    /// The write finished, reporting its own result.
    Finished(T),
    /// The server stopped while the write was still pending.
    Stopped,
    /// The bound expired while the write was still pending.
    GraceExpired,
}

/// Await `write`, abandoning it if it cannot finish within its bounds.
///
/// The app layer drives writes the actor does not own — one pushed frame
/// written while the inbound loop waits, and another written while a handler
/// runs. Both face the same back-pressure, and both need the same bounds the
/// actor applies to its own output: the server stop token, and the idle grace
/// once the peer can no longer be observed. Callers rebuild the deadline for
/// each frame so the grace measures idleness rather than a batch's duration.
///
/// A ready write is preferred, for the same reason
/// [`crate::connection::ConnectionActor::flush_or_cancel`] prefers it: a
/// cancellation observed while the transport is still accepting frames must
/// not discard output it would have taken. Only a write that would block is
/// raced against `shutdown` and `grace`.
///
/// `grace` is a deadline the caller has already started or is about to start,
/// because when it begins depends on when the peer stopped being observable,
/// not on this call.
///
/// # Errors
///
/// Returns the transport error reported by `write`.
///
/// # Examples
///
/// ```ignore
/// let write = frame_sink.send_push(frame);
/// let bound = write_before_bound(write, &shutdown, grace).await?;
/// if !bound.is_finished() {
///     return Ok(None);
/// }
/// ```
pub(crate) async fn write_before_bound<W, G>(
    write: W,
    shutdown: &CancellationToken,
    grace: G,
) -> std::io::Result<WriteBound>
where
    W: Future<Output = std::io::Result<()>>,
    G: Future<Output = ()>,
{
    Ok(
        match write_before_bound_with(write, shutdown, grace).await? {
            BoundedWrite::Finished(()) => WriteBound::Finished,
            BoundedWrite::Stopped => WriteBound::Stopped,
            BoundedWrite::GraceExpired => WriteBound::GraceExpired,
        },
    )
}

/// Await `write` under the same bounds, preserving its completion value.
///
/// A write may report something the caller must act on even when it finishes,
/// such as a frame discarded at a close boundary rather than written. The
/// plain [`write_before_bound`] is this helper for a write that reports `()`.
///
/// # Errors
///
/// Returns the transport error reported by `write`.
pub(crate) async fn write_before_bound_with<W, G, T>(
    write: W,
    shutdown: &CancellationToken,
    grace: G,
) -> std::io::Result<BoundedWrite<T>>
where
    W: Future<Output = std::io::Result<T>>,
    G: Future<Output = ()>,
{
    tokio::pin!(write);
    tokio::pin!(grace);
    tokio::select! {
        biased;
        result = &mut write => result.map(BoundedWrite::Finished),
        () = shutdown.cancelled() => Ok(BoundedWrite::Stopped),
        () = &mut grace => Ok(BoundedWrite::GraceExpired),
    }
}
