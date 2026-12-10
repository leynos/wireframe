//! Reporting the frames a close drain discarded.
//!
//! A close that runs out of time, is escalated to an immediate close, or is
//! overtaken by the server stop reports the frames it never wrote under that
//! cause. The count is taken once, so the preemption snapshot and the writer
//! cannot both report the same frame.

use tokio::time::Instant;

use crate::{
    app::{Envelope, PushWriteDiagnostics},
    codec::FrameCodec,
    connection::ConnectionActor,
    hooks::ErasedProtocolError,
};

/// Why the close drain discarded the remaining frames.
#[derive(Clone, Copy, Debug)]
pub(super) enum CloseDiscard {
    /// The close deadline or its timer expired.
    Deadline,
    /// An immediate close was requested.
    Immediate,
}

/// One set of frames a close discarded.
pub(super) struct DiscardReport<'a, F: FrameCodec> {
    /// Identity attached to the report.
    pub(super) diagnostics: PushWriteDiagnostics,
    /// Actor whose accepted frames are counted.
    pub(super) actor: &'a ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    /// When the frame's write began.
    pub(super) started: Instant,
    /// Frames the batch still owed, including this one.
    pub(super) remaining: usize,
    /// Why the frames were discarded.
    pub(super) cause: CloseDiscard,
}

/// Report the frames a close discarded and count them once.
pub(super) fn record_close_discards<F>(report: &DiscardReport<'_, F>)
where
    F: FrameCodec,
{
    let discarded = report.actor.take_undelivered_count().max(report.remaining);
    if discarded == 0 {
        return;
    }
    match report.cause {
        CloseDiscard::Deadline => report
            .diagnostics
            .record_close_deadline(report.started.elapsed(), discarded),
        CloseDiscard::Immediate => report
            .diagnostics
            .record_close_immediate(report.started.elapsed(), discarded),
    }
}
