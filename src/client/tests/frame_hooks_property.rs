//! Property and ordering coverage for the client request-hook chain.
//!
//! The deterministic tests pin individual paths; these tests pin the
//! invariants those paths share: hooks execute in registration order whatever
//! mix of legacy and contextual forms is installed, and the inbound chain runs
//! before deserialization, so a rejecting hook wins over a decode failure.

use std::{
    num::NonZeroU8,
    sync::{Arc, Mutex},
};

use proptest::{collection::vec, prelude::*};

use super::{
    frame_hooks_support::{
        DefaultBuilder,
        lock_log,
        run_stateful_test,
        spawn_malformed_reply_server,
    },
    helpers::TestResult,
    request_hooks_support::spawn_capturing_server,
};
use crate::{
    app::Envelope,
    client::{ClientError, ClientHookError, FrameOrigin, WireframeClientBuilder},
    serializer::BincodeSerializer,
};

/// A minimal outbound message for the generated chains.
#[derive(bincode::Encode, bincode::BorrowDecode)]
struct Probe(u8);

/// One registered outbound hook form.
#[derive(Clone, Copy, Debug)]
enum HookForm {
    /// An infallible legacy closure.
    Legacy,
    /// A fallible, context-aware hook.
    Contextual,
}

/// Generate a short chain mixing both outbound hook forms.
fn hook_forms() -> impl Strategy<Value = Vec<HookForm>> {
    vec(
        prop_oneof![Just(HookForm::Legacy), Just(HookForm::Contextual)],
        1..=6,
    )
}

/// What one generated chain executed and wrote.
struct ChainObservation {
    /// Markers in hook-execution order.
    order: Vec<u8>,
    /// Bytes the server received for the request.
    payload: Vec<u8>,
}

/// Build a legacy hook that records `marker` and appends it to the payload.
fn legacy_marker_hook(
    log: Arc<Mutex<Vec<u8>>>,
    marker: u8,
) -> impl Fn(&mut Vec<u8>) + Send + Sync + 'static {
    move |bytes| {
        lock_log(&log).push(marker);
        bytes.push(marker);
    }
}

/// Build a contextual hook that records `marker` and appends it to the
/// payload.
fn contextual_marker_hook<C>(
    log: Arc<Mutex<Vec<u8>>>,
    marker: u8,
) -> impl for<'ctx, 'payload> Fn(
    &'ctx mut crate::client::OutboundFrameContext<'payload, C>,
) -> Result<(), ClientHookError>
+ Send
+ Sync
+ 'static
where
    C: Send + 'static,
{
    move |ctx| {
        lock_log(&log).push(marker);
        ctx.payload_vec_mut().push(marker);
        Ok(())
    }
}

/// Register one generated hook form on `builder`.
fn register_form(
    builder: DefaultBuilder,
    form: HookForm,
    log: &Arc<Mutex<Vec<u8>>>,
    marker: u8,
) -> DefaultBuilder {
    match form {
        HookForm::Legacy => builder.before_send(legacy_marker_hook(Arc::clone(log), marker)),
        HookForm::Contextual => {
            builder.try_before_send(contextual_marker_hook(Arc::clone(log), marker))
        }
    }
}

/// Register `forms` in order, send one request, and report the observations.
fn observe_chain_order(forms: &[HookForm]) -> TestResult<ChainObservation> {
    run_observation(forms, std::convert::identity)
}

/// Register `forms`, change the connection state type, and report what
/// survived the rebuild.
///
/// `on_connection_setup` changes `C` from `()` to `NonZeroU8`; the contextual
/// hooks are typed on the old state and are dropped, while legacy hooks keep
/// their registration order.
fn observe_retype_survival(forms: &[HookForm]) -> TestResult<ChainObservation> {
    run_observation(forms, |builder| {
        builder.on_connection_setup(|| async { NonZeroU8::new(1).expect("one is non-zero") })
    })
}

/// Register `forms`, apply `finish`, send one request, and report.
fn run_observation<C, H>(forms: &[HookForm], finish: H) -> TestResult<ChainObservation>
where
    C: Send + 'static,
    H: FnOnce(DefaultBuilder) -> WireframeClientBuilder<BincodeSerializer, (), C>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let log: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let hook_log = Arc::clone(&log);
        let configure = move |mut builder: DefaultBuilder| {
            for (index, form) in forms.iter().copied().enumerate() {
                let marker = u8::try_from(index).expect("the generated chain stays short");
                builder = register_form(builder, form, &hook_log, marker);
            }
            finish(builder)
        };

        let captured = run_stateful_test(
            configure,
            |client| {
                Box::pin(async move {
                    client.send(&Probe(1)).await?;
                    Ok(())
                })
            },
            spawn_capturing_server(),
        )
        .await?;

        Ok(ChainObservation {
            order: lock_log(&log).clone(),
            payload: captured.first().cloned().unwrap_or_default(),
        })
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// Legacy and contextual hooks share one chain and keep registration
    /// order, so each hook's marker reaches the wire after every earlier one.
    #[test]
    fn outbound_chain_preserves_registration_order(forms in hook_forms()) {
        let observation = observe_chain_order(&forms)
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        let expected = (0..forms.len())
            .map(|index| u8::try_from(index).expect("the generated chain stays short"))
            .collect::<Vec<_>>();

        prop_assert_eq!(
            &observation.order,
            &expected,
            "hooks must execute in registration order"
        );
        prop_assert!(
            observation.payload.ends_with(&expected),
            "the wire payload must end with each hook's marker in order"
        );
    }

    /// Changing the connection state type keeps every legacy hook in order and
    /// drops the contextual hooks typed on the previous state.
    #[test]
    fn connection_state_change_keeps_only_legacy_hooks(forms in hook_forms()) {
        let observation = observe_retype_survival(&forms)
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
        let expected = forms
            .iter()
            .enumerate()
            .filter(|(_, form)| matches!(form, HookForm::Legacy))
            .map(|(index, _)| u8::try_from(index).expect("the generated chain stays short"))
            .collect::<Vec<_>>();

        prop_assert_eq!(
            &observation.order,
            &expected,
            "only legacy hooks may survive a state-type change"
        );
        prop_assert!(
            observation.payload.ends_with(&expected),
            "the surviving legacy markers must keep their registration order"
        );
    }
}

/// A rejecting inbound hook must run before deserialization.
///
/// The server replies with bytes no `Envelope` can decode. Observing the hook
/// rejection rather than a decode error proves the chain runs first; a
/// reordering that decoded first would surface `ClientError::Wireframe`.
#[tokio::test]
async fn inbound_hooks_run_before_deserialization() {
    let captured = run_stateful_test(
        |builder| {
            builder.try_after_receive(|_ctx| Err(ClientHookError::new("rejected before decode")))
        },
        |client| {
            Box::pin(async move {
                client
                    .send_envelope(Envelope::new(1, None, vec![1, 2, 3]))
                    .await?;
                let error = client
                    .receive_envelope::<Envelope>()
                    .await
                    .expect_err("the hook must reject the undecodable reply");
                assert!(
                    matches!(
                        &error,
                        ClientError::HookRejected { origin, .. }
                            if *origin == FrameOrigin::Response
                    ),
                    "expected a Response hook rejection, got {error:?}"
                );
                Ok(())
            })
        },
        spawn_malformed_reply_server(),
    )
    .await
    .expect("hook harness");

    assert_eq!(captured.len(), 1, "the request must reach the server");
}
