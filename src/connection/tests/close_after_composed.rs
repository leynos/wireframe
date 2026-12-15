//! Close ordering for a composed reply delivered on the production path.
//!
//! A reply that composes follow-ups with a close must write every frame it owes
//! before the close applies. These helpers and the case live here so
//! `close_after` stays within the module size limit.

use std::{
    future::Future,
    io,
    sync::{Arc, Mutex, PoisonError},
};

use rstest::rstest;
use tokio::sync::Notify;

use super::{ServedResult, served};
use crate::{
    app::{Envelope, Packet},
    close::CloseMode,
    connection::{FrameSink, PushSink, ResponseOutcome},
    correlation::CorrelatableFrame,
    response::Response,
};

/// Sink that accepts the reply and first follow-up, then gates the next frame.
///
/// The composed-close test needs the last follow-up's write to be pending while
/// the earlier frames are already accepted, so it can prove no close is
/// requested until that final frame is written.
struct GateLastFollowUp {
    /// Released by the test to let the final follow-up write finish.
    gate: Arc<Notify>,
    /// Records each frame when its write completes, not when it is attempted.
    frames: RecordingSink,
    /// How many follow-up writes have started so far.
    follow_ups_started: usize,
    /// How many follow-ups the composition owes, so the gate targets the last.
    follow_up_total: usize,
}

impl GateLastFollowUp {
    /// Accept one frame, gating the final follow-up until the test releases it.
    ///
    /// `is_follow_up` distinguishes the reply from the frames after it; the
    /// reply is the only frame that carries the request correlation here. The
    /// frame is recorded only once its send future resolves, so `frames()`
    /// holds completed writes; the gate parks the last follow-up before it
    /// records, leaving the earlier frames complete while that write pends.
    fn accept(
        &mut self,
        frame: &Envelope,
        is_follow_up: bool,
    ) -> impl Future<Output = io::Result<()>> + Send + use<> {
        if is_follow_up {
            self.follow_ups_started += 1;
        }
        let gate = Arc::clone(&self.gate);
        let should_wait = is_follow_up && self.follow_ups_started == self.follow_up_total;
        let frames = self.frames.clone();
        let recorded = frame.clone();
        async move {
            if should_wait {
                gate.notified().await;
            }
            frames.record(&recorded);
            Ok(())
        }
    }
}

impl FrameSink<Envelope> for GateLastFollowUp {
    fn send_frame(&mut self, frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        // The reply is the only frame stamped with the request correlation.
        let is_follow_up = frame.correlation_id() != Some(7);
        self.accept(&frame, is_follow_up)
    }
}

impl PushSink<Envelope> for GateLastFollowUp {
    fn send_push(&mut self, frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.accept(&frame, true)
    }
}

/// Sink that records each frame it was given, in order.
#[derive(Clone, Default)]
struct RecordingSink {
    /// Frame identifiers written, in order.
    frames: Arc<Mutex<Vec<u32>>>,
}

impl RecordingSink {
    /// The identifiers written so far.
    fn frames(&self) -> Vec<u32> {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Record one frame identifier.
    fn record(&self, frame: &Envelope) {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(frame.id());
    }
}

impl FrameSink<Envelope> for RecordingSink {
    fn send_frame(&mut self, frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.record(&frame);
        std::future::ready(Ok(()))
    }
}

impl PushSink<Envelope> for RecordingSink {
    fn send_push(&mut self, frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.record(&frame);
        std::future::ready(Ok(()))
    }
}

/// A composed reply writes the reply and its follow-ups before the close.
///
/// The production path must deliver every frame the composition owes before an
/// immediate close ends the connection. The final follow-up write is gated, so
/// the test can show the close is still unrequested while that frame is
/// pending, then released: an immediate close applies only after the last owed
/// frame reaches the sink.
#[rstest]
#[tokio::test]
async fn a_composed_reply_writes_follow_ups_before_an_immediate_close(
    #[from(served)] built: ServedResult,
) {
    let mut served = built.expect("actor should build");
    let gate = Arc::new(Notify::new());
    // Gate only the last follow-up write, so the reply and first follow-up are
    // already accepted when the close decision could otherwise be taken.
    let frames = RecordingSink::default();
    let observed = frames.clone();
    let mut sink = GateLastFollowUp {
        gate: Arc::clone(&gate),
        frames,
        follow_ups_started: 0,
        follow_up_total: 2,
    };
    let response = Response::Single(Envelope::new(1, None, vec![1]))
        .with_follow_ups([
            Envelope::new(2, Some(9), vec![2]),
            Envelope::new(3, None, vec![3]),
        ])
        .close_after(CloseMode::Immediate);

    {
        let mut delivering =
            std::pin::pin!(served.actor.install_response(response, Some(7), &mut sink));
        assert!(
            futures::poll!(delivering.as_mut()).is_pending(),
            "the final follow-up write should be waiting on the gate"
        );
        assert_eq!(
            observed.frames(),
            vec![1, 2],
            "the reply and first follow-up are written before the gate opens"
        );
        assert!(
            !served.control.is_closing(),
            "the immediate close must not be requested while the last follow-up is pending"
        );

        gate.notify_one();
        let outcome = delivering
            .await
            .expect("the composed reply should be delivered once the write is released");
        assert_eq!(outcome, ResponseOutcome::Completed);
    }

    assert_eq!(
        observed.frames(),
        vec![1, 2, 3],
        "every owed frame reaches the sink"
    );
    assert!(
        served.control.is_closing(),
        "the immediate close is requested only after the last follow-up is written"
    );
    assert!(
        served.control.drain_deadline().is_none(),
        "an immediate close records no deadline"
    );
}
