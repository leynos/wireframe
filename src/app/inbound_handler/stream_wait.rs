//! The wait bound shared by terminal handler waits and body admission.
//!
//! A wait made during a close starts under the ordinary read timeout, but a
//! graceful close's deadline takes over once one is requested: the work was
//! admitted before the close, so it may use what remains of the close window.
//! Grouping the bound here lets the terminal helper and the pre-filled
//! delivery share one definition without either owning the other.

use tokio::time::{Instant, sleep_until};

use crate::close::CloseControl;

/// One terminal wait's bound: the ordinary deadline and the close that may
/// replace it.
///
/// Grouped because the two are only meaningful together, and because the
/// delivery race then takes one bound rather than two positional arguments.
#[derive(Clone, Copy)]
pub(super) struct WaitWindow<'a> {
    /// Deadline used while no graceful close is requested.
    pub(super) deadline: Instant,
    /// Close control whose graceful deadline takes over once recorded.
    pub(super) close: &'a CloseControl,
}

/// Complete when a teardown wait ends.
///
/// The ordinary read timeout applies until a graceful close is requested. From
/// then on the close's deadline bounds the exchange: the handler was admitted
/// before the close, so it may use what remains of the close window, which can
/// be longer than the timeout the wait started with. A close recorded before
/// the wait begins governs it from the first poll.
pub(super) async fn wait_until(window: WaitWindow<'_>) {
    let WaitWindow {
        deadline: read_deadline,
        close,
    } = window;
    if close.drain_deadline().is_none() {
        tokio::select! {
            biased;
            // The deadline is stored before the token is cancelled, so the
            // re-read below always sees the close that woke this wait.
            () = close.drain_requested() => {}
            () = sleep_until(read_deadline) => return,
        }
    }
    // A draining request stores its deadline before it cancels the token, so
    // a close observed above always has one.
    sleep_until(close.drain_deadline().unwrap_or(read_deadline)).await;
}
