//! Scenario tests for the connection inactivity deadline.

use rstest_bdd_macros::scenario;

use crate::fixtures::connection_inactivity::*;

#[scenario(
    path = "tests/features/connection_inactivity.feature",
    name = "An idle connection is closed when its deadline expires"
)]
fn idle_connection_closes(inactivity_world: InactivityWorld) { let _ = inactivity_world; }

#[scenario(
    path = "tests/features/connection_inactivity.feature",
    name = "An unfinished frame does not postpone the expiry"
)]
fn unfinished_frame_does_not_postpone(inactivity_world: InactivityWorld) {
    let _ = inactivity_world;
}

#[scenario(
    path = "tests/features/connection_inactivity.feature",
    name = "A completed message restarts the period"
)]
fn completed_message_restarts(inactivity_world: InactivityWorld) { let _ = inactivity_world; }

#[scenario(
    path = "tests/features/connection_inactivity.feature",
    name = "The application re-arms a deadline it owns"
)]
fn application_rearms(inactivity_world: InactivityWorld) { let _ = inactivity_world; }

#[scenario(
    path = "tests/features/connection_inactivity.feature",
    name = "The protocol sends a closing frame on expiry"
)]
fn protocol_sends_closing_frame(inactivity_world: InactivityWorld) { let _ = inactivity_world; }
