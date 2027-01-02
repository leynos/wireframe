//! Per-connection session loop for the serial native driver.
//!
//! The session borrows the shell-owned pending table and adapter state while
//! it reads frames, carries out actions and awaits handler completions.

use std::sync::atomic::AtomicBool;

use bytes::BytesMut;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tracing::{Instrument, trace};

use super::{AdapterCallGuard, read, write};
#[cfg(feature = "metrics")]
use crate::metrics::native_sessions;
use crate::{
    adapter::{
        ActionSink,
        CloseMode,
        Disposition,
        FrameLimits,
        NativeAdapter,
        NativeFraming,
        NativeHandler,
        NativeRequestContext,
        NativeSessionError,
        Operation,
        OperationTicket,
        OutboundSink,
        action::QueuedAction,
        pending::PendingOperations,
    },
    app::{ConnectionView, PublishedConnection},
};

/// How the frame loop ended.
pub(super) enum LoopExit {
    /// The peer closed cleanly between frames.
    EndOfStream,
    /// An action or completion asked to close.
    Close(CloseMode),
    /// Shutdown or drain interrupted the loop.
    Cancelled,
}

/// What one inbound frame asks the loop to do next.
enum FrameFlow {
    /// Keep reading.
    Continue,
    /// Close after this frame.
    Close(CloseMode),
}

/// Per-connection loop state borrowing the shell's retained tables.
pub(super) struct Session<'a, A, Fr, H, W>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    W: AsyncRead + AsyncWrite + Send + Unpin,
{
    /// Protocol adapter.
    pub(super) adapter: &'a A,
    /// Application handler.
    pub(super) handler: &'a H,
    /// Adapter per-connection state.
    pub(super) state: &'a mut A::State,
    /// Shell-owned pending reply contexts.
    pub(super) pending: &'a mut PendingOperations<A::ReplyContext>,
    /// Connection view lent to the adapter and handlers.
    pub(super) view: ConnectionView<'a>,
    /// Read half of the transport.
    pub(super) reader: ReadHalf<W>,
    /// Write half of the transport.
    pub(super) writer: WriteHalf<W>,
    /// Per-connection decoder.
    pub(super) decoder: Fr::Decoder,
    /// Per-connection encoder.
    pub(super) encoder: Fr::Encoder,
    /// Byte caps enforced by the driver.
    pub(super) limits: FrameLimits,
    /// Per-frame action limit.
    pub(super) action_limit: usize,
    /// Inbound read buffer.
    pub(super) inbound_buf: BytesMut,
    /// Set when a panic unwinds through an adapter call.
    pub(super) torn: &'a AtomicBool,
    /// Published connection kept alive for the whole session.
    pub(super) _published: PublishedConnection<()>,
}

impl<A, Fr, H, W> Session<'_, A, Fr, H, W>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    W: AsyncRead + AsyncWrite + Send + Unpin,
{
    /// Read and handle frames until one asks to stop or the stream ends.
    pub(super) async fn run_frames(&mut self) -> Result<LoopExit, NativeSessionError> {
        loop {
            let cap = self.limits.inbound();
            let Some(frame) = read::read_frame(
                &mut self.reader,
                &mut self.decoder,
                &mut self.inbound_buf,
                cap,
            )
            .await?
            else {
                return Ok(LoopExit::EndOfStream);
            };
            match self.dispatch_frame(frame).await? {
                FrameFlow::Continue => {}
                FrameFlow::Close(mode) => return Ok(LoopExit::Close(mode)),
            }
        }
    }

    /// Classify one frame and carry out its actions in order.
    async fn dispatch_frame(&mut self, frame: A::Inbound) -> Result<FrameFlow, NativeSessionError> {
        let actions = self.classify_frame(frame)?;
        if actions.is_empty() {
            trace!("native frame consumed without output");
        }
        self.run_actions(actions).await
    }

