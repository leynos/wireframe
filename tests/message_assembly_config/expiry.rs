//! Expiry coverage for independently configured message-assembly limits.
//!
//! A stalled partial message is evicted at the configured expiry and the
//! eviction is observable through the expiry counter.

use std::time::Instant;

use metrics::with_local_recorder;
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::runtime::Builder;
use wireframe::metrics::MESSAGE_ASSEMBLIES_EXPIRED;

use super::*;

/// Expiry under test: far from the thirty-second default.
const EXPIRY: Duration = Duration::from_millis(200);
/// Idle wake-up interval, deliberately far longer than the expiry.
///
/// A short interval would purge the partial on an idle wake-up, so the
/// test could not tell whether the configured expiry or the interval drove
/// the eviction. With a long interval, only a wait bounded by the assembly
/// deadline can observe the eviction inside the test's budget.
const READ_TIMEOUT_MS: u64 = 30_000;
/// Reading point that must still show no eviction.
const BEFORE_DEADLINE: Duration = Duration::from_millis(100);
/// How long to watch for an eviction before concluding none will come.
const EVICTION_WAIT: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Buffered expiries recorded since the previous reading.
///
/// A snapshot drains the recorder's counters, so callers add readings up.
fn drain_buffered_expiries(snapshotter: &Snapshotter) -> u64 {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(key, ..)| {
            key.key().name() == MESSAGE_ASSEMBLIES_EXPIRED
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "kind" && label.value() == "buffered")
        })
        .map(|(.., value)| match value {
            DebugValue::Counter(count) => count,
            _ => 0,
        })
        .sum()
}

/// Count buffered expiries until one is seen or `wait` elapses.
async fn await_expiry(snapshotter: &Snapshotter, wait: Duration) -> u64 {
    let deadline = Instant::now() + wait;
    let mut expired = 0;
    while expired == 0 && Instant::now() < deadline {
        tokio::time::sleep(POLL_INTERVAL).await;
        expired += drain_buffered_expiries(snapshotter);
    }
    expired
}

/// Run `scenario` on a current-thread runtime under a local recorder, so
/// the connection task's metrics land in this test's recorder only.
fn run_observed<Fut>(scenario: impl FnOnce(Snapshotter) -> Fut) -> TestResult
where
    Fut: Future<Output = TestResult>,
{
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let runtime = Builder::new_current_thread().enable_all().build()?;
    with_local_recorder(&recorder, || runtime.block_on(scenario(snapshotter)))
}

#[test]
fn configured_expiry_evicts_a_stalled_partial_message() -> TestResult {
    run_observed(|snapshotter| async move {
        let Started {
            server,
            mut connection,
        } = start(|app| {
            app.read_timeout_ms(READ_TIMEOUT_MS)
                .message_assembly(MessageAssemblyConfig::new().with_expiry(EXPIRY))
        })
        .await?;

        let ((), _server_result) = server
            .run_and_abort(async {
                assert_evicted_in_its_window(&mut connection, &snapshotter).await
            })
            .await?;
        Ok(())
    })
}

/// Check the stalled partial is evicted inside its configured window.
async fn assert_evicted_in_its_window(
    connection: &mut Connection,
    snapshotter: &Snapshotter,
) -> TestResult {
    let sent_at = Instant::now();
    send_first(connection, b"stalled").await?;
    // Nothing may be evicted before the configured deadline, even though
    // the idle interval is far longer than the expiry.
    tokio::time::sleep(BEFORE_DEADLINE).await;
    let early = drain_buffered_expiries(snapshotter);
    if early != 0 {
        return Err(format!(
            "the partial was evicted {early} time(s) before its {EXPIRY:?} expiry"
        )
        .into());
    }
    let expired = await_expiry(snapshotter, EVICTION_WAIT).await;
    let observed_after = sent_at.elapsed();

    if expired != 1 {
        return Err(format!(
            "expected one buffered expiry within {EVICTION_WAIT:?}, saw {expired}"
        )
        .into());
    }
    if observed_after < EXPIRY {
        return Err(format!(
            "the partial was evicted after {observed_after:?}, before its {EXPIRY:?} expiry"
        )
        .into());
    }
    if observed_after >= Duration::from_millis(READ_TIMEOUT_MS) {
        return Err(format!(
            "the idle read timeout, not the {EXPIRY:?} assembly expiry, ended the wait after \
             {observed_after:?}"
        )
        .into());
    }

    // The evicted assembly is gone, so its final frame completes nothing.
    send_continuation(connection, 1, b"late", true).await?;
    if receive_within(connection, QUIET_TIMEOUT).await.is_some() {
        return Err("a frame for an expired assembly was dispatched".into());
    }
    Ok(())
}

/// Control: with the thirty-second default, the same stall outlives the
/// configured expiry above and the message still completes.
#[test]
fn default_expiry_keeps_the_same_stalled_partial_message() -> TestResult {
    run_observed(|snapshotter| async move {
        let Started {
            server,
            mut connection,
        } = start(|app| app.read_timeout_ms(READ_TIMEOUT_MS)).await?;

        let ((), _server_result) = server
            .run_and_abort(async {
                assert_survives_the_default(&mut connection, &snapshotter).await
            })
            .await?;
        Ok(())
    })
}

/// Check the default expiry leaves the stalled partial intact.
async fn assert_survives_the_default(
    connection: &mut Connection,
    snapshotter: &Snapshotter,
) -> TestResult {
    send_first(connection, b"stalled").await?;
    let expired = await_expiry(snapshotter, EXPIRY * 3).await;
    if expired != 0 {
        return Err(format!("the default expiry evicted {expired} assemblies").into());
    }

    send_continuation(connection, 1, b"late", true).await?;
    let dispatched = receive_within(connection, RECEIVE_TIMEOUT)
        .await
        .ok_or("the surviving assembly never completed")?;
    if dispatched != b"stalledlate" {
        return Err(format!("unexpected assembled body {dispatched:?}").into());
    }
    Ok(())
}
