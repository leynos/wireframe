//! Step definitions for the unified codec pipeline behavioural tests.
//!
//! Steps are synchronous; async fixture methods are driven via a shared
//! Tokio runtime.

use std::{future::Future, sync::OnceLock};

use rstest_bdd_macros::{given, then, when};
use tokio::runtime::Runtime;

use crate::fixtures::unified_codec::{ServerMode, TestResult, UnifiedCodecWorld};

fn runtime() -> TestResult<&'static Runtime> {
    static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();
    let runtime = RUNTIME.get_or_init(|| {
        Runtime::new().map_err(|error| format!("failed to create shared Tokio runtime: {error}"))
    });
    runtime.as_ref().map_err(|error| error.clone().into())
}

fn run_async<F, T>(future: F) -> TestResult<T>
where
    F: Future<Output = TestResult<T>>,
{
    runtime()?.block_on(future)
}

fn collect_and_verify_handler_payloads(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    run_async(unified_codec_world.collect_handler_payloads())?;
    unified_codec_world.verify_handler_payloads()
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given("a wireframe echo server with a buffer capacity of {cap:usize} bytes")]
fn given_echo_server(unified_codec_world: &mut UnifiedCodecWorld, cap: usize) -> TestResult {
    unified_codec_world.start_server(runtime()?, cap, ServerMode::Unfragmented)
}

#[given(
    "a wireframe echo server with a buffer capacity of {cap:usize} bytes and fragmentation enabled"
)]
fn given_echo_server_fragmented(
    unified_codec_world: &mut UnifiedCodecWorld,
    cap: usize,
) -> TestResult {
    unified_codec_world.start_server(runtime()?, cap, ServerMode::Fragmented)
}

#[given(
    "a wireframe echo server with a buffer capacity of {cap:usize} bytes, fragmentation enabled \
     and a failing second write"
)]
fn given_echo_server_failing_second_write(
    unified_codec_world: &mut UnifiedCodecWorld,
    cap: usize,
) -> TestResult {
    unified_codec_world.start_server(runtime()?, cap, ServerMode::FailingSecondWrite)
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when("the client sends a {size:usize}-byte payload")]
fn when_client_sends_payload(
    unified_codec_world: &mut UnifiedCodecWorld,
    size: usize,
) -> TestResult {
    run_async(unified_codec_world.send_payload(size))
}

#[when("the client sends a fragmented {size:usize}-byte payload")]
fn when_client_sends_fragmented(
    unified_codec_world: &mut UnifiedCodecWorld,
    size: usize,
) -> TestResult {
    run_async(unified_codec_world.send_fragmented_payload(size))
}

#[when("the client sends a fragmented payload at the fragment payload cap")]
fn when_client_sends_fragmented_at_cap(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    let size = unified_codec_world.fragment_payload_cap()?;
    run_async(unified_codec_world.send_fragmented_payload(size))
}

#[when("the client sends a fragmented payload one byte past the fragment payload cap")]
fn when_client_sends_fragmented_past_cap(
    unified_codec_world: &mut UnifiedCodecWorld,
) -> TestResult {
    let size = unified_codec_world.fragment_payload_cap()? + 1;
    run_async(unified_codec_world.send_fragmented_payload(size))
}

#[when("the client sends a payload one byte past the fragment payload cap")]
fn when_client_sends_past_cap(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    let size = unified_codec_world.fragment_payload_cap()? + 1;
    run_async(unified_codec_world.send_payload(size))
}

#[when("the client sends {count:usize} sequential {size:usize}-byte payloads")]
fn when_client_sends_sequential(
    unified_codec_world: &mut UnifiedCodecWorld,
    count: usize,
    size: usize,
) -> TestResult {
    run_async(unified_codec_world.send_sequential_payloads(count, size))
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then("the handler receives the original payload")]
fn then_handler_receives_payload(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    collect_and_verify_handler_payloads(unified_codec_world)
}

#[then("the handler receives the reassembled payload")]
fn then_handler_receives_reassembled(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    collect_and_verify_handler_payloads(unified_codec_world)
}

#[then("the handler receives all {count:usize} payloads in order")]
fn then_handler_receives_all(
    unified_codec_world: &mut UnifiedCodecWorld,
    count: usize,
) -> TestResult {
    run_async(unified_codec_world.collect_handler_payloads())?;
    let observed = &unified_codec_world.handler_observed;
    if observed.len() != count {
        return Err(format!("expected {count} handler payloads, got {}", observed.len()).into());
    }
    unified_codec_world.verify_handler_payloads()
}

#[then("the client receives a response matching the original payload")]
fn then_client_receives_response(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    run_async(unified_codec_world.collect_single_response())?;
    unified_codec_world.verify_response_payloads()?;
    run_async(unified_codec_world.await_server())
}

#[then("the client receives a fragmented response matching the original payload")]
fn then_client_receives_fragmented(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    run_async(unified_codec_world.collect_fragmented_response())?;
    unified_codec_world.verify_response_payloads()?;
    run_async(unified_codec_world.await_server())
}

#[then("the client receives an unfragmented response matching the original payload")]
fn then_client_receives_unfragmented(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    run_async(unified_codec_world.collect_single_response())?;
    unified_codec_world.verify_unfragmented()?;
    unified_codec_world.verify_response_payloads()?;
    run_async(unified_codec_world.await_server())
}

#[then("the client receives {count:usize} responses matching the original payloads")]
fn then_client_receives_sequential(
    unified_codec_world: &mut UnifiedCodecWorld,
    count: usize,
) -> TestResult {
    run_async(unified_codec_world.collect_sequential_responses(count))?;
    unified_codec_world.verify_response_payloads()?;
    run_async(unified_codec_world.await_server())
}

#[then("the response correlation is {correlation:u64}")]
fn then_response_correlation(
    unified_codec_world: &mut UnifiedCodecWorld,
    correlation: u64,
) -> TestResult {
    let correlations = &unified_codec_world.response_correlations;
    if correlations.is_empty() {
        return Err("no response correlation was recorded".into());
    }
    if correlations
        .iter()
        .any(|observed| *observed != Some(correlation))
    {
        return Err(
            format!("expected response correlation {correlation}, got {correlations:?}").into(),
        );
    }
    Ok(())
}

#[then("the client observes a single fragment before the connection closes")]
fn then_client_observes_single_fragment(unified_codec_world: &mut UnifiedCodecWorld) -> TestResult {
    let (frames, saw_last, attempts, server_failed) =
        run_async(unified_codec_world.observe_failed_second_write())?;
    if frames != 1 {
        return Err(format!("expected one fragment frame before the close, got {frames}").into());
    }
    if saw_last {
        return Err("the observed fragment must not claim to be the last".into());
    }
    if attempts != 2 {
        return Err(format!("expected two write attempts, got {attempts}").into());
    }
    if !server_failed {
        return Err("the server task must fail on the second write".into());
    }
    Ok(())
}
