//! Step definitions for the client fragmentation and assembly scenarios.
//!
//! Every phrase carries a `client-fragmentation` prefix so it cannot collide
//! with another world's step definitions.

use rstest_bdd_macros::{given, then, when};
use wireframe_testing::TestResult;

use crate::fixtures::client_fragmentation_assembly::{
    ClientFragmentationAssemblyWorld,
    timeout_config,
};

#[given("a client-fragmentation world")]
fn given_world(client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld) {
    let _ = client_fragmentation_assembly_world;
}

#[given("a client-fragmentation fragmenting echo server")]
fn given_fragmenting_pair(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.block_on(|w| Box::pin(w.start_fragmenting_pair()))?
}

#[given("a client-fragmentation client with transport fragmentation enabled")]
fn given_fragmenting_client(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) {
    // The fragmenting pair scenario configures its client in the previous step.
    let _ = client_fragmentation_assembly_world;
}

#[given("a client-fragmentation protocol server sending a two-frame message")]
fn given_two_frame_server(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.block_on(|w| Box::pin(w.start_two_frame_server()))?
}

#[given("a client-fragmentation protocol server sending only a first frame")]
fn given_first_frame_server(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.block_on(|w| Box::pin(w.start_first_frame_only_server()))?
}

#[given("a client-fragmentation client with the test message assembler")]
fn given_assembler_client(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.block_on(|w| Box::pin(w.connect_assembler(None)))?
}

#[given("a client-fragmentation client with a {ms:u64} millisecond assembly timeout")]
fn given_timeout_client(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
    ms: u64,
) -> TestResult {
    if ms != 50 {
        return Err(format!("the fixture only supports a 50 ms timeout, got {ms}").into());
    }
    client_fragmentation_assembly_world
        .block_on(|w| Box::pin(async move { w.connect_assembler(Some(timeout_config()?)).await }))?
}

#[given("a client-fragmentation receiving server")]
fn given_receiving_server(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.block_on(|w| Box::pin(w.start_receiving_server()))?
}

#[given("a client-fragmentation client with a generated header budget of {len:usize} bytes")]
fn given_generated_header_client(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
    len: usize,
) -> TestResult {
    client_fragmentation_assembly_world
        .block_on(|w| Box::pin(w.connect_generated_header_client(len)))?
}

#[when("the client-fragmentation client calls with a {size:usize} byte payload")]
fn when_call_with_payload(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
    size: usize,
) -> TestResult {
    client_fragmentation_assembly_world.block_on(|w| Box::pin(w.call_with_payload(size)))?
}

#[when("the client-fragmentation client receives one message")]
fn when_receive_one(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.block_on(|w| Box::pin(w.receive_one()))?
}

#[when(
    "the client-fragmentation client streams {size:usize} bytes in {chunk:usize} byte chunks with \
     generated headers"
)]
fn when_stream_generated(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
    size: usize,
    chunk: usize,
) -> TestResult {
    client_fragmentation_assembly_world
        .block_on(|w| Box::pin(w.stream_with_generated_headers(size, chunk)))?
}

#[then("the client-fragmentation reply carries the same {size:usize} byte payload")]
fn then_reply_payload(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
    size: usize,
) -> TestResult {
    client_fragmentation_assembly_world.verify_reply_payload(size)
}

#[then("the client-fragmentation assembled body is the two-frame body")]
fn then_assembled_body(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.verify_assembled_body()
}

#[then("a client-fragmentation assembly timeout error is returned")]
fn then_assembly_timeout(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.verify_assembly_timeout()
}

#[then("the client-fragmentation server receives {count:usize} generated-header frames")]
fn then_generated_frame_count(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
    count: usize,
) -> TestResult {
    client_fragmentation_assembly_world.block_on(|w| Box::pin(w.collect_server_frames()))??;
    client_fragmentation_assembly_world.verify_generated_frame_count(count)
}

#[then("each client-fragmentation generated header declares its chunk length and final flag")]
fn then_generated_headers(
    client_fragmentation_assembly_world: &mut ClientFragmentationAssemblyWorld,
) -> TestResult {
    client_fragmentation_assembly_world.verify_generated_headers()
}
