//! Shared-storage wire capture over a real loopback TCP connection.
//!
//! The server replies over one connection to two correlated requests: a small
//! reply that passes through unfragmented, then a reply one byte past the
//! fragment cap that must cross several frames. Each raw frame is decoded and
//! checked independently of the production fragment decoder, and the exact
//! bytes are pinned to the pre-change wire output so a storage change cannot
//! shift encoding, identifiers, or ordering.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

#[path = "common/server_harness.rs"]
mod server_harness;

#[path = "shared_packet_tcp/support.rs"]
mod support;

use support::{
    FRESH_CORRELATION,
    ROUTE_ID,
    ReplyExpectation,
    ReplyIdentity,
    SECOND_CORRELATION,
    check_pinned_frame,
    exchange_small_reply,
    expect_eof,
    fragmentation_config,
    large_payload,
    read_reply_frame,
    spawn_echo_server,
    verify_reply_fragments,
    write_envelope,
};
use tokio::{io::AsyncWriteExt, net::TcpStream};
use wireframe::{app::Envelope, byte_order::write_network_u32, fragment::MessageId};
use wireframe_testing::TestResult;

use crate::server_harness::stop;

/// Fixed pre-change wire bytes for the first reply frame, lower-case hex,
/// including the big-endian length prefix.
const SMALL_REPLY_HEX: &str = "0000000c2a010b080102030405060708";
/// Fixed pre-change wire bytes for the second reply's first fragment frame,
/// including the big-endian length prefix.
const FIRST_FRAGMENT_HEX: &str = "000000442a01164046524147000301000000070e151c232a31383f464d545b626970777e858c939aa1a8afb6bdc4cbd2d9e0e7eef5fc030a11181f262d343b424950575e656c737a";
/// Fixed wire bytes for the second reply's second fragment frame, derived
/// from the same pre-change capture (cap 55, final byte 0x81), including the
/// big-endian length prefix.
const SECOND_FRAGMENT_HEX: &str = "0000000e2a01160a46524147000301010181";

/// The two correlated replies preserve wire bytes, headers, and payload order.
#[tokio::test]
async fn correlated_replies_keep_wire_bytes_and_fragment_order() -> TestResult {
    let cap = fragmentation_config()?.fragment_payload_cap.get();
    let (addr, shutdown) = spawn_echo_server().await?;
    let mut client = TcpStream::connect(addr).await?;

    let small_frame = exchange_small_reply(&mut client).await?;
    let large = large_payload(cap + 1);
    write_envelope(
        &mut client,
        &Envelope::new(ROUTE_ID, Some(SECOND_CORRELATION), large.clone()),
    )
    .await?;

    let first_frame = read_reply_frame(&mut client).await?;
    let second_frame = read_reply_frame(&mut client).await?;
    check_pinned_frame(&small_frame, SMALL_REPLY_HEX, "small reply")?;
    check_pinned_frame(&first_frame, FIRST_FRAGMENT_HEX, "first fragment")?;
    check_pinned_frame(&second_frame, SECOND_FRAGMENT_HEX, "second fragment")?;

    let frames = [first_frame, second_frame];
    verify_reply_fragments(ReplyExpectation {
        frames: &frames,
        identity: ReplyIdentity {
            correlation: Some(SECOND_CORRELATION),
            message_id: MessageId::new(1),
        },
        lengths: &[cap, 1],
        payload: &large,
    })?;

    expect_eof(&mut client, "the correlated connection").await?;
    stop(&shutdown).await
}

/// A dropped peer does not stop a fresh connection from working.
#[tokio::test]
async fn disconnected_peer_leaves_a_fresh_connection_healthy() -> TestResult {
    let cap = fragmentation_config()?.fragment_payload_cap.get();
    let (addr, shutdown) = spawn_echo_server().await?;

    let mut broken = TcpStream::connect(addr).await?;
    // Announce a frame that never arrives, then disconnect.
    let mut partial = write_network_u32(64).to_vec();
    partial.extend_from_slice(&[1, 2, 3]);
    broken.write_all(&partial).await?;
    drop(broken);

    let mut fresh = TcpStream::connect(addr).await?;
    let large = large_payload(cap + 1);
    write_envelope(
        &mut fresh,
        &Envelope::new(ROUTE_ID, Some(FRESH_CORRELATION), large.clone()),
    )
    .await?;

    let frames = [
        read_reply_frame(&mut fresh).await?,
        read_reply_frame(&mut fresh).await?,
    ];
    verify_reply_fragments(ReplyExpectation {
        frames: &frames,
        identity: ReplyIdentity {
            correlation: Some(FRESH_CORRELATION),
            message_id: MessageId::new(0),
        },
        lengths: &[cap, 1],
        payload: &large,
    })?;

    expect_eof(&mut fresh, "the fresh connection").await?;
    stop(&shutdown).await
}
