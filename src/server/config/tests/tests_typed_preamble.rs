//! Configuration regressions for paired typed preamble decoders.

use std::{io, net::TcpListener as StdTcpListener, sync::Arc, time::Duration};

use bincode::Decode;
use futures::future::BoxFuture;
use rstest::rstest;
use tokio::net::TcpStream;

use crate::{
    app::WireframeApp,
    preamble::{PreambleDecodeStep, PreambleDecoder, PreambleRejection},
    server::{
        WireframeServer,
        runtime::PreambleHooks,
        test_util::{TestPreamble, factory},
    },
};

/// Build a decoder that rejects each supplied prefix with `reason`.
fn rejecting_decoder(
    reason: &'static str,
) -> impl PreambleDecoder<TestPreamble, Rejection = &'static str> {
    move |_bytes: &[u8]| PreambleDecodeStep::Rejected(reason)
}

/// Provide a no-op handler for typed rejection configuration tests.
fn typed_failure_handler<'a>(
    _rejection: &'a PreambleRejection<&'static str>,
    _stream: &'a mut TcpStream,
) -> BoxFuture<'a, io::Result<()>> {
    Box::pin(async { Ok(()) })
}

#[rstest]
fn new_server_has_no_typed_preamble_strategy(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) {
    assert!(
        WireframeServer::new(factory).preamble_strategy.is_none(),
        "new servers should not install a typed preamble strategy"
    );
}

#[rstest]
fn typed_registration_preserves_legacy_callbacks(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) {
    let configured = WireframeServer::new(factory)
        .with_preamble::<TestPreamble>()
        .on_preamble_decode_success(|_preamble: &TestPreamble, _stream| Box::pin(async { Ok(()) }))
        .on_preamble_decode_failure(|_error, _stream| Box::pin(async { Ok::<(), io::Error>(()) }))
        .with_preamble_decoder(rejecting_decoder("typed"), typed_failure_handler);

    assert!(
        configured.preamble_strategy.is_some(),
        "typed registration should install a decoder strategy"
    );
    assert!(
        configured.on_preamble_success.is_some(),
        "typed registration should preserve the success callback"
    );
    assert!(
        configured.on_preamble_failure.is_some(),
        "typed registration should preserve the legacy failure callback"
    );

    let legacy_registered_later = configured
        .on_preamble_decode_success(|_preamble: &TestPreamble, _stream| Box::pin(async { Ok(()) }))
        .on_preamble_decode_failure(|_error, _stream| Box::pin(async { Ok::<(), io::Error>(()) }));
    assert!(
        legacy_registered_later.preamble_strategy.is_some(),
        "legacy callback registration should preserve the typed strategy"
    );
    assert!(
        legacy_registered_later.on_preamble_success.is_some(),
        "success callback registration should leave the success hook installed"
    );
    assert!(
        legacy_registered_later.on_preamble_failure.is_some(),
        "failure callback registration should leave the failure hook installed"
    );
}

#[rstest]
fn repeated_typed_registration_replaces_the_decoder_handler_pair(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) {
    let first = WireframeServer::new(factory)
        .with_preamble::<TestPreamble>()
        .with_preamble_decoder(rejecting_decoder("first"), typed_failure_handler);
    let first_pair = Arc::clone(
        first
            .preamble_strategy
            .as_ref()
            .expect("first pair missing"),
    );

    let second = first.with_preamble_decoder(rejecting_decoder("second"), typed_failure_handler);
    let second_pair = second
        .preamble_strategy
        .as_ref()
        .expect("replacement pair missing");
    assert!(
        !Arc::ptr_eq(&first_pair, second_pair),
        "repeated typed registration should replace the entire strategy pair"
    );
}

#[rstest]
fn with_preamble_clears_handlers_and_keeps_timeout(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) {
    let timeout = Duration::from_millis(23);
    let configured = WireframeServer::new(factory)
        .with_preamble::<TestPreamble>()
        .preamble_timeout(timeout)
        .on_preamble_decode_success(|_preamble: &TestPreamble, _stream| Box::pin(async { Ok(()) }))
        .on_preamble_decode_failure(|_error, _stream| Box::pin(async { Ok::<(), io::Error>(()) }))
        .with_preamble_decoder(rejecting_decoder("typed"), typed_failure_handler);

    let cleared = configured.with_preamble::<TestPreamble>();
    assert!(
        cleared.preamble_strategy.is_none(),
        "with_preamble should clear the typed decoder strategy"
    );
    assert!(
        cleared.on_preamble_success.is_none(),
        "with_preamble should clear the legacy success callback"
    );
    assert!(
        cleared.on_preamble_failure.is_none(),
        "with_preamble should clear the legacy failure callback"
    );
    assert_eq!(
        cleared.preamble_timeout,
        Some(timeout),
        "with_preamble should preserve the configured timeout"
    );
}

#[rstest]
#[tokio::test]
async fn typed_strategy_survives_binding_and_registration_after_binding_works(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) -> io::Result<()> {
    let configured = WireframeServer::new(factory)
        .with_preamble::<TestPreamble>()
        .with_preamble_decoder(rejecting_decoder("before bind"), typed_failure_handler);
    let before_bind = Arc::clone(
        configured
            .preamble_strategy
            .as_ref()
            .expect("configured pair missing"),
    );

    let bound = configured
        .bind_existing_listener(StdTcpListener::bind("127.0.0.1:0")?)
        .expect("bind typed server");
    let after_bind = bound
        .preamble_strategy
        .as_ref()
        .expect("bound pair missing");
    assert!(
        Arc::ptr_eq(&before_bind, after_bind),
        "binding should retain the configured typed strategy"
    );

    let registered_after_bind =
        bound.with_preamble_decoder(rejecting_decoder("after bind"), typed_failure_handler);
    assert!(
        registered_after_bind.preamble_strategy.is_some(),
        "typed strategy registration should work after binding"
    );
    assert!(
        !Arc::ptr_eq(
            &before_bind,
            registered_after_bind
                .preamble_strategy
                .as_ref()
                .expect("replacement pair missing"),
        ),
        "post-bind registration should replace the previous strategy pair"
    );
    Ok(())
}

/// Bincode preamble without `Default` or `Clone` implementations.
#[derive(Decode)]
struct NonDefaultNonClonePreamble;

#[rstest]
fn preamble_hooks_default_and_clone_need_no_preamble_traits(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) {
    let _server = WireframeServer::new(factory).with_preamble::<NonDefaultNonClonePreamble>();
    let hooks = PreambleHooks::<NonDefaultNonClonePreamble>::default();
    let cloned = hooks.clone();

    assert!(
        cloned.on_success.is_none(),
        "default hooks should omit success callbacks"
    );
    assert!(
        cloned.on_failure.is_none(),
        "default hooks should omit failure callbacks"
    );
    assert!(
        cloned.strategy.is_none(),
        "default hooks should omit the typed strategy"
    );
    assert!(
        cloned.timeout.is_none(),
        "default hooks should omit the read timeout"
    );
}
