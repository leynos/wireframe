//! Hotline adapter turning inbound transactions into requests and replies.
//!
//! The adapter keeps the per-connection notification counter and the reply
//! context. A client reply frame that matches no request yields zero actions,
//! and the handler never sees the transaction identifier.

use wireframe::{
    adapter::{AbandonCause, ActionSink, Disposition, NativeAdapter, Operation, OutboundSink},
    app::ConnectionView,
};

use super::{
    frame::{
        HotlineFrameError,
        HotlinePayload,
        HotlineRequestFrame,
        HotlineResponseFrame,
        TRANSACTION_NOTIFICATION,
        TransactionId,
        encode_parameters,
    },
    handler::{HotlineCompletion, HotlineRequest},
};

/// Reply context holding the transaction identifier copied into the reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HotlineReplyContext {
    /// Identifier the direct reply must copy.
    transaction_id: TransactionId,
}

impl HotlineReplyContext {
    /// Build a reply context.
    #[must_use]
    pub const fn new(transaction_id: TransactionId) -> Self { Self { transaction_id } }

    /// Return the transaction identifier.
    #[must_use]
    pub const fn transaction_id(self) -> TransactionId { self.transaction_id }
}

/// Per-connection adapter state holding the notification counter.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HotlineState {
    /// Last identifier handed to a server notification.
    notifications: u32,
}

impl HotlineState {
    /// Increment the notification counter, skipping a wrapped zero.
    const fn next_notification_id(&mut self) -> TransactionId {
        let next = self.notifications.wrapping_add(1);
        let value = if next == 0 { 1 } else { next };
        self.notifications = value;
        TransactionId::new(value)
    }

    /// Return the last notification identifier handed out.
    #[must_use]
    pub const fn notifications_issued(self) -> u32 { self.notifications }
}

/// Hotline protocol adapter implementing the native adapter contract.
#[derive(Clone, Copy, Debug, Default)]
pub struct HotlineAdapter;

impl HotlineAdapter {
    /// Build a new adapter.
    #[must_use]
    pub const fn new() -> Self { Self }
}

impl NativeAdapter for HotlineAdapter {
    type Inbound = HotlineRequestFrame;
    type Outbound = HotlineResponseFrame;
    type Request = HotlineRequest;
    type Completion = HotlineCompletion;
    type ReplyContext = HotlineReplyContext;
    type State = HotlineState;
    type Error = HotlineFrameError;

    fn open(&self, _connection: &ConnectionView<'_>) -> HotlineState { HotlineState::default() }

    fn classify(
        &self,
        state: &mut HotlineState,
        frame: HotlineRequestFrame,
        actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), HotlineFrameError> {
        if frame.header().is_reply() {
            return Ok(());
        }
        let (header, payload) = frame.into_parts();
        actions.dispatch(
            HotlineRequest::new(header.transaction_type(), payload),
            HotlineReplyContext::new(header.transaction_id()),
        );
        let notification_id = state.next_notification_id();
        let notification = HotlineResponseFrame::notification(
            TRANSACTION_NOTIFICATION,
            notification_id,
            HotlinePayload::empty(),
        )?;
        actions.send_control(notification);
        Ok(())
    }

    // @codescene(disable:"Excess Number of Function Arguments") `NativeAdapter::complete` takes
    // the four contract inputs plus `&self`; the signature is prescribed by the approved
    // native adapter contract. (2026-12-24)
    fn complete(
        &self,
        _state: &mut HotlineState,
        operation: Operation<HotlineReplyContext>,
        completion: HotlineCompletion,
        out: &mut OutboundSink<'_, HotlineResponseFrame>,
    ) -> Result<Disposition, HotlineFrameError> {
        let (_, context) = operation.into_parts();
        let payload = encode_parameters(completion.fields())?;
        let reply = HotlineResponseFrame::direct_reply(
            context.transaction_id(),
            completion.status(),
            payload,
        )?;
        out.send(reply);
        Ok(Disposition::Continue)
    }

    fn abandon(
        &self,
        _state: &mut HotlineState,
        _operation: Operation<HotlineReplyContext>,
        _cause: AbandonCause,
    ) {
    }
}

#[cfg(test)]
mod tests {
    //! Notification identifiers skip zero when the counter wraps.

    use super::HotlineState;

    #[test]
    fn notification_wrap_preserves_the_last_id_and_skips_zero() {
        let mut state = HotlineState {
            notifications: u32::MAX - 1,
        };
        assert_eq!(state.next_notification_id().value(), u32::MAX);
        assert_eq!(state.next_notification_id().value(), 1);
        assert_eq!(state.notifications_issued(), 1);
    }
}
