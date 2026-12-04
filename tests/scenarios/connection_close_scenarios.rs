//! Scenario tests for server-initiated connection close.

use rstest_bdd_macros::scenario;

use crate::fixtures::connection_close::*;

#[scenario(
    path = "tests/features/connection_close.feature",
    name = "A handler closes its own connection after its reply"
)]
fn handler_closes_its_own_connection(connection_close_world: ConnectionCloseWorld) {
    let _ = connection_close_world;
}

#[scenario(
    path = "tests/features/connection_close.feature",
    name = "Another task pushes a final frame and closes gracefully"
)]
fn another_task_closes_gracefully(connection_close_world: ConnectionCloseWorld) {
    let _ = connection_close_world;
}

#[scenario(
    path = "tests/features/connection_close.feature",
    name = "Closing a closed connection is a reported no-op"
)]
fn closing_a_closed_connection(connection_close_world: ConnectionCloseWorld) {
    let _ = connection_close_world;
}

#[scenario(
    path = "tests/features/connection_close.feature",
    name = "A draining stop writes a frame queued before the stop"
)]
fn draining_stop_writes_queued_frame(connection_close_world: ConnectionCloseWorld) {
    let _ = connection_close_world;
}
