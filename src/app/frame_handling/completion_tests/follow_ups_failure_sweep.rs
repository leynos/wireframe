//! Property coverage for a refused follow-up write.
//!
//! Whatever the follow-up count and wherever the sink starts refusing, only
//! the writes before the refused one reach the sink, and a refused write
//! suppresses the completion hook.

use futures::StreamExt;
use proptest::prelude::*;

use super::{EventLog, FrameRecordingSink, build_actor, events, run_forward};
use crate::{
    app::Envelope,
    hooks::ErasedProtocolError,
    response::{FrameStream, Response},
};

proptest! {
    /// A refused write at any follow-up index writes only the frames before
    /// it and never runs the completion hook.
    ///
    /// The terminator is write one, so a sink that refuses from write `k`
    /// accepts exactly `k - 1` writes. Sweeping `k` across the terminator and
    /// every follow-up proves that nothing after the failure is written and
    /// that completion depends on all of them succeeding.
    #[test]
    fn a_refused_follow_up_write_stops_every_later_write(
        count in 0usize..=6,
        fail_from in 1usize..=8,
    ) {
        let writes_attempted = count.saturating_add(1);
        let log = EventLog::default();
        let (mut actor, _handle) = build_actor().expect("the actor should build");
        let mut sink = FrameRecordingSink::new(&log, Some(fail_from));
        let follow_ups: Vec<Envelope> = (0..count)
            .map(|index| Envelope::new(2, Some(99), vec![u8::try_from(index).unwrap_or_default()]))
            .collect();
        let stream: FrameStream<Envelope, ErasedProtocolError> = futures::stream::empty().boxed();
        let response = Response::Stream(stream).with_follow_ups(follow_ups);

        let outcome = futures::executor::block_on(run_forward(&mut sink, &mut actor, response, &log));

        let accepted = fail_from.saturating_sub(1).min(writes_attempted);
        let refused = fail_from <= writes_attempted;
        prop_assert_eq!(
            sink.frames().len(),
            accepted,
            "only writes before the refused one may reach the sink"
        );
        let observed = events(&log);
        if refused {
            prop_assert!(outcome.is_err(), "a refused write must fail the response");
            prop_assert_eq!(
                observed.iter().filter(|event| **event == "command_end").count(),
                0,
                "a refused write must suppress the completion hook"
            );
        } else {
            prop_assert!(outcome.is_ok(), "every write was accepted");
            prop_assert_eq!(
                observed.last().copied(),
                Some("command_end"),
                "the hook runs after the last accepted write"
            );
        }
    }
}
