//! Unit tests for fallible, context-aware client request hooks.

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use rstest::rstest;

use super::{
    frame_hooks_support::{
        StatefulTestClient,
        counting_error_handler,
        lock_log,
        run_stateful_hook_test,
        run_stateful_test,
    },
    helpers::TestResult,
    request_hooks_support::spawn_capturing_server,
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

/// Direction selected for the contextual rejection cases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RejectDirection {
    /// A request rejected before framing.
    Outbound,
    /// A response rejected after it was consumed.
    Inbound,
}

impl RejectDirection {
    /// Expected origin for this direction.
    const fn origin(self) -> FrameOrigin {
        match self {
            Self::Outbound => FrameOrigin::Request,
            Self::Inbound => FrameOrigin::Response,
        }
    }

    /// Whether the rejection must recycle the connection.
    const fn should_recycle(self) -> bool { matches!(self, Self::Inbound) }

    /// Number of request frames that may reach the server.
    const fn sent_frames(self) -> usize {
        match self {
            Self::Outbound => 0,
            Self::Inbound => 1,
        }
    }
}

/// Run the operation for `direction`, returning its hook rejection.
async fn rejection_result(
    client: &mut StatefulTestClient<()>,
    direction: RejectDirection,
) -> TestResult<ClientError> {
    match direction {
        RejectDirection::Outbound => Ok(client
            .send(&Ping(1))
            .await
            .expect_err("the hook must reject the request")),
        RejectDirection::Inbound => {
            let request = Envelope::new(1, None, vec![1, 2, 3]);
            client.send_envelope(request).await?;
            Ok(client
                .receive_envelope::<Envelope>()
                .await
                .expect_err("the hook must reject the response"))
        }
    }
}

#[rstest]
#[case::outbound(RejectDirection::Outbound)]
#[case::inbound(RejectDirection::Inbound)]
#[tokio::test]
async fn contextual_rejection_is_typed_and_notifies_once(#[case] direction: RejectDirection) {
    let errors = Arc::new(AtomicUsize::new(0));
    let error_counter = Arc::clone(&errors);

    let captured = run_stateful_test(
        move |builder| match direction {
            RejectDirection::Outbound => builder
                .try_before_send(|_ctx| Err(ClientHookError::new("request rejected")))
                .on_error(counting_error_handler(error_counter)),
            RejectDirection::Inbound => builder
                .try_after_receive(|_ctx| Err(ClientHookError::new("response rejected")))
                .on_error(counting_error_handler(error_counter)),
        },
        move |client| {
            Box::pin(async move {
                let error = rejection_result(&mut *client, direction).await?;
                assert!(
                    matches!(
                        &error,
                        ClientError::HookRejected { origin, .. } if *origin == direction.origin()
                    ),
                    "expected a {direction:?} hook rejection, got {error:?}"
                );
                assert_eq!(
                    error.should_recycle_connection(),
                    direction.should_recycle(),
                    "recycling must follow the rejected direction"
                );
                Ok(())
            })
        },
        spawn_capturing_server(),
    )
    .await
    .expect("hook harness");

    assert_eq!(
        captured.len(),
        direction.sent_frames(),
        "only an inbound rejection may have written a request first"
    );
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

    let captured = run_stateful_test(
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
        spawn_capturing_server(),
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
