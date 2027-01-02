//! Smoke test for the runnable `modbus-tcp-toy` binary.
//!
//! The child starts with an empty environment plus `SERVER_ADDR`, so it can
//! only bind the address the test supplies. The test then exchanges the
//! FX-MB-01 fixture over a real loopback connection.

#![forbid(unsafe_code)]

#[expect(dead_code, reason = "shared helpers serve several toy test binaries")]
mod support;

use support::{
    assert_bytes_equal,
    connect_with_retry,
    fixture,
    read_exact,
    reserve_addr,
    send,
    start_binary,
};
use wireframe_testing::TestResult;

const PROGRAM: &str = env!("CARGO_BIN_EXE_modbus-tcp-toy");

#[tokio::test]
async fn modbus_binary_answers_the_read_fixture() -> TestResult {
    let addr = reserve_addr()?;
    let _process = start_binary(PROGRAM, addr)?;
    let mut stream = connect_with_retry(addr).await?;
    let expected = fixture("modbus/fx_mb_01_reply.hex")?;
    send(&mut stream, &fixture("modbus/fx_mb_01_request.hex")?).await?;
    let actual = read_exact(&mut stream, expected.len()).await?;
    assert_bytes_equal(&actual, &expected)
}
