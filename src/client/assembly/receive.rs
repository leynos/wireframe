//! Shared poll-based logical receive path for unary and streaming callers.
//!
//! Both `receive` and [`ResponseStream`](crate::client::ResponseStream) read
//! from the same framed transport. When an assembly layer is enabled, one
//! logical message may span several physical frames, so the read is expressed
//! as a poll that absorbs frames until a message completes, the transport
//! stalls, or the per-poll frame budget is exhausted.

use std::{
    future::{Future, poll_fn},
    pin::Pin,
    task::{Context, Poll},
    time::Instant,
};

use bytes::BytesMut;
use futures::Stream;

use super::Absorbed;
use crate::{
    client::{ClientError, FrameOrigin, WireframeClient, runtime::ClientStream},
    codec::FrameCodec,
    serializer::Serializer,
};

/// Result of polling one physical frame on the assembled receive path.
enum FramePoll {
    /// The transport has no frame ready.
    Pending,
    /// The transport closed.
    Eof,
    /// The frame was absorbed but did not complete a logical message.
    Absorbed,
    /// A complete logical message is ready.
    Complete(BytesMut),
    /// The frame could not be read, hooked, or absorbed.
    Failed(ClientError),
}

impl<S, T, C, F> WireframeClient<S, T, C, F>
where
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    /// Poll the next logical message and return its frame bytes.
    ///
    /// With no assembly layer enabled this is one physical frame, preserving
    /// the original payload hand-off and hook behaviour. With a layer enabled
    /// it absorbs physical frames until one logical message completes.
    pub(crate) fn poll_logical_frame(
        &mut self,
        cx: &mut Context<'_>,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
    ) -> Poll<Option<Result<BytesMut, ClientError>>> {
        let poll = if self.assembly.is_enabled() {
            self.poll_assembled_frame(cx, origin, correlation_id)
        } else {
            self.poll_physical_frame(cx, origin, correlation_id)
        };
        match poll {
            Poll::Pending => self.poll_assembly_deadline(cx),
            ready @ Poll::Ready(_) => ready,
        }
    }

    /// Arm the partial-assembly timer while the transport is idle.
    ///
    /// The timer is retained across polls so a wake registered while the reader
    /// is pending is not lost. The interval is normally updated by a frame that
    /// leaves a message incomplete; polling it here means a deadline set during
    /// the wait is still enforced.
    fn poll_assembly_deadline(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<BytesMut, ClientError>>> {
        let Some(deadline) = self.assembly.deadline() else {
            self.assembly.sleep = None;
            self.assembly.sleep_deadline = None;
            return Poll::Pending;
        };
        if Instant::now() >= deadline {
            let err = self.assembly.timeout_error();
            return Poll::Ready(Some(Err(err)));
        }
        if self.assembly.sleep_deadline != Some(deadline) {
            self.assembly.sleep = Some(Box::pin(tokio::time::sleep_until(
                tokio::time::Instant::from_std(deadline),
            )));
            self.assembly.sleep_deadline = Some(deadline);
        }
        let Some(sleep) = self.assembly.sleep.as_mut() else {
            return Poll::Pending;
        };
        if sleep.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }

        self.assembly.sleep = None;
        self.assembly.sleep_deadline = None;
        let err = self.assembly.timeout_error();
        Poll::Ready(Some(Err(err)))
    }

    /// Poll exactly one physical frame.
    fn poll_physical_frame(
        &mut self,
        cx: &mut Context<'_>,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
    ) -> Poll<Option<Result<BytesMut, ClientError>>> {
        match Pin::new(&mut self.framed).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(ClientError::from(err)))),
            Poll::Ready(Some(Ok(frame))) => {
                let mut bytes = F::into_payload_buffer(frame);
                match self.invoke_inbound_hooks(&mut bytes, origin, correlation_id) {
                    Ok(()) => Poll::Ready(Some(Ok(bytes))),
                    Err(source) => {
                        Poll::Ready(Some(Err(ClientError::HookRejected { origin, source })))
                    }
                }
            }
        }
    }

    /// Poll physical frames until one logical message completes.
    fn poll_assembled_frame(
        &mut self,
        cx: &mut Context<'_>,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
    ) -> Poll<Option<Result<BytesMut, ClientError>>> {
        for _ in 0..super::MAX_FRAMES_PER_POLL {
            if self.is_assembly_expired() {
                let err = self.assembly.timeout_error();
                return Poll::Ready(Some(Err(err)));
            }

            match self.poll_one_physical_frame(cx, origin, correlation_id) {
                FramePoll::Pending => return Poll::Pending,
                FramePoll::Eof => return Poll::Ready(None),
                FramePoll::Failed(err) => return Poll::Ready(Some(Err(err))),
                FramePoll::Complete(message) => return Poll::Ready(Some(Ok(message))),
                FramePoll::Absorbed => {}
            }
        }

        // Frames may still be buffered, so yield cooperatively rather than
        // letting a busy peer monopolize one task poll.
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    /// Poll one physical frame and feed it through the assembly layers.
    fn poll_one_physical_frame(
        &mut self,
        cx: &mut Context<'_>,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
    ) -> FramePoll {
        match Pin::new(&mut self.framed).poll_next(cx) {
            Poll::Pending => FramePoll::Pending,
            Poll::Ready(None) => FramePoll::Eof,
            Poll::Ready(Some(Err(err))) => FramePoll::Failed(ClientError::from(err)),
            Poll::Ready(Some(Ok(frame))) => self.absorb_frame(frame, origin, correlation_id),
        }
    }

    /// Run inbound hooks and the assembly layers for one physical frame.
    fn absorb_frame(
        &mut self,
        frame: F::Frame,
        origin: FrameOrigin,
        correlation_id: Option<u64>,
    ) -> FramePoll {
        let mut bytes = F::into_payload_buffer(frame);
        if let Err(source) = self.invoke_inbound_hooks(&mut bytes, origin, correlation_id) {
            return FramePoll::Failed(ClientError::HookRejected { origin, source });
        }
        match self.assembly.absorb(&self.serializer, &bytes) {
            Ok(Absorbed::Complete(message)) => FramePoll::Complete(message),
            Ok(Absorbed::Pending) => FramePoll::Absorbed,
            Err(err) => FramePoll::Failed(err),
        }
    }

    /// Return whether the pending assembly deadline has passed.
    fn is_assembly_expired(&self) -> bool {
        self.assembly
            .deadline()
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// Await the next logical message for a unary receive.
    ///
    /// The shared poll arms the assembly deadline whenever a frame leaves a
    /// partial behind, so a message that never completes is reported as a
    /// typed timeout rather than waiting for the peer to close.
    pub(crate) async fn receive_logical_bytes(&mut self) -> Result<BytesMut, ClientError> {
        let received = poll_fn(|cx| self.poll_logical_frame(cx, FrameOrigin::Response, None)).await;

        match received {
            Some(Ok(bytes)) => Ok(bytes),
            Some(Err(err)) => Err(err),
            None => Err(ClientError::disconnected()),
        }
    }
}
