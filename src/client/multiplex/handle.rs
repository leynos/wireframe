//! Cloneable request handles for multiplexed client sessions.
//!
//! A handle is cheap to clone and safe to share: it owns no transport state,
//! only a submission channel and a view of the session's pending table. Every
//! call registers its key before the request can reach the wire, so a reply is
//! routed to the right waiter even when several calls are outstanding.

use std::{future::Future, sync::Arc};

use bytes::Bytes;
use tokio::sync::{Notify, mpsc};
use tracing::Instrument;

use super::{
    adapter::FrameCorrelation,
    pending::{PendingTable, RegistrationId},
};
use crate::{
    client::ClientError,
    codec::FrameCodec,
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

/// A cloneable handle for submitting requests to a multiplexed session.
///
/// Calls borrow the handle immutably, so one handle can drive any number of
/// concurrent requests. The caller supplies the correlation key; the handle
/// stamps it through the session's [`FrameCorrelation`] adapter and never
/// allocates one itself.
///
/// # Key ownership
///
/// The caller owns key allocation and reuse. A published key stays reserved
/// until its reply arrives or the session closes, and an abandoned request
/// keeps its key reserved so a late reply cannot reach a new request. Dropping
/// a waiter before its request is published releases the key at once. Reusing
/// a key while it is still reserved fails with
/// [`ClientError::DuplicateCorrelationKey`].
///
/// # Examples
///
/// ```no_run
/// use wireframe::client::{ClientError, MultiplexHandle};
///
/// # async fn example<A>(
/// #     session: MultiplexHandle<wireframe::codec::LengthDelimitedFrameCodec, A>,
/// # ) -> Result<(), ClientError>
/// # where
/// #     A: wireframe::client::FrameCorrelation<Frame = bytes::Bytes, Key = u32>,
/// # {
/// let first = session.clone();
/// let second = session;
/// let request = bytes::Bytes::from_static(b"ping");
/// let (a, b) = tokio::join!(
///     first.call_payload(10, request.clone()),
///     second.call_payload(11, request),
/// );
/// assert!(a.is_ok() && b.is_ok());
/// # Ok(())
/// # }
/// ```
pub struct MultiplexHandle<C, A>
where
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    /// Pending replies shared with the driver and every clone.
    pub(super) table: Arc<PendingTable<A::Key, C::Frame>>,
    /// Requests awaiting a write.
    pub(super) commands: mpsc::Sender<(A::Key, C::Frame, RegistrationId)>,
    /// Codec used to wrap payloads into frames.
    pub(super) codec: C,
    /// Protocol's correlation authority.
    pub(super) adapter: Arc<A>,
    /// Wakes the driver when closure is requested.
    pub(super) close: Arc<Notify>,
    /// Signals the driver when the last handle is dropped.
    pub(super) handle_loss: mpsc::Sender<()>,
}

