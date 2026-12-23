//! Idle-producer disconnects, deterministic back-pressure, and post-buffer
//! observation.
//!
//! These scenarios complement `server_streaming_backpressure.rs`. A streamed
//! response whose producer never yields again must not pin the connection open
//! after the peer disappears, a producer must remain blocked while the
//! transport is applying back-pressure, and a buffered request must not stop a
//! later response from being observed.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/server_streaming_io.rs"]
mod streaming_io;

#[path = "common/server_streaming_idle_support.rs"]
mod idle_support;

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{Arc, Mutex, PoisonError, atomic::Ordering},
};

use futures::FutureExt;
use idle_support::*;
use streaming_io::{
    producers::{ProducerHandles, run_with_producers},
    request_bytes,
    write_frame,
};
use tokio::{
    io::DuplexStream,
    time::{sleep, timeout},
};
use tokio_util::codec::Framed;
use wireframe::{
    app::{Envelope, WireframeApp},
    codec::{FrameCodec, LengthDelimitedFrameCodec},
    serializer::BincodeSerializer,
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestError, TestResult};

/// A peer that disconnects while its stream is still idle must release the
/// connection instead of waiting forever for a producer that never yields.
#[tokio::test(start_paused = true)]
async fn idle_stream_is_cancelled_when_the_peer_disconnects() -> TestResult {
    let IdleConnection {
        mut client,
        connection,
        teardowns,
        installed,
    } = spawn_idle_connection().await?;

    let ((), outcome) = connection
        .run_and_join_within(CONNECTION_SETTLE, async move {
            write_frame(
                &mut client,
                &request_bytes(IDLE_ROUTE, REQUEST_CORRELATION)?,
            )
            .await?;
            wait_for_installed_stream(&installed).await?;

            // Dropping the peer closes both halves: the server sees EOF while
            // the producer is still pending. The half-close grace must cancel
            // the idle stream once it expires (advanced automatically by the
            // paused clock).
            drop(client);
            Ok::<(), TestError>(())
        })
        .await?;
    let connection_result = connection_outcome(outcome)?;

    ensure(
        connection_result.is_ok(),
        format!("a cancelled idle stream is not an I/O failure: {connection_result:?}"),
    )?;
    ensure(
        teardowns.load(Ordering::SeqCst) == 1,
        "teardown runs once after an idle-stream disconnect",
    )?;
    Ok(())
}

/// A pipelined request must not hide a later disconnect from an idle stream.
///
/// The read half stops being polled once the second request is buffered, so a
/// peer that leaves afterwards is not seen by the reader. The response wait is
/// still bounded, so the connection task, its gauge guard, and teardown cannot
/// stay pending forever.
#[tokio::test(start_paused = true)]
async fn buffered_request_does_not_pin_an_idle_stream() -> TestResult {
    let IdleConnection {
        mut client,
        connection,
        teardowns,
        installed,
    } = spawn_idle_connection().await?;

    let ((), outcome) = connection
        .run_and_join_within(CONNECTION_SETTLE, async move {
            write_frame(
                &mut client,
                &request_bytes(IDLE_ROUTE, REQUEST_CORRELATION)?,
            )
            .await?;
            wait_for_installed_stream(&installed).await?;

            // The second request is read while the first response is still
            // idle. The write completes only once the server has drained the
            // duplex buffer, so the request is buffered with the read half no
            // longer polled.
            write_frame(
                &mut client,
                &request_bytes(IDLE_ROUTE, REQUEST_CORRELATION)?,
            )
            .await?;
            drop(client);
            Ok::<(), TestError>(())
        })
        .await?;

    let connection_result = match outcome {
        JoinOutcome::Finished(result) => result,
        JoinOutcome::Failed(error) => {
            return Err(TestError::Msg(format!("connection task failed: {error}")));
        }
        // The expired path has already aborted and awaited the task, so the
        // failure knows nothing is still running.
        JoinOutcome::TimedOut => {
            return Err(TestError::Msg(
                "a buffered request pinned the idle stream".into(),
            ));
        }
    };
    ensure(
        connection_result.is_ok(),
        format!("a cancelled idle stream is not an I/O failure: {connection_result:?}"),
    )?;
    ensure(
        teardowns.load(Ordering::SeqCst) == 1,
        "teardown runs once after a disconnect behind a buffered request",
    )?;
    Ok(())
}

/// Buffering a request must not make later responses unobservable.
///
/// The buffered frame cancels only the per-dispatch signal. The next response
/// is therefore watched again, so a producer that pauses longer than the idle
/// grace still delivers both frames. A connection-wide signal would already be
/// cancelled when that response starts, so the grace would expire inside the
/// pause and truncate the stream.
#[tokio::test(start_paused = true)]
async fn buffered_request_does_not_disarm_later_observation() -> TestResult {
    let PacedConnection {
        mut client,
        connection,
        installed,
        producers,
    } = spawn_paced_connection().await?;
    run_with_producers(producers, async move |_producers| {
        let ((), outcome) = connection
            .run_and_join_within(CONNECTION_SETTLE, async move {
                queue_behind_idle_response(&mut client, &installed).await?;

                let codec = LengthDelimitedFrameCodec::new(MAX_FRAME_LENGTH);
                let mut framed = Framed::new(client, codec.decoder());
                // The second frame only arrives because the peer is observed
                // again. Under the idle grace it would never be produced: the
                // grace expires inside the producer's pause. One deadline
                // covers the whole read because a paused clock advances to the
                // nearest timer.
                let data = timeout(
                    CONNECTION_SETTLE,
                    read_payloads(&mut framed, PACED_FRAME_COUNT),
                )
                .await
                .map_err(|_| TestError::Msg("a paced frame never arrived".into()))??;

                ensure(
                    data == vec![vec![1_u8], vec![2_u8]],
                    format!("both paced frames must be delivered in order: {data:?}"),
                )?;

                drop(framed);
                Ok::<(), TestError>(())
            })
            .await?;
        match outcome {
            JoinOutcome::Finished(result) => ensure(
                result.is_ok(),
                format!("the connection must not fail: {result:?}"),
            ),
            JoinOutcome::Failed(error) => {
                Err(TestError::Msg(format!("connection task failed: {error}")))
            }
            JoinOutcome::TimedOut => Err(TestError::Msg(format!(
                "connection cleanup did not finish within {CONNECTION_SETTLE:?}"
            ))),
        }
    })
    .await
}