    /// Ask the adapter what one frame means and collect its actions.
    fn classify_frame(
        &mut self,
        frame: A::Inbound,
    ) -> Result<Vec<QueuedAction<A>>, NativeSessionError> {
        let mut actions = Vec::new();
        let violation = {
            let mut sink = ActionSink::new(&mut actions, &mut *self.pending, self.action_limit);
            {
                let _guard = AdapterCallGuard::new(self.torn);
                self.adapter
                    .classify(&mut *self.state, frame, &mut sink)
                    .map_err(NativeSessionError::adapter)?;
            }
            sink.take_violation()
        };
        if let Some(error) = violation {
            return Err(error);
        }
        Ok(actions)
    }

    /// Execute accepted actions in order until one closes.
    async fn run_actions(
        &mut self,
        actions: Vec<QueuedAction<A>>,
    ) -> Result<FrameFlow, NativeSessionError> {
        for action in actions {
            if let Some(flow) = self.apply_action(action).await? {
                return Ok(flow);
            }
        }
        Ok(FrameFlow::Continue)
    }

    /// Carry out one accepted action, returning a flow when it closes.
    async fn apply_action(
        &mut self,
        action: QueuedAction<A>,
    ) -> Result<Option<FrameFlow>, NativeSessionError> {
        match action {
            QueuedAction::Control(frame) => {
                self.write_outbound([frame]).await?;
                Ok(None)
            }
            QueuedAction::Dispatch { ticket, request } => Ok(self
                .dispatch(ticket, request)
                .instrument(tracing::debug_span!("native.dispatch"))
                .await?
                .map(FrameFlow::Close)),
            QueuedAction::Close(mode) => Ok(Some(FrameFlow::Close(mode))),
        }
    }

    /// Await one handler completion and write the adapter's reply.
    ///
    /// Output accepted before the handler runs is flushed first, and the
    /// operation stays in the pending table while the handler runs, so a
    /// handler panic or an interrupt leaves the shell able to abandon it with
    /// the matching cause.
    async fn dispatch(
        &mut self,
        ticket: OperationTicket,
        request: A::Request,
    ) -> Result<Option<CloseMode>, NativeSessionError> {
        self.writer
            .flush()
            .await
            .map_err(NativeSessionError::Transport)?;
        let context = NativeRequestContext::new(self.view.clone(), ticket);
        #[cfg(feature = "metrics")]
        let start = native_sessions::dispatched();
        let completion = self.handler.handle(request, context).await;
        #[cfg(feature = "metrics")]
        native_sessions::handler_returned(start);
        let operation = self
            .pending
            .take(ticket)
            .map_err(NativeSessionError::from)?;
        #[cfg(feature = "metrics")]
        native_sessions::settled(None, 1);
        let disposition = self.complete_operation(operation, completion).await?;
        Ok(match disposition {
            Disposition::Continue => None,
            Disposition::Close(mode) => Some(mode),
        })
    }

    /// Call the adapter's completion path and write its frames.
    async fn complete_operation(
        &mut self,
        operation: Operation<A::ReplyContext>,
        completion: A::Completion,
    ) -> Result<Disposition, NativeSessionError> {
        let mut frames = Vec::new();
        let disposition = {
            let mut sink = OutboundSink::new(&mut frames);
            let _guard = AdapterCallGuard::new(self.torn);
            self.adapter
                .complete(&mut *self.state, operation, completion, &mut sink)
                .map_err(NativeSessionError::adapter)?
        };
        self.write_outbound(frames).await?;
        Ok(disposition)
    }

    /// Encode, cap-check, write and flush a batch of outbound frames.
    async fn write_outbound<I>(&mut self, frames: I) -> Result<(), NativeSessionError>
    where
        I: IntoIterator<Item = A::Outbound>,
    {
        write::write_frames(
            &mut self.writer,
            &mut self.encoder,
            frames,
            self.limits.outbound(),
        )
        .await
    }
}
