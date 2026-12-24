//! `InactivityWorld` fixture for the connection inactivity scenarios.
//!
//! Each scenario drives one prepared connection to its close on a paused
//! Tokio clock, so the closing time a step asserts is exact virtual time.

use std::{sync::Arc, time::Duration};

use rstest::fixture;
use tokio::{io::AsyncWriteExt, time::sleep};
use wireframe::{
    app::{Envelope, Handler},
    inactivity::{ActivityRule, InactivityConfig, InactivityDecision, InactivityHandle},
};
pub use wireframe_testing::TestResult;

use crate::{
    inactivity_support::{
        Captured,
        Connection,
        ConnectionPeer,
        InactivityApp,
        PERIOD,
        ROUTE,
        ScriptedProtocol,
        unfinished_request,
        wire_frame,
    },
    protocol_request::request_frame,
};

/// Frame the protocol queues when a scenario asks for a closing notice.
const NOTICE: &[u8] = b"idle";

/// What happens on the connection part-way through its period.
#[derive(Clone, Copy, Debug)]
pub enum MidPeriod {
    /// The peer writes one complete request.
    CompleteRequest,
    /// The peer writes a request frame without its last byte and stops.
    UnfinishedFrame,
    /// The application re-arms the deadline through its handle.
    ApplicationTouch,
}

/// What a finished connection left behind for the assertions.
#[derive(Debug)]
struct Outcome {
    /// Bytes the peer read before the connection closed.
    received: Vec<u8>,
    /// Virtual time at which the connection closed.
    closed_at: Duration,
    /// Number of times the teardown callback ran.
    teardowns: usize,
    /// Idle time each expiry reported to the protocol.
    expiries: Vec<Duration>,
}

/// Test world driving one connection with an inactivity deadline.
#[derive(Debug)]
pub struct InactivityWorld {
    /// Activity the deadline re-arms on by itself.
    rule: ActivityRule,
    /// Whether the protocol queues a notice when the deadline expires.
    sends_notice: bool,
    /// Result of the connection, once a scenario has run it.
    outcome: Option<Outcome>,
}

// rustfmt collapses simple fixtures into one line, which triggers unused_braces.
#[rustfmt::skip]
#[fixture]
pub fn inactivity_world() -> InactivityWorld {
    InactivityWorld { rule: ActivityRule::CompletedMessage, sends_notice: false, outcome: None }
}

impl InactivityWorld {
    /// Leave re-arming the deadline to the application.
    pub fn rearm_manually(&mut self) { self.rule = ActivityRule::Manual; }

    /// Have the protocol queue a notice when the deadline expires.
    pub fn send_notice_on_expiry(&mut self) { self.sends_notice = true; }

    /// Run the connection to its close on a paused clock.
    ///
    /// `mid_period` happens `after` the connection starts, when one is given.
    ///
    /// # Errors
    ///
    /// Returns an error when the runtime cannot be built or the connection
    /// does not end as a normal completion.
    pub fn run(&mut self, mid_period: Option<(MidPeriod, Duration)>) -> TestResult {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()?;
        self.outcome = Some(runtime.block_on(self.drive(mid_period))?);
        Ok(())
    }

    /// Start the connection, apply the mid-period event, and await the close.
    async fn drive(&self, mid_period: Option<(MidPeriod, Duration)>) -> TestResult<Outcome> {
        let deadline = Captured::<InactivityHandle>::default();
        let captured = deadline.clone();
        let notice = self.sends_notice.then_some(NOTICE);
        let protocol = ScriptedProtocol::new(&[InactivityDecision::Close], notice)
            .with_setup(move |_pushes, ctx| captured.set(ctx.inactivity().cloned()));
        let log = protocol.log();
        let handler: Handler<Envelope> = Arc::new(|_env: &Envelope, _| Box::pin(async {}));
        let app = InactivityApp::new()?
            .inactivity(InactivityConfig::new(PERIOD).rearm_on(self.rule))
            .route(ROUTE, handler)?
            .with_protocol(protocol);
        let connection = Connection::start(app).await?;
        let ((received, closed_at), teardowns) = connection
            .run(async |peer| {
                if let Some((event, after)) = mid_period {
                    sleep(after).await;
                    apply(event, peer, &deadline).await?;
                }
                peer.read_until_closed().await
            })
            .await?;
        Ok(Outcome {
            received,
            closed_at,
            teardowns,
            expiries: log.expiries(),
        })
    }

    /// Return the finished connection's outcome.
    fn outcome(&self) -> TestResult<&Outcome> {
        self.outcome
            .as_ref()
            .ok_or_else(|| "the scenario has not run its connection yet".into())
    }

    /// Check the connection closed at `expected` virtual time.
    ///
    /// # Errors
    ///
    /// Returns an error naming both instants when they differ.
    pub fn check_closed_at(&self, expected: Duration) -> TestResult {
        let closed_at = self.outcome()?.closed_at;
        if closed_at == expected {
            return Ok(());
        }
        Err(format!("connection closed at {closed_at:?}, expected {expected:?}").into())
    }

    /// Check the protocol was told about exactly one expiry of one period.
    ///
    /// # Errors
    ///
    /// Returns an error carrying the observed expiries when they differ.
    pub fn check_one_expiry_observed(&self) -> TestResult {
        let expiries = &self.outcome()?.expiries;
        if *expiries == [PERIOD] {
            return Ok(());
        }
        Err(format!("protocol observed expiries {expiries:?}, expected one of {PERIOD:?}").into())
    }

    /// Check the teardown callback ran exactly once.
    ///
    /// # Errors
    ///
    /// Returns an error carrying the observed count when it is not one.
    pub fn check_teardown_ran_once(&self) -> TestResult {
        let teardowns = self.outcome()?.teardowns;
        if teardowns == 1 {
            return Ok(());
        }
        Err(format!("teardown ran {teardowns} times, expected exactly once").into())
    }

    /// Check the peer read the notice, and nothing else, before the close.
    ///
    /// # Errors
    ///
    /// Returns an error carrying the bytes the peer read when they differ.
    pub fn check_notice_received(&self) -> TestResult {
        let received = &self.outcome()?.received;
        if *received == wire_frame(NOTICE)? {
            return Ok(());
        }
        Err(format!("peer read {received:?} instead of the closing notice").into())
    }
}

/// Apply one mid-period event to a running connection.
async fn apply(
    event: MidPeriod,
    peer: &mut ConnectionPeer,
    deadline: &Captured<InactivityHandle>,
) -> TestResult {
    match event {
        MidPeriod::CompleteRequest => {
            peer.client.write_all(&request_frame(ROUTE)?).await?;
        }
        MidPeriod::UnfinishedFrame => {
            peer.client.write_all(&unfinished_request()?).await?;
        }
        MidPeriod::ApplicationTouch => deadline.get()?.touch(),
    }
    Ok(())
}
