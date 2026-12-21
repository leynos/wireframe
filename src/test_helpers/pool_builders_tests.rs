//! Lifecycle tests for pooled-client builders and scenario wrappers.

use std::{
    net::{SocketAddr, TcpStream},
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use futures::FutureExt as _;
use rstest::rstest;

use super::{build_preamble_pool_with, run_pool_server_scenario};
use crate::{
    client::ClientError,
    test_helpers::pool_client::{PoolServerBehavior, PoolTestServer, TestClientPool},
    testkit::{TestError, TestResult},
};

/// Fail unless the pool listener has already stopped accepting connections.
///
/// The probe is synchronous so it cannot yield to an abort-only drop task on a
/// current-thread runtime; a listener left bound by cleanup that was not
/// awaited still accepts the connection.
fn assert_listener_closed(addr: SocketAddr) -> TestResult {
    match TcpStream::connect_timeout(&addr, Duration::from_millis(50)) {
        Ok(_stream) => Err("the pool server still accepts connections".into()),
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => Ok(()),
        Err(error) => Err(format!("the pool listener did not close cleanly: {error}").into()),
    }
}

/// Shared slot that records the address seen by a scenario body.
type AddressSlot = Arc<Mutex<Option<SocketAddr>>>;

/// Share an address slot between the scenario body and the test.
fn shared_address_slot() -> (AddressSlot, AddressSlot) {
    let slot = Arc::new(Mutex::new(None));
    (Arc::clone(&slot), slot)
}

/// Record the address the body saw, so cleanup can be probed afterwards.
fn record_address(slot: &AddressSlot, addr: SocketAddr) {
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(addr);
}

/// Read the address recorded by the scenario body.
fn recorded_address(slot: &AddressSlot) -> TestResult<SocketAddr> {
    let recorded = *slot.lock().unwrap_or_else(PoisonError::into_inner);
    recorded.ok_or_else(|| {
        TestError::Msg("the scenario body never recorded its server address".to_owned())
    })
}

/// Trigger the body panic used to exercise scenario panic cleanup.
fn panic_scenario() -> ! { std::panic::panic_any("scenario panic") }

#[tokio::test]
async fn build_preamble_pool_shuts_down_server_when_builder_fails() -> TestResult {
    let server = PoolTestServer::start().await?;
    let addr = server.addr;
    let result = build_preamble_pool_with(server, |_addr, _count| async {
        Err::<TestClientPool, ClientError>(ClientError::PoolClosed)
    })
    .await;
    let error = match result {
        Err(error) => error,
        Ok((mut returned_server, _pool, _count)) => {
            let _cleanup = returned_server.shutdown().await;
            return Err("a failing builder must return its error".into());
        }
    };
    if !matches!(&error, ClientError::PoolClosed) {
        return Err(format!("expected the builder error unchanged, got {error}").into());
    }
    assert_listener_closed(addr)
}

#[tokio::test]
async fn run_pool_server_scenario_returns_value_and_stops_server() -> TestResult {
    let (body_slot, addr_slot) = shared_address_slot();
    let value = run_pool_server_scenario(PoolServerBehavior::EchoPong, async move |server| {
        record_address(&body_slot, server.addr);
        Ok(91_u32)
    })
    .await?;
    if value != 91 {
        return Err(format!("expected the body value 91, got {value}").into());
    }
    assert_listener_closed(recorded_address(&addr_slot)?)
}

#[tokio::test]
async fn run_pool_server_scenario_propagates_error_and_stops_server() -> TestResult {
    let (body_slot, addr_slot) = shared_address_slot();
    let outcome = run_pool_server_scenario(PoolServerBehavior::EchoPong, async move |server| {
        record_address(&body_slot, server.addr);
        Err::<(), TestError>(TestError::Msg("scenario error".to_owned()))
    })
    .await;
    let error = outcome
        .err()
        .ok_or("the scenario must return its body error")?;
    if error.to_string() != "scenario error" {
        return Err(format!("expected the body error unchanged, got {error}").into());
    }
    assert_listener_closed(recorded_address(&addr_slot)?)
}

#[rstest]
#[case::constructing_future(true)]
#[case::polling_future(false)]
#[tokio::test]
async fn run_pool_server_scenario_resumes_panic_and_stops_server(
    #[case] panic_on_construction: bool,
) -> TestResult {
    let (body_slot, addr_slot) = shared_address_slot();
    let outcome = AssertUnwindSafe(run_pool_server_scenario::<(), _>(
        PoolServerBehavior::EchoPong,
        move |server: &PoolTestServer| {
            record_address(&body_slot, server.addr);
            if panic_on_construction {
                panic_scenario();
            }
            async { panic_scenario() }
        },
    ))
    .catch_unwind()
    .await;
    let payload = match outcome {
        Err(payload) => payload,
        Ok(Ok(())) => return Err("the scenario panic must resume".into()),
        Ok(Err(error)) => {
            return Err(format!("the scenario panic must not become an error: {error}").into());
        }
    };
    if payload.downcast_ref::<&str>().copied() != Some("scenario panic") {
        return Err("the scenario panic payload must be preserved".into());
    }
    assert_listener_closed(recorded_address(&addr_slot)?)
}
