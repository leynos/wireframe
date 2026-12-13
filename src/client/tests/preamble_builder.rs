//! Builder coverage for the client preamble deadline.
//!
//! These tests read the crate-private builder fields directly so they can pin
//! the default, the order independence, and the type-changing reconstructions
//! that a public behavioural test cannot observe on its own.

use std::time::Duration;

use futures::FutureExt;

use super::helpers::TestResult;
use crate::{
    client::{ClientCodecConfig, WireframeClientBuilder},
    preamble::DEFAULT_PREAMBLE_TIMEOUT,
};

#[test]
fn builder_starts_with_the_shared_default_deadline() {
    let builder = WireframeClientBuilder::new();

    assert_eq!(
        builder.preamble_timeout,
        Some(DEFAULT_PREAMBLE_TIMEOUT),
        "a new builder must bound the preamble exchange by default"
    );
}

#[test]
fn deadline_set_before_the_preamble_survives_the_type_change() {
    let deadline = Duration::from_secs(3);
    let builder = WireframeClientBuilder::new()
        .preamble_timeout(deadline)
        .with_preamble(7_u8);

    assert_eq!(
        builder.preamble_timeout,
        Some(deadline),
        "with_preamble must not discard a deadline set before it"
    );
}

#[test]
fn deadline_set_after_the_preamble_is_stored() {
    let deadline = Duration::from_secs(3);
    let builder = WireframeClientBuilder::new()
        .with_preamble(7_u8)
        .preamble_timeout(deadline);

    assert_eq!(
        builder.preamble_timeout,
        Some(deadline),
        "preamble_timeout must apply even when a preamble is already configured"
    );
}

#[test]
fn repeated_preambles_keep_the_deadline_and_clear_handlers() {
    let deadline = Duration::from_secs(3);
    let builder = WireframeClientBuilder::new()
        .preamble_timeout(deadline)
        .with_preamble(1_u8)
        .on_preamble_success(|_, _| async { Ok(Vec::new()) }.boxed())
        .on_preamble_failure(|_, _| async { Ok(()) }.boxed())
        .with_preamble(2_u16);

    assert_eq!(
        builder.preamble_timeout,
        Some(deadline),
        "a repeated preamble must keep the independent deadline"
    );
    let config = builder
        .preamble_config
        .as_ref()
        .expect("the second preamble must be configured");
    assert!(
        config.on_reply.is_none(),
        "a repeated preamble must not keep a handler bound to the old type"
    );
    assert!(
        config.on_failure.is_none(),
        "a repeated preamble must not keep a failure handler from the old exchange"
    );
}

#[test]
fn disabling_removes_the_default_deadline() {
    let builder = WireframeClientBuilder::new().disable_preamble_timeout();

    assert_eq!(
        builder.preamble_timeout, None,
        "disable_preamble_timeout must remove the default bound"
    );
}

#[test]
fn the_last_deadline_setter_wins() {
    let deadline = Duration::from_secs(2);
    let reenabled = WireframeClientBuilder::new()
        .disable_preamble_timeout()
        .preamble_timeout(deadline);
    assert_eq!(
        reenabled.preamble_timeout,
        Some(deadline),
        "a deadline set after the opt-out must re-enable the bound"
    );

    let disabled = WireframeClientBuilder::new()
        .preamble_timeout(deadline)
        .disable_preamble_timeout();
    assert_eq!(
        disabled.preamble_timeout, None,
        "an opt-out after a deadline must remove the bound"
    );
}

#[test]
fn sub_millisecond_deadlines_clamp_to_one_millisecond() {
    let builder = WireframeClientBuilder::new().preamble_timeout(Duration::ZERO);

    assert_eq!(
        builder.preamble_timeout,
        Some(Duration::from_millis(1)),
        "a zero deadline must clamp instead of expiring immediately"
    );
}

#[test]
fn deadline_survives_every_type_changing_builder_method() {
    let deadline = Duration::from_secs(4);
    let builder = WireframeClientBuilder::new()
        .preamble_timeout(deadline)
        .with_preamble(9_u8)
        .on_connection_setup(|| async { 5_u32 })
        .with_codec(ClientCodecConfig::default());

    assert_eq!(
        builder.preamble_timeout,
        Some(deadline),
        "serializer, preamble, state and codec changes must all preserve the deadline"
    );
}

#[test]
fn recipe_clone_preserves_the_deadline() -> TestResult {
    let deadline = Duration::from_secs(5);
    let builder = WireframeClientBuilder::new()
        .preamble_timeout(deadline)
        .with_preamble(3_u8);
    let parts = builder.into_parts();
    let cloned = parts.clone();

    if parts.preamble_timeout != Some(deadline) {
        return Err("into_parts must carry the deadline into the recipe".into());
    }
    if cloned.preamble_timeout != Some(deadline) {
        return Err("a pooled reconnect recipe must preserve the deadline".into());
    }
    Ok(())
}
