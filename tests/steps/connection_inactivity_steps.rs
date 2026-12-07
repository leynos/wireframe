//! Step definitions for the connection inactivity scenarios.
//!
//! The steps are synchronous; the world runs each connection to its close on
//! its own paused runtime, so a `When` step returns once the connection has
//! ended.

use std::time::Duration;

use rstest_bdd_macros::{given, then, when};

use crate::fixtures::connection_inactivity::{InactivityWorld, MidPeriod, TestResult};

#[given("a connection that expires after 60 seconds of inactivity")]
fn given_default_deadline(inactivity_world: &mut InactivityWorld) { let _ = inactivity_world; }

#[given("a connection whose deadline only the application re-arms")]
fn given_manual_deadline(inactivity_world: &mut InactivityWorld) {
    inactivity_world.rearm_manually();
}

#[given("a connection whose protocol sends a notice when it expires")]
fn given_notice_on_expiry(inactivity_world: &mut InactivityWorld) {
    inactivity_world.send_notice_on_expiry();
}

#[when("the peer sends nothing")]
fn when_peer_is_silent(inactivity_world: &mut InactivityWorld) -> TestResult {
    inactivity_world.run(None)
}

#[when("the peer sends an unfinished frame after {seconds:u64} seconds")]
fn when_unfinished_frame(inactivity_world: &mut InactivityWorld, seconds: u64) -> TestResult {
    inactivity_world.run(Some((
        MidPeriod::UnfinishedFrame,
        Duration::from_secs(seconds),
    )))
}

#[when("the peer sends a complete request after {seconds:u64} seconds")]
fn when_complete_request(inactivity_world: &mut InactivityWorld, seconds: u64) -> TestResult {
    inactivity_world.run(Some((
        MidPeriod::CompleteRequest,
        Duration::from_secs(seconds),
    )))
}

#[when("the application records activity after {seconds:u64} seconds")]
fn when_application_touches(inactivity_world: &mut InactivityWorld, seconds: u64) -> TestResult {
    inactivity_world.run(Some((
        MidPeriod::ApplicationTouch,
        Duration::from_secs(seconds),
    )))
}

#[then("the connection closes after {seconds:u64} seconds")]
fn then_closes_after(inactivity_world: &mut InactivityWorld, seconds: u64) -> TestResult {
    inactivity_world.check_closed_at(Duration::from_secs(seconds))
}

#[then("the protocol observes one expiry")]
fn then_one_expiry(inactivity_world: &mut InactivityWorld) -> TestResult {
    inactivity_world.check_one_expiry_observed()
}

#[then("the connection's teardown has run once")]
fn then_teardown_ran_once(inactivity_world: &mut InactivityWorld) -> TestResult {
    inactivity_world.check_teardown_ran_once()
}

#[then("the peer receives the notice before the connection closes")]
fn then_notice_received(inactivity_world: &mut InactivityWorld) -> TestResult {
    inactivity_world.check_notice_received()
}
