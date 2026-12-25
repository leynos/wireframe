//! Actions an adapter may request and the sinks that accept them.
//!
//! [`ActionSink`] issues one operation ticket per accepted dispatch, stores
//! its reply context in the shell-owned pending table, and rejects any push
//! once a close action has been accepted. [`OutboundSink`] collects the frames
//! a completion asks the driver to write.

use super::{
    contract::NativeAdapter,
    error::{AdapterContractError, NativeSessionError, ResourceKind},
    pending::PendingOperations,
    ticket::OperationTicket,
};

/// How the driver should end a connection.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseMode {
    /// Finish writing accepted output, then close the transport.
    Graceful,
    /// Close immediately without writing further output.
    Immediate,
}

/// What the driver should do after a completion's output is written.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disposition {
    /// Keep reading frames.
    Continue,
    /// Close the connection in the given mode.
    Close(CloseMode),
}

/// Why a reply context was abandoned without a completion.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AbandonCause {
    /// The connection closed, ended at stream end, or failed.
    Closed,
    /// Shutdown or drain interrupted the connection.
    Cancelled,
    /// Processing panicked; the shell releases contexts before re-raising.
    ProcessingPanicked,
}

impl std::fmt::Display for AbandonCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
            Self::ProcessingPanicked => "processing_panicked",
        })
    }
}

/// One decision an adapter returns for a complete inbound frame.
#[non_exhaustive]
pub enum Action<A: NativeAdapter + ?Sized> {
    /// Dispatch one request to the application handler.
    Dispatch {
        /// Request value handed to the handler.
        request: A::Request,
        /// Adapter-owned context needed to address the reply.
        reply_context: A::ReplyContext,
    },
    /// Send one control frame that needs no handler.
    SendControl(A::Outbound),
    /// Close the connection.
    Close(CloseMode),
}

/// A queued action after the sink has issued its ticket.
pub(crate) enum QueuedAction<A: NativeAdapter + ?Sized> {
    /// Dispatch with the ticket issued when the action was accepted.
    Dispatch {
        /// Ticket issued for this dispatch.
        ticket: OperationTicket,
        /// Request value handed to the handler.
        request: A::Request,
    },
    /// Control frame to encode and write.
    Control(A::Outbound),
    /// Close request.
    Close(CloseMode),
}

/// Sink that accepts one frame's actions and issues dispatch tickets.
///
/// The driver creates one sink per [`NativeAdapter::classify`] call. A
/// violation does not panic: the sink refuses the action, records the first
/// error, and the driver fails the session after `classify` returns.
pub struct ActionSink<'a, A: NativeAdapter + ?Sized> {
    /// Accepted actions in order.
    actions: &'a mut Vec<QueuedAction<A>>,
    /// Pending table that owns each accepted reply context.
    pending: &'a mut PendingOperations<A::ReplyContext>,
    /// Maximum actions accepted for one frame.
    limit: usize,
    /// Whether a close action has already been accepted.
    closed: bool,
    /// First rejection, reported to the driver.
    violation: Option<NativeSessionError>,
}

impl<'a, A: NativeAdapter + ?Sized> ActionSink<'a, A> {
    /// Build a sink over the driver's action list and pending table.
    pub(crate) const fn new(
        actions: &'a mut Vec<QueuedAction<A>>,
        pending: &'a mut PendingOperations<A::ReplyContext>,
        limit: usize,
    ) -> Self {
        Self {
            actions,
            pending,
            limit,
            closed: false,
            violation: None,
        }
    }

    /// Accept one action, rejecting it if the contract or a limit forbids it.
    ///
    /// A rejected action is not queued and leaves no ticket outstanding.
    pub fn push(&mut self, action: Action<A>) {
        if self.violation.is_some() {
            return;
        }
        if self.closed {
            self.reject(AdapterContractError::ActionAfterClose.into());
            return;
        }
        if self.actions.len() >= self.limit {
            self.reject(NativeSessionError::ResourceExhausted {
                kind: ResourceKind::Actions,
            });
            return;
        }
        match action {
            Action::Dispatch {
                request,
                reply_context,
            } => self.accept_dispatch(request, reply_context),
            Action::SendControl(frame) => self.actions.push(QueuedAction::Control(frame)),
            Action::Close(mode) => {
                self.actions.push(QueuedAction::Close(mode));
                self.closed = true;
            }
        }
    }

    /// Accept a dispatch action.
    pub fn dispatch(&mut self, request: A::Request, reply_context: A::ReplyContext) {
        self.push(Action::Dispatch {
            request,
            reply_context,
        });
    }

    /// Accept a control-frame action.
    pub fn send_control(&mut self, frame: A::Outbound) { self.push(Action::SendControl(frame)); }

    /// Accept a close action.
    pub fn close(&mut self, mode: CloseMode) { self.push(Action::Close(mode)); }

    /// Return the first violation recorded by this sink, if any.
    pub(crate) const fn take_violation(&mut self) -> Option<NativeSessionError> {
        self.violation.take()
    }

    /// Store a rejection and leave the sink in a refused state.
    fn reject(&mut self, error: NativeSessionError) {
        if self.violation.is_none() {
            self.violation = Some(error);
        }
    }

    /// Issue a ticket and store the context, or record a resource error.
    fn accept_dispatch(&mut self, request: A::Request, reply_context: A::ReplyContext) {
        match self.pending.reserve(reply_context) {
            Ok(ticket) => self
                .actions
                .push(QueuedAction::Dispatch { ticket, request }),
            Err(error) => self.reject(error.into()),
        }
    }
}

/// Sink that collects the outbound frames one completion writes.
pub struct OutboundSink<'a, O> {
    /// Frames to encode and write, in order.
    frames: &'a mut Vec<O>,
}

impl<'a, O> OutboundSink<'a, O> {
    /// Build a sink over the driver's output list.
    pub(crate) const fn new(frames: &'a mut Vec<O>) -> Self { Self { frames } }

    /// Queue one outbound frame.
    pub fn send(&mut self, frame: O) { self.frames.push(frame); }
}
