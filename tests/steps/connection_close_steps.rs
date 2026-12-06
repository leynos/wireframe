//! Step definitions for server-initiated connection close behavioural tests.
//!
//! Each step drives the real server stored in [`ConnectionCloseWorld`] on its
//! shared runtime. Parameter names must match the fixture name declared in
//! `tests/fixtures/connection_close.rs`; `rstest_bdd` resolves fixtures by
//! parameter name.

use rstest_bdd_macros::{given, then, when};
use wireframe::close::CloseOutcome;
use wireframe_testing::TestResult;

use crate::fixtures::connection_close::ConnectionCloseWorld;

/// Start a server with a route that replies and then closes its connection.
#[given("a server whose farewell route closes its connection after replying")]
fn given_farewell_server(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.start_server()))?
}

/// Connect a client and wait for its connection to finish setup.
#[given("a client connected to that server")]
fn given_connected_client(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.connect_client()))?
}

/// Send one request to the route that closes after its reply.
#[when("the client requests the farewell route")]
fn when_farewell_requested(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.request_farewell()))?
}

/// Push one frame from outside the connection, then close it gracefully.
#[when("another task pushes a final frame and closes the connection gracefully")]
fn when_pushed_and_closed(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.push_and_close_gracefully()))?
}

/// Close the connection immediately from outside it.
#[when("another task closes the connection immediately")]
fn when_closed_immediately(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.close_immediately()))?
}

/// Queue one frame, then stop the server with a drain deadline.
#[when("a final frame is queued and the server stops with a drain deadline")]
fn when_draining_stop(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.queue_frame_and_drain()))?
}

/// Assert the peer read the handler's reply.
#[then("the client reads the farewell reply")]
fn then_farewell_reply(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.expect_farewell_reply()))?
}

/// Assert the peer read the frame pushed before the close.
#[then("the client reads the final frame")]
fn then_final_frame(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.expect_final_frame()))?
}

/// Assert the peer observed a clean end of stream.
#[then("the client reads the end of the stream")]
fn then_end_of_stream(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.expect_end_of_stream()))?
}

/// Assert the last close reported a completed flush.
#[then("the close reports that accepted output was flushed")]
fn then_close_flushed(connection_close_world: &ConnectionCloseWorld) -> TestResult {
    connection_close_world.expect_outcome(CloseOutcome::Flushed)
}

/// Assert the last close was a reported no-op.
#[then("the close reports that the connection was already closed")]
fn then_close_was_no_op(connection_close_world: &ConnectionCloseWorld) -> TestResult {
    connection_close_world.expect_outcome(CloseOutcome::AlreadyClosed)
}

/// Assert the application teardown hook ran exactly once.
#[then("connection teardown has run once")]
fn then_teardown_once(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.expect_one_teardown()))?
}

/// Assert the server finished draining and deregistered its connection.
#[then("the server finishes draining")]
fn then_server_drained(connection_close_world: &mut ConnectionCloseWorld) -> TestResult {
    connection_close_world.block_on(|world| Box::pin(world.expect_drained()))?
}