impl<C, A> MultiplexHandle<C, A>
where
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    /// Register, stamp, submit, and await one framed request.
    ///
    /// The key is reserved before `frame` is stamped, so a concurrent caller
    /// cannot claim it between registration and submission. If the session has
    /// already terminated, registration fails with
    /// [`ClientError::SessionClosed`].
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::DuplicateCorrelationKey`] when the key is
    /// outstanding, [`ClientError::PendingLimitReached`] when the table is
    /// full, or [`ClientError::SessionClosed`] when the session ends before the
    /// reply arrives.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::client::{ClientError, MultiplexHandle};
    ///
    /// # async fn example<A>(
    /// #     session: MultiplexHandle<wireframe::codec::LengthDelimitedFrameCodec, A>,
    /// # ) -> Result<(), ClientError>
    /// # where
    /// #     A: wireframe::client::FrameCorrelation<Frame = bytes::Bytes, Key = u32>,
    /// # {
    /// let request = bytes::Bytes::from_static(b"ping");
    /// let reply = session.call_frame(10, request).await?;
    /// assert!(!reply.is_empty());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn call_frame(&self, key: A::Key, frame: C::Frame) -> Result<C::Frame, ClientError> {
        self.traced(key, |call_key| self.call_frame_inner(call_key, frame))
            .await
    }

    /// Run `exchange` under one `multiplex_call` span keyed by `key`.
    ///
    /// The span records `ok` only when the whole exchange succeeds, including
    /// any request serialization and reply decoding around the frame exchange.
    async fn traced<F, Fut, R>(&self, key: A::Key, exchange: F) -> Result<R, ClientError>
    where
        F: FnOnce(A::Key) -> Fut,
        Fut: Future<Output = Result<R, ClientError>>,
    {
        let span = tracing::debug_span!(
            "multiplex_call",
            key = ?key,
            result = tracing::field::Empty
        );
        let outcome = exchange(key).instrument(span.clone()).await;
        span.record("result", if outcome.is_ok() { "ok" } else { "err" });
        outcome
    }

    /// Run one call without a span.
    async fn call_frame_inner(
        &self,
        key: A::Key,
        mut frame: C::Frame,
    ) -> Result<C::Frame, ClientError> {
        let waiter = self.table.register(key.clone())?;
        let registration = waiter.registration();
        self.adapter.stamp_key(&mut frame, &key);
        if self
            .commands
            .send((key, frame, registration))
            .await
            .is_err()
        {
            return Err(ClientError::session_closed(false));
        }
        waiter.wait().await
    }

    /// Wrap `payload` unchanged and submit it as one framed request.
    ///
    /// The codec decides how the payload is framed; the adapter stamps the key
    /// into that frame's header. This is the path for protocols whose request
    /// bytes are not a wireframe envelope.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`call_frame`](Self::call_frame).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::client::{ClientError, MultiplexHandle};
    ///
    /// # async fn example<A>(
    /// #     session: MultiplexHandle<wireframe::codec::LengthDelimitedFrameCodec, A>,
    /// # ) -> Result<(), ClientError>
    /// # where
    /// #     A: wireframe::client::FrameCorrelation<Frame = bytes::Bytes, Key = u32>,
    /// # {
    /// let reply = session
    ///     .call_payload(12, bytes::Bytes::from_static(b"login"))
    ///     .await?;
    /// assert!(!reply.is_empty());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn call_payload(&self, key: A::Key, payload: Bytes) -> Result<C::Frame, ClientError> {
        self.traced(key, |call_key| async move {
            let frame = self.codec.wrap_payload(payload);
            self.call_frame_inner(call_key, frame).await
        })
        .await
    }

    /// Wrap `payload` and exchange it without a new span.
    async fn call_payload_inner(
        &self,
        key: A::Key,
        payload: Bytes,
    ) -> Result<C::Frame, ClientError> {
        let frame = self.codec.wrap_payload(payload);
        self.call_frame_inner(key, frame).await
    }

    /// Serialize `request`, submit it, and decode the waiter's reply.
    ///
    /// Request bytes are produced by the supplied [`Serializer`] and decoded
    /// with the same serializer, so this method suits protocols whose payload
    /// is an ordinary wireframe message even though the correlation key lives
    /// in the frame header.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Serialize`] when the request cannot be encoded,
    /// [`ClientError::Wireframe`] with a protocol decode error when the reply
    /// cannot be decoded, or the same session errors as
    /// [`call_frame`](Self::call_frame).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::client::{ClientError, MultiplexHandle};
    ///
    /// #[derive(bincode::Encode, bincode::BorrowDecode)]
    /// struct Ping(u8);
    ///
    /// #[derive(bincode::Encode, bincode::BorrowDecode)]
    /// struct Pong(u8);
    ///
    /// # async fn example<A>(
    /// #     session: MultiplexHandle<wireframe::codec::LengthDelimitedFrameCodec, A>,
    /// # ) -> Result<(), ClientError>
    /// # where
    /// #     A: wireframe::client::FrameCorrelation<Frame = bytes::Bytes, Key = u32>,
    /// # {
    /// let pong: Pong = session
    ///     .call_with(&wireframe::serializer::BincodeSerializer, 13, &Ping(7))
    ///     .await?;
    /// assert_eq!(pong.0, 7);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn call_with<S, Req, Resp>(
        &self,
        serializer: &S,
        key: A::Key,
        request: &Req,
    ) -> Result<Resp, ClientError>
    where
        S: Serializer,
        Req: EncodeWith<S>,
        Resp: DecodeWith<S>,
    {
        self.traced(key, |call_key| async move {
            let payload = serializer
                .serialize(request)
                .map_err(ClientError::Serialize)?;
            let frame = self
                .call_payload_inner(call_key.clone(), Bytes::from(payload))
                .await?;
            let (response, _) = serializer
                .deserialize::<Resp>(C::frame_payload(&frame))
                .map_err(ClientError::decode)?;
            Ok(response)
        })
        .await
    }

    /// Return the number of requests the session still retains.
    ///
    /// Abandoned requests count until their reply arrives or the session
    /// closes, so this is an occupancy figure, not a count of live waiters.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::client::{ClientError, MultiplexHandle};
    ///
    /// # fn example<A>(
    /// #     session: MultiplexHandle<wireframe::codec::LengthDelimitedFrameCodec, A>,
    /// # )
    /// # where
    /// #     A: wireframe::client::FrameCorrelation<Frame = bytes::Bytes, Key = u32>,
    /// # {
    /// assert_eq!(session.pending_count(), 0);
    /// # }
    /// ```
    #[must_use]
    pub fn pending_count(&self) -> usize { self.table.pending_count() }

    /// Return the configured outstanding-request limit.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::client::{ClientError, MultiplexHandle};
    ///
    /// # fn example<A>(
    /// #     session: MultiplexHandle<wireframe::codec::LengthDelimitedFrameCodec, A>,
    /// # )
    /// # where
    /// #     A: wireframe::client::FrameCorrelation<Frame = bytes::Bytes, Key = u32>,
    /// # {
    /// assert!(session.pending_limit() >= 1);
    /// # }
    /// ```
    #[must_use]
    pub fn pending_limit(&self) -> usize { self.table.limit() }

    /// Return how many inbound frames matched no waiter.
    ///
    /// The count covers frames the adapter marked as non-replies, replies
    /// whose key was unknown or not yet published, and replies whose waiter
    /// had already gone away.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::client::{ClientError, MultiplexHandle};
    ///
    /// # fn example<A>(
    /// #     session: MultiplexHandle<wireframe::codec::LengthDelimitedFrameCodec, A>,
    /// # )
    /// # where
    /// #     A: wireframe::client::FrameCorrelation<Frame = bytes::Bytes, Key = u32>,
    /// # {
    /// assert_eq!(session.unmatched_frames(), 0);
    /// # }
    /// ```
    #[must_use]
    pub fn unmatched_frames(&self) -> usize { self.table.unmatched_frames() }

    /// Close the session.
    ///
    /// Admission closes immediately, so later calls fail with
    /// [`ClientError::SessionClosed`] carrying `published: false`. The driver
    /// wakes, settles every retained waiter with its true publication state,
    /// shuts down the write half, and returns. Calling this more than once is
    /// harmless.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::client::{ClientError, MultiplexHandle};
    ///
    /// # fn example<A>(
    /// #     session: MultiplexHandle<wireframe::codec::LengthDelimitedFrameCodec, A>,
    /// # )
    /// # where
    /// #     A: wireframe::client::FrameCorrelation<Frame = bytes::Bytes, Key = u32>,
    /// # {
    /// session.close();
    /// session.close();
    /// # }
    /// ```
    pub fn close(&self) {
        self.table.fence();
        self.close.notify_waiters();
    }
}

impl<C, A> Clone for MultiplexHandle<C, A>
where
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    fn clone(&self) -> Self {
        Self {
            table: Arc::clone(&self.table),
            commands: self.commands.clone(),
            codec: self.codec.clone(),
            adapter: Arc::clone(&self.adapter),
            close: Arc::clone(&self.close),
            handle_loss: self.handle_loss.clone(),
        }
    }
}
