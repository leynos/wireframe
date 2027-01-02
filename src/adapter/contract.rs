//! The native adapter and handler contract.
//!
//! An adapter receives one complete native frame, returns bounded actions, and
//! later turns a completion into native outbound frames. It keeps whatever it
//! needs to address the reply in its own reply-context type; nothing here
//! mentions an envelope, a serializer, a route number or an integer
//! correlation value.

use std::future::Future;

use super::{
    action::{AbandonCause, ActionSink, Disposition, OutboundSink},
    ticket::OperationTicket,
};
use crate::app::ConnectionView;

/// One dispatched request's reply context together with its local ticket.
///
/// Deliberately not `Clone`: the context is consumed exactly once by
/// [`NativeAdapter::complete`] or [`NativeAdapter::abandon`].
pub struct Operation<C> {
    /// Ticket issued when the dispatch was accepted.
    ticket: OperationTicket,
    /// Adapter-owned reply context.
    context: C,
}

impl<C> Operation<C> {
    /// Pair a ticket with its context.
    pub(crate) const fn new(ticket: OperationTicket, context: C) -> Self {
        Self { ticket, context }
    }

    /// Return the local operation ticket.
    #[must_use]
    pub const fn ticket(&self) -> OperationTicket { self.ticket }

    /// Borrow the reply context, for diagnostics only.
    #[must_use]
    pub const fn context(&self) -> &C { &self.context }

    /// Split the operation into its ticket and reply context.
    #[must_use]
    pub fn into_parts(self) -> (OperationTicket, C) { (self.ticket, self.context) }
}

/// Protocol adapter turning native frames into actions and completions into
/// replies.
///
/// `classify`, `complete` and `abandon` are synchronous and must be bounded:
/// they run on the connection task and never await. All associated types are
/// `Send + 'static`; the adapter itself is `Send + Sync` and its per-connection
/// state is `Send` only.
pub trait NativeAdapter: Send + Sync + 'static {
    /// Complete inbound frame type.
    type Inbound: Send + 'static;

    /// Outbound frame type.
    type Outbound: Send + 'static;

    /// Application request extracted from an inbound frame.
    type Request: Send + 'static;

    /// Value the application handler returns.
    type Completion: Send + 'static;

    /// Adapter-private context needed to address a reply.
    type ReplyContext: Send + 'static;

    /// Per-connection adapter state.
    type State: Send + 'static;

    /// Adapter failure type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Create the per-connection state once setup has produced its value.
    fn open(&self, connection: &ConnectionView<'_>) -> Self::State;

    /// Decide what one complete inbound frame means.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the adapter itself fails.
    fn classify(
        &self,
        state: &mut Self::State,
        frame: Self::Inbound,
        actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), Self::Error>;

    /// Turn a handler completion into outbound frames and a disposition.
    ///
    /// # Errors
    ///
    /// Returns `Self::Error` when the adapter cannot encode the completion.
    #[expect(
        clippy::too_many_arguments,
        reason = "the prescribed NativeAdapter contract names state, operation, completion and \
                  sink"
    )]
    fn complete(
        &self,
        state: &mut Self::State,
        operation: Operation<Self::ReplyContext>,
        completion: Self::Completion,
        out: &mut OutboundSink<'_, Self::Outbound>,
    ) -> Result<Disposition, Self::Error>;

    /// Release a reply context whose operation will never complete.
    ///
    /// The adapter receives no sink: abandonment cannot write output.
    fn abandon(
        &self,
        state: &mut Self::State,
        operation: Operation<Self::ReplyContext>,
        cause: AbandonCause,
    );
}

/// Application-side handler invoked for each dispatched request.
pub trait NativeHandler<A: NativeAdapter>: Send + Sync + 'static {
    /// Handle one request and return its completion.
    fn handle(
        &self,
        request: A::Request,
        context: NativeRequestContext<'_>,
    ) -> impl Future<Output = A::Completion> + Send;
}

/// Connection and request fields visible to a [`NativeHandler`].
///
/// The set is deliberately small and enumerated: the connection view (which
/// carries the connection identifier, peer address and lent setup value), the
/// request's local ticket, and whatever the adapter chose to put in the
/// request it dispatched. Native headers the adapter kept for its reply
/// context, such as the Modbus transaction identifier, are not visible here.
#[non_exhaustive]
pub struct NativeRequestContext<'a> {
    /// View of the connection serving this request.
    connection: ConnectionView<'a>,
    /// Local ticket issued for this dispatch.
    ticket: OperationTicket,
}

impl<'a> NativeRequestContext<'a> {
    /// Build the handler-visible context for one dispatch.
    pub(crate) const fn new(connection: ConnectionView<'a>, ticket: OperationTicket) -> Self {
        Self { connection, ticket }
    }

    /// Borrow the connection view of the connection serving this request.
    #[must_use]
    pub const fn connection(&self) -> &ConnectionView<'a> { &self.connection }

    /// Return the local ticket of this dispatch.
    #[must_use]
    pub const fn ticket(&self) -> OperationTicket { self.ticket }
}
