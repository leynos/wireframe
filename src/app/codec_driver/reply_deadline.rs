//! The marker a reply's send reports when its graceful deadline passed.
//!
//! The protocol `before_send` hook is synchronous, so it can run past a
//! graceful close's deadline while the frame is still in memory. The reply
//! path reports that as its own error, distinct from a transport failure, so
//! the close takes its expiry path instead of failing the connection. The
//! marker lives apart from the send helpers so those stay inside the
//! repository's module size limit.

use tokio::io;

/// Marker carried by the error a reply's send reports when its graceful
/// deadline passed while the `before_send` hook ran.
#[derive(Debug)]
pub(crate) struct ReplyDeadlinePassed;

impl std::fmt::Display for ReplyDeadlinePassed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the reply's graceful deadline passed before the frame was sent")
    }
}

impl std::error::Error for ReplyDeadlinePassed {}

/// Whether `error` is the marker a reply's send reports for a passed deadline.
pub(crate) fn is_reply_deadline_passed(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync + 'static>::is::<ReplyDeadlinePassed>)
}
