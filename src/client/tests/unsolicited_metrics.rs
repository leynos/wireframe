//! Product-path coverage for the routed unsolicited metrics.
//!
//! These tests drive the real routed client operations under a debugging
//! recorder, so removing an emission or mislabelling a counter fails the
//! suite. The label-vocabulary check lives beside the metric definitions.

#![cfg(feature = "metrics")]

use std::{
    future::Future,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use futures::StreamExt;
use tokio::sync::mpsc;
use tracing_test::traced_test;
use wireframe_testing::ObservabilityHandle;

use super::{
    helpers::record_count,
    streaming_infra::{TestStreamEnvelope, run_scripted_stream, spawn_test_server},
    unsolicited_support::{PUSH_ID, REPLY_ID, frame, push, reply, request, router, terminator},
};
use crate::{
    client::{
        ClientError,
        CorrelationClassifier,
        InboundClass,
        UnsolicitedRouter,
        UnsolicitedSinkError,
        WireframeClient,
    },
    correlation::CorrelatableFrame,
    serializer::{BincodeSerializer, Serializer},
};

/// Run `scenario` to completion on a current-thread runtime under a fresh
/// recorder, returning the captured metrics and the scenario's value.
fn with_recorder<T>(scenario: impl Future<Output = T>) -> (ObservabilityHandle, T) {
    let mut observability = ObservabilityHandle::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a current-thread runtime");
    let result =
        metrics::with_local_recorder(observability.recorder(), || runtime.block_on(scenario));
    observability.snapshot();
    (observability, result)
}

/// Classify the test protocol's three frame roles for outcome coverage.
///
/// A push carrying the in-flight identifier is protocol control traffic to
/// ignore; other pushes are unsolicited; a frame carrying the in-flight
/// identifier is a reply.
fn outcome_classifier(packet: &TestStreamEnvelope, expected: u64) -> InboundClass {
    if packet.id == PUSH_ID {
        if packet.correlation_id() == Some(expected) {
            InboundClass::Ignore
        } else {
            InboundClass::Unsolicited
        }
    } else if packet.correlation_id() == Some(expected) {
        InboundClass::Reply
    } else {
        InboundClass::Unsolicited
    }
}

/// Assert one routed outcome counter value.
fn assert_outcome(observability: &ObservabilityHandle, outcome: &str, expected: u64) {
    observability
        .assert_counter(
            "wireframe_client_unsolicited_outcomes_total",
            [("outcome", outcome)],
            expected,
        )
        .expect("the routed path must record the expected outcome");
}

/// Assert one sink-failure counter value.
fn assert_sink_failure(observability: &ObservabilityHandle, reason: &str, expected: u64) {
    observability
        .assert_counter(
            "wireframe_client_unsolicited_sink_failures_total",
            [("reason", reason)],
            expected,
        )
        .expect("the routed path must record the expected sink failure");
}

#[test]
fn routed_call_records_each_outcome_class() {
    let (observability, result) = with_recorder(async {
        let frames = vec![push(None, &[1]), push(Some(1), &[2]), reply(1, &[9])];
        run_scripted_stream(frames, |mut client| async move {
            let (mut router, _sink) =
                UnsolicitedRouter::with_classifier(outcome_classifier, NonZeroUsize::MIN);

            let outcome = client
                .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
                .await;
            Ok(outcome)
        })
        .await
        .expect("scripted server joins")
    });

    result.expect("routed call");
    assert_outcome(&observability, "reply", 1);
    assert_outcome(&observability, "unsolicited", 1);
    assert_outcome(&observability, "ignore", 1);
}

#[test]
fn routed_stream_records_each_outcome_class() {
    let (observability, result) = with_recorder(async {
        let frames = vec![
            reply(1, &[9]),
            push(None, &[1]),
            push(Some(1), &[2]),
            terminator(Some(1)),
        ];
        run_scripted_stream(frames, |mut client| async move {
            let (mut router, mut sink) =
                UnsolicitedRouter::with_classifier(outcome_classifier, NonZeroUsize::MIN);

            let mut stream = client
                .call_streaming_routed::<TestStreamEnvelope, _>(request(1), &mut router)
                .await
                .expect("routed stream");
            while let Some(frame) = stream.next().await {
                frame.expect("stream frame");
            }
            let delivered = sink.try_recv().expect("the unsolicited frame is delivered");
            drop(stream);
            Ok(delivered)
        })
        .await
        .expect("scripted server joins")
    });

    assert_eq!(
        result.payload,
        vec![1],
        "the unsolicited frame is delivered to the sink"
    );
    // The reply terminator also classifies as a reply before it ends the
    // stream, so the reply outcome counts the data frame and the terminator.
    assert_outcome(&observability, "reply", 2);
    assert_outcome(&observability, "unsolicited", 1);
    assert_outcome(&observability, "ignore", 1);
}

/// Drive one routed call against a scripted server and return its error.
///
/// The sink-failure cases differ only in their frames and router, so the call,
/// the client drop and the server join are shared here.
async fn routed_call_error(frames: Vec<TestStreamEnvelope>, capacity: usize) -> ClientError {
    run_scripted_stream(frames, |mut client| async move {
        let (mut router, _sink) = router(capacity);

        let outcome = client
            .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
            .await;
        Ok(outcome)
    })
    .await
    .expect("scripted server joins")
    .expect_err("the scripted sink must fail the routed call")
}

#[test]
fn routed_call_records_a_full_sink_failure() {
    let (observability, error) = with_recorder(routed_call_error(
        vec![push(None, &[1]), push(None, &[2]), reply(1, &[9])],
        1,
    ));

    assert!(
        matches!(
            error,
            ClientError::UnsolicitedSink(UnsolicitedSinkError::Full)
        ),
        "unexpected error: {error:?}"
    );
    assert_outcome(&observability, "unsolicited", 2);
    assert_sink_failure(&observability, "full", 1);
}

#[test]
fn routed_call_records_a_closed_sink_failure() {
    let (observability, result) = with_recorder(async {
        let frames = vec![push(None, &[1]), reply(1, &[9])];
        run_scripted_stream(frames, |mut client| async move {
            let (sender, receiver) = mpsc::channel(2);
            drop(receiver);
            let mut router = UnsolicitedRouter::new(CorrelationClassifier, sender);

            let outcome = client
                .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
                .await;
            Ok(outcome)
        })
        .await
        .expect("scripted server joins")
    });

    let error = result.expect_err("a dropped receiver closes the sink");
    assert!(
        matches!(
            error,
            ClientError::UnsolicitedSink(UnsolicitedSinkError::Closed)
        ),
        "unexpected error: {error:?}"
    );
    assert_sink_failure(&observability, "closed", 1);
}

#[test]
#[traced_test]
fn closed_sink_warning_records_the_frame_size() {
    let expected_bytes = BincodeSerializer
        .serialize(&push(None, &[1]))
        .expect("serialize the refused frame")
        .len();
    let (_, result) = with_recorder(async {
        let frames = vec![push(None, &[1]), reply(1, &[9])];
        run_scripted_stream(frames, |mut client| async move {
            let (sender, receiver) = mpsc::channel(2);
            drop(receiver);
            let mut router = UnsolicitedRouter::new(CorrelationClassifier, sender);

            let outcome = client
                .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
                .await;
            Ok(outcome)
        })
        .await
        .expect("scripted server joins")
    });

    result.expect_err("a dropped receiver closes the sink");
    assert!(
        logs_contain("outcome=\"closed\""),
        "the refusal warning must name its outcome"
    );
    assert!(
        logs_contain(&format!("frame.bytes={expected_bytes}")),
        "the refusal warning must include the encoded frame size"
    );
    assert!(
        logs_contain("correlation_id=1"),
        "the refusal warning must include the in-flight identifier"
    );
}

#[test]
fn routed_call_records_a_rejected_pending_refusal() {
    let (observability, result) = with_recorder(async {
        let frames = vec![push(None, &[1]), push(None, &[2]), reply(1, &[9])];
        run_scripted_stream(frames, |mut client| async move {
            let (mut router, _sink) = router(1);

            client
                .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
                .await
                .expect_err("the first call overflows");
            let outcome = client
                .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
                .await;
            Ok(outcome)
        })
        .await
        .expect("scripted server joins")
    });

    let error = result.expect_err("the retained packet blocks the next routed call");
    assert!(
        matches!(
            error,
            ClientError::UnsolicitedSink(UnsolicitedSinkError::RejectedPending)
        ),
        "unexpected error: {error:?}"
    );
    assert_sink_failure(&observability, "full", 1);
    assert_sink_failure(&observability, "rejected_pending", 1);
}

#[test]
fn routed_call_notifies_the_error_hook_once_on_a_sink_failure() {
    let count = Arc::new(AtomicUsize::new(0));
    let handler_count = Arc::clone(&count);
    let (_, (sink_error, handler_runs)) = with_recorder(async move {
        let frames = vec![push(None, &[1]), push(None, &[2]), reply(1, &[9])];
        let server = spawn_test_server(frames, false)
            .await
            .expect("scripted server");
        server
            .run(|addr| async move {
                let mut client = WireframeClient::builder()
                    .on_error(move |_err| record_count(Arc::clone(&handler_count)))
                    .connect(addr)
                    .await
                    .expect("connected client");
                let (mut router, _sink) = router(1);

                let error = client
                    .call_correlated_routed(frame(REPLY_ID, None, &[]), &mut router)
                    .await;
                let runs = count.load(Ordering::SeqCst);
                Ok((error, runs))
            })
            .await
            .expect("scripted server joins")
    });

    let error = sink_error.expect_err("the second push overflows a capacity-one sink");
    assert!(
        matches!(
            error,
            ClientError::UnsolicitedSink(UnsolicitedSinkError::Full)
        ),
        "unexpected error: {error:?}"
    );
    assert_eq!(
        handler_runs, 1,
        "the error hook must run once before the error is returned"
    );
}
