//! Unit tests for the private slow-I/O pacing helpers.
//!
//! The public drivers are covered by the integration tests in
//! `tests/slow_io_backpressure.rs`. These tests reach the private scheduling
//! primitives directly and run under paused Tokio time, so the number and
//! duration of the deliberate sleeps can be measured without real waiting.

use std::{
    io,
    num::NonZeroUsize,
    pin::Pin,
    task::{Context, Poll},
};

use proptest::{prelude::*, test_runner::TestCaseError};
use rstest::rstest;
use tokio::{
    io::AsyncWrite,
    runtime::{Builder, Runtime},
    time::{Duration, Instant},
};

use super::{SlowIoPacing, pause_between_chunks, write_with_optional_pacing};

/// Delay configured for every paced case in this module.
const CHUNK_DELAY: Duration = Duration::from_millis(10);

/// Chunk size used by the paced-write cases.
const CHUNK_SIZE: usize = 4;

/// Assert `elapsed` is at least `expected` but less than one extra `delay`.
///
/// Paused time auto-advances exactly to a pending timer, so the lower bound is
/// the schedule's true virtual duration. The upper bound stays open for one
/// scheduler tick: a regression that adds a trailing sleep lands at
/// `expected + delay` and fails, while ordinary scheduling slack does not.
fn assert_elapsed_window(elapsed: Duration, expected: Duration, delay: Duration) {
    assert!(
        elapsed >= expected,
        "expected at least {expected:?} of virtual delay, got {elapsed:?}"
    );
    let slack = delay.max(Duration::from_millis(1));
    assert!(
        elapsed < expected + slack,
        "expected less than one extra pause above {expected:?}, got {elapsed:?}"
    );
}

/// Writer that records every `poll_write` call and its virtual timestamp.
#[derive(Default)]
struct RecordingWriter {
    /// Each accepted write with the virtual time it was polled.
    writes: Vec<(Instant, Vec<u8>)>,
    /// Every byte accepted, concatenated in write order.
    received: Vec<u8>,
}

impl AsyncWrite for RecordingWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.as_mut().get_mut();
        this.writes.push((Instant::now(), buf.to_vec()));
        this.received.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[rstest]
#[case::pause_requested_with_delay(true, CHUNK_DELAY, CHUNK_DELAY)]
#[case::pause_not_requested_with_delay(false, CHUNK_DELAY, Duration::ZERO)]
#[case::pause_requested_with_zero_delay(true, Duration::ZERO, Duration::ZERO)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn pause_between_chunks_sleeps_only_when_requested(
    #[case] should_pause: bool,
    #[case] delay: Duration,
    #[case] expected_elapsed: Duration,
) {
    let started = Instant::now();
    pause_between_chunks(delay, should_pause).await;
    let elapsed = started.elapsed();

    assert_elapsed_window(elapsed, expected_elapsed, delay);
}

#[rstest]
#[case::exact_multiple_three_chunks(12, 2)]
#[case::partial_final_chunk(10, 2)]
#[case::single_short_chunk(3, 0)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn write_with_optional_pacing_pauses_between_chunks_only(
    #[case] input_len: usize,
    #[case] expected_pauses: u32,
) {
    let input: Vec<u8> = (0..input_len)
        .map(|byte| u8::try_from(byte).expect("input length fits in u8"))
        .collect();
    let pacing = SlowIoPacing::new(
        NonZeroUsize::new(CHUNK_SIZE).expect("chunk size is non-zero"),
        CHUNK_DELAY,
    );
    let mut writer = RecordingWriter::default();

    let started = Instant::now();
    write_with_optional_pacing(&mut writer, &input, Some(pacing))
        .await
        .expect("paced write should succeed");
    let elapsed = started.elapsed();

    assert_elapsed_window(elapsed, CHUNK_DELAY * expected_pauses, CHUNK_DELAY);
    assert_eq!(
        writer.received, input,
        "paced writes must preserve every input byte in order"
    );
    assert_eq!(
        writer.writes.len(),
        input.len().div_ceil(CHUNK_SIZE),
        "a paced write must issue one write per chunk"
    );

    let mut expected_at = started;
    for (expected_chunk, (at, actual_chunk)) in input.chunks(CHUNK_SIZE).zip(writer.writes.iter()) {
        assert_eq!(
            actual_chunk.as_slice(),
            expected_chunk,
            "each write must carry the matching input chunk"
        );
        assert_eq!(
            *at, expected_at,
            "each chunk must be written after its preceding pause"
        );
        expected_at += CHUNK_DELAY;
    }
}

/// Build a current-thread runtime whose clock only advances when nothing is
/// ready, so generated pacing delays are measured in virtual time.
fn paused_runtime() -> Result<Runtime, TestCaseError> {
    Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .map_err(|error| TestCaseError::fail(format!("a paused runtime must build: {error}")))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    #[test]
    fn paced_writes_preserve_bytes_and_sleep_once_per_chunk_boundary(
        input in prop::collection::vec(any::<u8>(), 0..=1024),
        chunk_size in 1usize..=64,
    ) {
        let runtime = paused_runtime()?;
        let chunk = NonZeroUsize::new(chunk_size)
            .ok_or_else(|| TestCaseError::fail("a generated chunk size is non-zero"))?;
        let pacing = SlowIoPacing::new(chunk, CHUNK_DELAY);
        let pause_count = if input.is_empty() {
            0
        } else {
            input.len().div_ceil(chunk_size) - 1
        };
        let expected_pauses = u32::try_from(pause_count)
            .map_err(|error| TestCaseError::fail(format!("pause count fits in u32: {error}")))?;

        let expected_writes = input.len().div_ceil(chunk_size);
        let (writer, started, elapsed) = runtime.block_on(async {
            let mut writer = RecordingWriter::default();
            let started = Instant::now();
            write_with_optional_pacing(&mut writer, &input, Some(pacing))
                .await
                .map_err(|error| TestCaseError::fail(format!("paced write failed: {error}")))?;
            let elapsed = started.elapsed();
            Ok::<_, TestCaseError>((writer, started, elapsed))
        })?;

        prop_assert_eq!(writer.received.as_slice(), input.as_slice());
        prop_assert_eq!(writer.writes.len(), expected_writes);
        let mut expected_at = started;
        for (expected_chunk, (at, actual_chunk)) in
            input.chunks(chunk_size).zip(writer.writes.iter())
        {
            prop_assert_eq!(actual_chunk.as_slice(), expected_chunk);
            prop_assert_eq!(*at, expected_at);
            expected_at += CHUNK_DELAY;
        }
        assert_elapsed_window(elapsed, CHUNK_DELAY * expected_pauses, CHUNK_DELAY);
    }
}
