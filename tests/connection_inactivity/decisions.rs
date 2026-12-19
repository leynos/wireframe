//! What a protocol can do when an inactivity deadline expires.
//!
//! The expiry hook may close, re-arm, or disarm. Most cases drive one prepared
//! connection under a paused clock and assert the instant the connection
//! closes or stays open and that teardown runs exactly once. Some also assert
//! the frames the peer reads. The queued-push case asserts the frames and
//! teardown without the close instant, and the case for a peer that stops
//! reading asserts that the connection still ends within a fixed bound.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{sleep, timeout},
};
use wireframe::{
    app::{Envelope, Handler},
    inactivity::{ActivityRule, InactivityConfig, InactivityDecision},
    push::PushHandle,
};
use wireframe_testing::TestResult;

use crate::{
    fallible_check::check,
    fallible_check_equal::check_equal,
    inactivity_support::{
        Captured,
        Connection,
        InactivityApp,
        PERIOD,
        ROUTE,
        ScriptedProtocol,
        wire_frame,
    },
    protocol_request::request_frame,
};

/// The last instant, in whole milliseconds, before [`PERIOD`] has passed.
const JUST_BEFORE_PERIOD: Duration = Duration::from_millis(59_999);

/// Frame the scripted protocol queues on every expiry.
const NOTICE: &[u8] = b"idle";

/// Handler that accepts a request and replies with nothing.
fn silent_handler() -> Handler<Envelope> { Arc::new(|_env: &Envelope, _| Box::pin(async {})) }

/// Start a connection whose protocol answers expiries with `decisions`.
async fn start(
    decisions: &[InactivityDecision],
    frame: Option<&'static [u8]>,
) -> TestResult<(Connection, crate::inactivity_support::ExpiryLog)> {
    let protocol = ScriptedProtocol::new(decisions, frame);
    let log = protocol.log();
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD))
        .route(ROUTE, silent_handler())?
        .with_protocol(protocol);
    Ok((Connection::start(app).await?, log))
}

#[tokio::test(start_paused = true)]
async fn an_expiry_can_push_a_frame_and_close_the_connection() -> TestResult {
    let (connection, log) = start(&[InactivityDecision::Close], Some(NOTICE)).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            let (received, closed_at) = peer.read_until_closed().await?;

            check_equal(&closed_at, &PERIOD, "closed at")?;
            check_equal(
                &received,
                &wire_frame(NOTICE)?,
                "frame read before the close",
            )?;
            Ok(check_equal(
                &log.expiries(),
                &vec![PERIOD],
                "expiries the protocol observed",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_rearmed_deadline_expires_again_after_another_period() -> TestResult {
    let (connection, log) = start(
        &[InactivityDecision::Rearm, InactivityDecision::Close],
        Some(NOTICE),
    )
    .await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            let mut first = vec![0_u8; wire_frame(NOTICE)?.len()];
            peer.client.read_exact(&mut first).await?;
            let probed_at = peer.elapsed();
            let (rest, closed_at) = peer.read_until_closed().await?;

            check_equal(&probed_at, &PERIOD, "first expiry, which only probes")?;
            check_equal(&first, &wire_frame(NOTICE)?, "first")?;
            check_equal(&closed_at, &(PERIOD * 2), "closed at")?;
            check_equal(&rest, &wire_frame(NOTICE)?, "rest")?;
            Ok(check_equal(
                &log.expiries(),
                &vec![PERIOD, PERIOD],
                "expiries the protocol observed",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_disarmed_deadline_stays_silent_until_activity_arms_it_again() -> TestResult {
    let (connection, log) = start(&[InactivityDecision::Disarm], None).await?;
    let quiet = PERIOD * 5;

    let ((), teardowns) = connection
        .run(async |peer| {
            // The first expiry only changes status: nothing is written and the
            // connection stays open however long the peer stays quiet.
            let mut byte = [0_u8; 1];
            let silence = timeout(quiet, peer.client.read(&mut byte)).await;
            check(silence.is_err(), "a disarmed connection must stay open")?;
            check_equal(
                &log.expiries(),
                &vec![PERIOD],
                "expiries the protocol observed",
            )?;

            // A completed message is activity, so it arms the deadline once
            // more.
            peer.client.write_all(&request_frame(ROUTE)?).await?;
            let (_received, closed_at) = peer.read_until_closed().await?;

            check_equal(&closed_at, &(quiet + PERIOD), "closed at")?;
            Ok(check_equal(
                &log.expiries(),
                &vec![PERIOD, PERIOD],
                "expiries the protocol observed",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_closing_frame_follows_the_pushes_already_queued() -> TestResult {
    const QUEUED: &[u8] = b"queued";
    // A single-slot stream keeps the first push on the wire unread, so the
    // second is still in its queue when the deadline expires.
    let pushes = Captured::<PushHandle<Bytes>>::default();
    let captured = pushes.clone();
    let protocol = ScriptedProtocol::new(&[InactivityDecision::Close], Some(NOTICE))
        .with_setup(move |handle, _ctx| captured.set(Some(handle.clone())));
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD).rearm_on(ActivityRule::Manual))
        .route(ROUTE, silent_handler())?
        .with_protocol(protocol);
    let connection = Connection::start_with_buffer(app, 1).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            sleep(JUST_BEFORE_PERIOD).await;
            let push_handle = pushes.get()?;
            push_handle
                .push_high_priority(Bytes::from_static(QUEUED))
                .await?;
            push_handle
                .push_low_priority(Bytes::from_static(QUEUED))
                .await?;
            // Let the deadline pass while the first push is still blocked on
            // the wire.
            sleep(Duration::from_millis(2)).await;
            let (received, _closed_at) = peer.read_until_closed().await?;

            let expected = [
                wire_frame(QUEUED)?,
                wire_frame(QUEUED)?,
                wire_frame(NOTICE)?,
            ]
            .concat();
            Ok(check_equal(
                &received,
                &expected,
                "frames read, closing frame last",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_never_reads_cannot_hold_an_expired_connection_open() -> TestResult {
    // The stream buffers less than the closing frame, so the write blocks
    // until the connection gives up on a peer that is not reading.
    let protocol = ScriptedProtocol::new(&[InactivityDecision::Close], Some(NOTICE));
    let log = protocol.log();
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD))
        .route(ROUTE, silent_handler())?
        .with_protocol(protocol);
    let connection = Connection::start_with_buffer(app, 1).await?;

    let ((), teardowns) = connection
        .run_within(Duration::from_hours(1), async |_peer| {
            sleep(PERIOD).await;
            Ok(())
        })
        .await?;

    check_equal(
        &log.expiries(),
        &vec![PERIOD],
        "expiries the protocol observed",
    )?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}
