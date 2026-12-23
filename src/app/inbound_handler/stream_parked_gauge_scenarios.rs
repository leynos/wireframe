//! Child-process scenarios for the parked-body gauge.
//!
//! Each test here is ignored in the ordinary run: the scheduler in
//! [`super`] spawns this test binary once per scenario so the process-wide
//! gauge is measured without a sibling test moving it, and so a handler that
//! panics on purpose keeps its output out of the gate log.

use std::time::Duration;

use super::{support::*, *};
use crate::{
    close::{CloseMode, CloseRequest},
    push::PushHandle,
};

/// Full module path of these scenarios, as libtest names them.
pub(super) const MODULE: &str = module_path!();

/// Return the single handle the scenario's connection registered.
fn only_active_handle(paired: &Paired) -> TestResult<PushHandle<Bytes>> {
    paired
        .registry
        .active_handles()
        .into_iter()
        .next()
        .map(|(_, handle)| handle)
        .ok_or_else(|| TestError::Msg("the connection should be registered".into()))
}

/// Drive the normal ending: two parked messages drain before the loop returns.
///
/// A sentinel connection keeps one message parked throughout, so the totals are
/// three while both test messages wait, two while the drain's first reply is
/// held back, and one once both are answered and the connection ends. Reading
/// one rather than zero is what proves the release happened exactly once: an
/// extra release would take the gauge below the sentinel.
#[tokio::test]
#[ignore = "driven in a child process by the_parked_gauge_returns_to_baseline_for_every_ending"]
#[expect(
    clippy::print_stdout,
    reason = "the parent reads the child's stdout as the proof that it ran"
)]
async fn child_normal_exit() -> TestResult {
    let snapshotter = install_recorder()?;
    let sentinel = parked_sentinel().await?;
    sentinel
        .run(|| async {
            await_gauge(&snapshotter, 1.0).await?;
            let parked = parked_pair(AfterRelease::Reply).await?;

            parked
                .run(PairedEnding::Join, async |paired| {
                    await_gauge(&snapshotter, 3.0).await?;
                    println!("scenario={} parked=3", Ending::NormalExit.label());
                    answer_live_body(paired).await?;
                    ensure(
                        gauge_reads(&snapshotter, 2.0),
                        format!(
                            "two messages are still parked while a reply is pending, gauge reads \
                             {}",
                            parked_gauge(&snapshotter)
                        ),
                    )?;
                    println!("scenario={} drained_one=2", Ending::NormalExit.label());

                    answer_parked_pair(paired).await?;
                    await_gauge(&snapshotter, 1.0).await?;
                    println!("scenario={} drained_both=1", Ending::NormalExit.label());

                    SinkExt::<Bytes>::close(&mut paired.client).await?;
                    Ok(())
                })
                .await?;
            ensure(
                gauge_reads(&snapshotter, 1.0),
                format!(
                    "a returned connection must leave only the sentinel parked, gauge reads {}",
                    parked_gauge(&snapshotter)
                ),
            )
        })
        .await
}

/// Drive the cancelled ending: the task is aborted while two messages are
/// parked, and the sentinel keeps the total visible.
#[tokio::test]
#[ignore = "driven in a child process by the_parked_gauge_returns_to_baseline_for_every_ending"]
#[expect(
    clippy::print_stdout,
    reason = "the parent reads the child's stdout as the proof that it ran"
)]
async fn child_task_abort() -> TestResult {
    let snapshotter = install_recorder()?;
    let sentinel = parked_sentinel().await?;
    sentinel
        .run(|| async {
            await_gauge(&snapshotter, 1.0).await?;
            let paired = parked_pair(AfterRelease::Reply).await?;

            paired
                .run(PairedEnding::Abort, async |_paired| {
                    await_gauge(&snapshotter, 3.0).await?;
                    println!("scenario={} parked=3", Ending::TaskAbort.label());
                    Ok(())
                })
                .await?;
            ensure(
                gauge_reads(&snapshotter, 1.0),
                format!(
                    "a cancelled connection must release what it parked, gauge reads {}",
                    parked_gauge(&snapshotter)
                ),
            )?;
            println!("scenario={} aborted=1", Ending::TaskAbort.label());
            Ok(())
        })
        .await
}

/// Drive the unwinding ending: a streaming handler panics while two messages
/// are parked, and the sentinel keeps the total visible.
#[tokio::test]
#[ignore = "driven in a child process by the_parked_gauge_returns_to_baseline_for_every_ending"]
#[expect(
    clippy::print_stdout,
    reason = "the parent reads the child's stdout as the proof that it ran"
)]
async fn child_handler_panic() -> TestResult {
    let snapshotter = install_recorder()?;
    let sentinel = parked_sentinel().await?;
    sentinel
        .run(|| async {
            await_gauge(&snapshotter, 1.0).await?;
            let parked = parked_pair(AfterRelease::Panic).await?;

            // Free the live handler, whose configured ending is to panic.
            parked
                .run(PairedEnding::HandlerPanic, async |paired| {
                    await_gauge(&snapshotter, 3.0).await?;
                    println!("scenario={} parked=3", Ending::HandlerPanic.label());
                    paired.release.notify_one();
                    Ok(())
                })
                .await?;
            ensure(
                gauge_reads(&snapshotter, 1.0),
                format!(
                    "an unwinding connection must release what it parked, gauge reads {}",
                    parked_gauge(&snapshotter)
                ),
            )?;
            println!("scenario={} panicked=1", Ending::HandlerPanic.label());
            Ok(())
        })
        .await
}

/// Drive the closing ending: a graceful close lands while two messages are
/// parked, so the drain stops before serving the second.
#[tokio::test]
#[ignore = "driven in a child process by the_parked_gauge_returns_to_baseline_for_every_ending"]
#[expect(
    clippy::print_stdout,
    reason = "the parent reads the child's stdout as the proof that it ran"
)]
async fn child_close_during_drain() -> TestResult {
    let snapshotter = install_recorder()?;
    let sentinel = parked_sentinel().await?;
    sentinel
        .run(|| async {
            await_gauge(&snapshotter, 1.0).await?;
            let parked = parked_pair(AfterRelease::Reply).await?;

            parked
                .run(PairedEnding::Join, async |paired| {
                    await_gauge(&snapshotter, 3.0).await?;
                    println!("scenario={} parked=3", Ending::CloseDuringDrain.label());
                    // The drain starts with the gated message and holds there,
                    // so the second message is still parked when the close is
                    // recorded.
                    answer_live_body(paired).await?;
                    let handle = only_active_handle(paired)?;
                    let request =
                        handle.request_close(CloseMode::graceful(Duration::from_secs(60)));
                    ensure(
                        request == Ok(CloseRequest::Accepted),
                        format!("the close request should be recorded: {request:?}"),
                    )?;
                    paired.gate_release.notify_one();
                    ensure(
                        read_reply(&mut paired.client, "the first parked reply").await?
                            == b"done".to_vec(),
                        "the reply already dispatched before the close must be written",
                    )?;
                    let end = bounded_for(STEP_WAIT, "the end of the stream", paired.client.next())
                        .await?;
                    ensure(
                        end.is_none(),
                        "the second parked message must not be dispatched after the close",
                    )
                })
                .await?;
            ensure(
                gauge_reads(&snapshotter, 1.0),
                format!(
                    "a closed connection must release what it parked, gauge reads {}",
                    parked_gauge(&snapshotter)
                ),
            )?;
            println!("scenario={} closed=1", Ending::CloseDuringDrain.label());
            Ok(())
        })
        .await
}
