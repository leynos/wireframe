//! Builder rebuild and retype coverage for request hooks.

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use super::frame_hooks_support::{lock_log, run_stateful_hook_test};
use crate::{app::Envelope, client::WireframeClientBuilder, serializer::BincodeSerializer};

#[tokio::test]
async fn setup_drops_contextual_hooks_and_keeps_legacy_order() {
    let contextual_called = Arc::new(AtomicBool::new(false));
    let legacy_log = Arc::new(Mutex::new(Vec::new()));
    let called = Arc::clone(&contextual_called);
    let first = Arc::clone(&legacy_log);
    let second = Arc::clone(&legacy_log);

    run_stateful_hook_test(
        move |builder| {
            builder
                .before_send(move |_bytes: &mut Vec<u8>| {
                    lock_log(&first).push(b'A');
                })
                .try_before_send(move |_ctx| {
                    called.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .before_send(move |_bytes: &mut Vec<u8>| {
                    lock_log(&second).push(b'B');
                })
                .on_connection_setup(|| async { 7_u32 })
        },
        |client| {
            Box::pin(async move {
                client.send(&Envelope::new(1, None, vec![])).await?;
                assert_eq!(
                    client.connection_state().copied(),
                    Some(7),
                    "the setup handler must still produce state"
                );
                Ok(())
            })
        },
    )
    .await
    .expect("hook harness");

    assert!(
        !contextual_called.load(Ordering::SeqCst),
        "a contextual hook typed on the previous state must be dropped"
    );
    assert_eq!(
        &*lock_log(&legacy_log),
        b"AB",
        "legacy hooks must survive the state change in registration order"
    );
}

#[test]
fn legacy_hooks_survive_serializer_preamble_and_setup_rebuilds() {
    /// Preamble payload used only to force a builder type change.
    #[derive(bincode::Encode)]
    struct TestPreamble(u8);

    let builder = WireframeClientBuilder::new()
        .before_send(|_bytes: &mut Vec<u8>| {})
        .after_receive(|_bytes: &mut bytes::BytesMut| {})
        .serializer(BincodeSerializer)
        .with_preamble(TestPreamble(1))
        .on_connection_setup(|| async {});

    assert_eq!(
        builder.request_hooks.before_send.len(),
        1,
        "the before_send hook must survive every rebuild"
    );
    assert_eq!(
        builder.request_hooks.after_receive.len(),
        1,
        "the after_receive hook must survive every rebuild"
    );
}
