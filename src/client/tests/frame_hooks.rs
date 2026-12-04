//! Unit tests for fallible, context-aware client request hooks.

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use super::frame_hooks_support::{
    counting_error_handler,
    lock_log,
    run_stateful_capture_test,
    run_stateful_hook_test,
};
use crate::{
    app::Envelope,
    client::{ClientError, ClientHookError, FrameDirection, FrameOrigin},
};

/// A minimal outbound message for hook tests that only send.
#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Ping(u8);

/// State used to prove contextual hooks observe `on_connection_setup` output.
struct HookState {
    /// Outbound hook increments.
    before: u32,
    /// Inbound hook increments.
    after: u32,
}

#[tokio::test]
async fn try_before_send_rejection_is_typed_and_notifies_once() {
    let errors = Arc::new(AtomicUsize::new(0));

    let captured = run_stateful_capture_test(
        |builder| {
            builder
                .try_before_send(|_ctx| Err(ClientHookError::new("request rejected")))
                .on_error(counting_error_handler(Arc::clone(&errors)))
        },
        |client| {
            Box::pin(async move {
                let error = client
                    .send(&Ping(1))
                    .await
                    .expect_err("the hook must reject the request");
                assert!(
                    matches!(
                        error,
                        ClientError::HookRejected {
                            origin: FrameOrigin::Request,
                            ..
                        }
                    ),
                    "expected a request hook rejection, got {error:?}"
                );
                assert!(
                    !error.should_recycle_connection(),
                    "a request rejected before framing leaves the socket reusable"
                );
                Ok(())
            })
        },
    )
    .await
    .expect("hook harness");

    assert!(
        captured.is_empty(),
        "a rejected request must never reach the server"
    );
    assert_eq!(
        errors.load(Ordering::SeqCst),
        1,
        "the error hook must run exactly once"
    );
}

#[tokio::test]
async fn try_after_receive_rejection_is_typed_and_notifies_once() {
    let errors = Arc::new(AtomicUsize::new(0));

    run_stateful_hook_test(
        |builder| {
            builder
                .try_after_receive(|_ctx| Err(ClientHookError::new("response rejected")))
                .on_error(counting_error_handler(Arc::clone(&errors)))
        },
        |client| {
            Box::pin(async move {
                let request = Envelope::new(1, None, vec![1, 2, 3]);
                client.send_envelope(request).await?;
                let error = client
                    .receive_envelope::<Envelope>()
                    .await
                    .expect_err("the hook must reject the response");
                assert!(
                    matches!(
                        error,
                        ClientError::HookRejected {
                            origin: FrameOrigin::Response,
                            ..
                        }
                    ),
                    "expected a response hook rejection, got {error:?}"
                );
                assert!(
                    error.should_recycle_connection(),
                    "a consumed inbound frame must recycle the socket"
                );
                Ok(())
            })
        },
    )
    .await
    .expect("hook harness");

    assert_eq!(
        errors.load(Ordering::SeqCst),
        1,
        "the error hook must run exactly once"
    );
}

#[tokio::test]
async fn outbound_chain_preserves_registration_order_across_forms() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let first = Arc::clone(&log);
    let second = Arc::clone(&log);
    let third = Arc::clone(&log);

    let captured = run_stateful_capture_test(
        move |builder| {
            builder
                .before_send(move |bytes: &mut Vec<u8>| {
                    lock_log(&first).push(b'A');
                    bytes.push(0xa);
                })
                .try_before_send(move |ctx| {
                    lock_log(&second).push(b'B');
                    ctx.payload_vec_mut().push(0xb);
                    Ok(())
                })
                .before_send(move |bytes: &mut Vec<u8>| {
                    lock_log(&third).push(b'C');
                    bytes.push(0xc);
                })
        },
        |client| {
            Box::pin(async move {
                client.send(&Ping(1)).await?;
                Ok(())
            })
        },
    )
    .await
    .expect("hook harness");

    assert_eq!(
        &*lock_log(&log),
        b"ABC",
        "hooks must run in registration order across both forms"
    );
    let frame = captured.first().expect("the server must capture one frame");
    assert!(
        frame.ends_with(&[0xa, 0xb, 0xc]),
        "both legacy and contextual mutations must reach the wire: {frame:?}"
    );
}

