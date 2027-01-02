//! Smoke test for the runnable `hotline-toy` binary.
//!
//! The child starts with an empty environment plus `SERVER_ADDR`, completes
//! the FX-HL-01 handshake on a real loopback connection, and answers the
//! FX-HL-02 login fixture.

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

const PROGRAM: &str = env!("CARGO_BIN_EXE_hotline-toy");

#[tokio::test]
async fn hotline_binary_answers_the_login_fixture() -> TestResult {
    let addr = reserve_addr()?;
    let _process = start_binary(PROGRAM, addr)?;
    let mut stream = connect_with_retry(addr).await?;
    let handshake_reply = fixture("hotline/fx_hl_01_reply.hex")?;
    send(&mut stream, &fixture("hotline/fx_hl_01_handshake.hex")?).await?;
    let actual_handshake = read_exact(&mut stream, handshake_reply.len()).await?;
    assert_bytes_equal(&actual_handshake, &handshake_reply)?;
    let reply = fixture("hotline/fx_hl_02_reply.hex")?;
    send(&mut stream, &fixture("hotline/fx_hl_02_login.hex")?).await?;
    let actual_reply = read_exact(&mut stream, reply.len()).await?;
    assert_bytes_equal(&actual_reply, &reply)
}