/// The producer's third send must stay blocked until the paced reader makes
/// room, proving the actor transmits transport back-pressure to its source.
async fn spawn_backpressured_connection(
    send_results: &Arc<Mutex<Vec<bool>>>,
    producers: &ProducerHandles,
) -> TestResult<(DuplexStream, ServerTaskGuard<std::io::Result<()>>)> {
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::default().route_response(
        BACKPRESSURE_ROUTE,
        producer_handler(
            Arc::clone(send_results),
            ProducerHandles::clone(producers),
            FRAME_COUNT,
            None,
        ),
    )?;
    let prepared = app
        .prepare()
        .await
        .map_err(|error| TestError::Msg(format!("prepare app: {error}")))?;

    let (client, server) = tokio::io::duplex(DUPLEX_CAPACITY);
    let connection = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server).await
    }));
    Ok((client, connection))
}

#[tokio::test]
async fn producer_send_blocks_until_the_reader_progresses() -> TestResult {
    let send_results = Arc::new(Mutex::new(Vec::new()));
    let producers: ProducerHandles = Arc::new(Mutex::new(Vec::new()));
    let (client, connection) = spawn_backpressured_connection(&send_results, &producers).await?;

    run_with_producers(producers, async move |_producers| {
        let mut connection_slot = Some(connection);
        let scenario = AssertUnwindSafe(run_backpressure_scenario(
            client,
            &mut connection_slot,
            &send_results,
        ))
        .catch_unwind()
        .await;
        match scenario {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                abort_idle_connection(&mut connection_slot).await;
                Err(error)
            }
            Err(payload) => {
                abort_idle_connection(&mut connection_slot).await;
                resume_unwind(payload);
            }
        }
    })
    .await
}

/// Prove the third producer send stays blocked, then let it drain.
async fn run_backpressure_scenario(
    mut client: DuplexStream,
    connection: &mut Option<ServerTaskGuard<std::io::Result<()>>>,
    send_results: &Arc<Mutex<Vec<bool>>>,
) -> TestResult {
    prove_backpressure(&mut client, connection.as_ref(), send_results).await?;
    drain_after_backpressure(client, connection, send_results).await
}

/// Fill the transport and channel and assert the third producer send is blocked.
async fn prove_backpressure(
    client: &mut DuplexStream,
    connection: Option<&ServerTaskGuard<std::io::Result<()>>>,
    send_results: &Arc<Mutex<Vec<bool>>>,
) -> TestResult {
    write_frame(
        client,
        &request_bytes(BACKPRESSURE_ROUTE, REQUEST_CORRELATION)?,
    )
    .await?;
    // Wait for the two accepted sends rather than assuming a fixed sleep is
    // long enough on a loaded runner.
    wait_for_sends(
        send_results,
        2,
        "the first two producer sends never completed",
    )
    .await?;
    // Give a third send time to complete if back-pressure were absent.
    sleep(BACKPRESSURE_SETTLE).await;

    // The first frame occupies the transport, the second occupies the
    // capacity-one channel, and the third send has nowhere to go.
    let recorded = send_results
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    ensure(
        recorded == vec![true, true],
        format!("the third producer send must remain blocked: {recorded:?}"),
    )?;
    ensure(
        connection.is_some_and(ServerTaskGuard::is_running),
        "the connection must stay pending while the reader has not progressed",
    )
}

/// Read one frame, observe the blocked send proceed, and finish the connection.
///
/// Takes the peer by value so dropping the framed reader closes the transport
/// and lets the connection finish; dropping a borrow would leave the peer open.
async fn drain_after_backpressure(
    client: DuplexStream,
    connection: &mut Option<ServerTaskGuard<std::io::Result<()>>>,
    send_results: &Arc<Mutex<Vec<bool>>>,
) -> TestResult {
    // Reading one frame frees transport capacity, so the blocked write — and
    // the producer waiting on it — must make progress. This distinguishes real
    // back-pressure from a send that merely stays pending.
    let codec = LengthDelimitedFrameCodec::new(MAX_FRAME_LENGTH);
    let mut framed = Framed::new(client, codec.decoder());
    read_payloads(&mut framed, 1).await?;
    wait_for_sends(
        send_results,
        3,
        "reading a frame must release the blocked producer send",
    )
    .await?;

    // Closing the peer drops the remaining frames and lets the stream end.
    drop(framed);
    let guard = connection.take().ok_or("connection guard missing")?;
    let _outcome = finish_idle_connection(guard).await?;
    Ok(())
}