#[tokio::test]
async fn inbound_chain_preserves_registration_order_across_forms() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let first = Arc::clone(&log);
    let second = Arc::clone(&log);
    let third = Arc::clone(&log);

    run_stateful_hook_test(
        move |builder| {
            builder
                .after_receive(move |_bytes: &mut bytes::BytesMut| {
                    lock_log(&first).push(b'A');
                })
                .try_after_receive(move |_ctx| {
                    lock_log(&second).push(b'B');
                    Ok(())
                })
                .after_receive(move |_bytes: &mut bytes::BytesMut| {
                    lock_log(&third).push(b'C');
                })
        },
        |client| {
            Box::pin(async move {
                let request = Envelope::new(1, None, vec![]);
                client.send_envelope(request).await?;
                let _response: Envelope = client.receive_envelope().await?;
                Ok(())
            })
        },
    )
    .await
    .expect("hook harness");

    assert_eq!(
        &*lock_log(&log),
        b"ABC",
        "inbound hooks must run in registration order across both forms"
    );
}

#[tokio::test]
async fn contextual_hooks_read_and_mutate_setup_state() {
    run_stateful_hook_test(
        |builder| {
            builder
                .on_connection_setup(|| async {
                    HookState {
                        before: 0,
                        after: 0,
                    }
                })
                .try_before_send(|ctx| {
                    let state = ctx.state_mut().expect("setup state must be present");
                    state.before += 1;
                    Ok(())
                })
                .try_after_receive(|ctx| {
                    let state = ctx.state_mut().expect("setup state must be present");
                    state.after += 1;
                    Ok(())
                })
        },
        |client| {
            Box::pin(async move {
                let request = Envelope::new(1, None, vec![]);
                client.send_envelope(request).await?;
                let _response: Envelope = client.receive_envelope().await?;
                let state = client.connection_state().expect("setup state must survive");
                assert_eq!(
                    (state.before, state.after),
                    (1, 1),
                    "both hooks must mutate the connection state"
                );
                Ok(())
            })
        },
    )
    .await
    .expect("hook harness");
}

#[tokio::test]
async fn contexts_expose_origin_direction_and_correlation() {
    run_stateful_hook_test(
        |builder| {
            builder
                .try_before_send(|ctx| {
                    assert_eq!(ctx.origin(), FrameOrigin::Request);
                    assert_eq!(ctx.direction(), FrameDirection::Outbound);
                    assert_eq!(
                        ctx.correlation_id(),
                        Some(1),
                        "send_envelope stamps the first generated identifier"
                    );
                    assert!(!ctx.payload().is_empty(), "the payload must be visible");
                    Ok(())
                })
                .try_after_receive(|ctx| {
                    assert_eq!(ctx.origin(), FrameOrigin::Response);
                    assert_eq!(ctx.direction(), FrameDirection::Inbound);
                    assert_eq!(
                        ctx.correlation_id(),
                        None,
                        "ordinary responses have no expected identifier at hook time"
                    );
                    assert!(!ctx.payload().is_empty(), "the payload must be visible");
                    Ok(())
                })
        },
        |client| {
            Box::pin(async move {
                let request = Envelope::new(1, None, vec![]);
                client.send_envelope(request).await?;
                let _response: Envelope = client.receive_envelope().await?;
                Ok(())
            })
        },
    )
    .await
    .expect("hook harness");
}

#[tokio::test]
async fn no_setup_handler_yields_none_state() {
    run_stateful_hook_test(
        |builder| {
            builder
                .try_before_send(|ctx| {
                    assert!(ctx.state().is_none(), "no setup handler means no state");
                    assert!(
                        ctx.state_mut().is_none(),
                        "no setup handler means no mutable state"
                    );
                    Ok(())
                })
                .try_after_receive(|ctx| {
                    assert!(ctx.state().is_none(), "no setup handler means no state");
                    Ok(())
                })
        },
        |client| {
            Box::pin(async move {
                let request = Envelope::new(1, None, vec![]);
                client.send_envelope(request).await?;
                let _response: Envelope = client.receive_envelope().await?;
                Ok(())
            })
        },
    )
    .await
    .expect("hook harness");
}
