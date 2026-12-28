//! Compile-time trait-bound and public-default tests.

#![cfg(not(coverage))]
#![forbid(unsafe_code)]

use std::{error::Error, io, process::Command};

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};

/// Register the server, client-runtime, and codec fixtures.
fn register_transport_fixtures(t: &trybuild::TestCases) {
    t.pass("tests/ui/server_from_app.rs");
    t.pass("tests/ui/server_factory_forms.rs");
    t.pass("tests/ui/wireframe_result_default_no_protocol.rs");
    t.pass("tests/ui/client_const_api.rs");
    t.pass("tests/ui/client_request_hook_forms.rs");
    t.compile_fail("tests/ui/client_request_hook_state_type_mismatch.rs");
    t.pass("tests/ui/client_multiplex_api.rs");
    t.pass("tests/ui/codec_shared_const_api.rs");
    t.pass("tests/ui/fixed_header_codec_aliases.rs");
}

/// Register the app, codec, route, and close fixtures.
fn register_app_fixtures(t: &trybuild::TestCases) {
    t.pass("tests/ui/const_config_docs_example.rs");
    t.pass("tests/ui/fragment_const_api.rs");
    t.pass("tests/ui/streaming_route_const_api.rs");
    t.compile_fail("tests/ui/streaming_route_rejects_non_send_handler.rs");
    t.pass("tests/ui/app_const_api.rs");
    t.pass("tests/ui/close_const_api.rs");
    t.compile_fail("tests/ui/response_exhaustive_match.rs");
    t.compile_fail("tests/ui/close_outcome_exhaustive_match.rs");
    t.compile_fail("tests/ui/close_request_exhaustive_match.rs");
    t.compile_fail("tests/ui/close_error_exhaustive_match.rs");
    t.pass("tests/ui/app_recovery_hook.rs");
    t.pass("tests/ui/app_response_sends_const_api.rs");
    t.pass("tests/ui/server_const_api.rs");
    t.compile_fail("tests/ui/server_rejects_non_send_factory.rs");
    t.compile_fail("tests/ui/wireframe_result_default_rejects_unit_protocol.rs");
    t.compile_fail("tests/ui/prepared_app_rejects_route.rs");
    t.compile_fail("tests/ui/removed_extractor_and_app_data.rs");
    t.compile_fail("tests/ui/prepared_app_rejects_route_response.rs");
    t.pass("tests/ui/codec_without_default_serializer.rs");
    t.pass("tests/ui/prepared_app_owns_non_clone_serializer.rs");
    t.pass("tests/ui/prepared_app_borrows_message_assembler.rs");
    t.compile_fail("tests/ui/prepared_app_rejects_borrowed_serializer.rs");
    t.pass("tests/ui/client_error_wildcard_match.rs");
    t.pass("tests/ui/client_error_pool_lifecycle_variants.rs");
    t.compile_fail("tests/ui/client_error_exhaustive_match.rs");
    t.compile_fail("tests/ui/unsolicited_sink_error_exhaustive_match.rs");
    t.compile_fail("tests/ui/inbound_class_exhaustive_match.rs");
    t.pass("tests/ui/client_preamble_legacy_handler.rs");
    t.pass("tests/ui/client_preamble_reply_handler.rs");
    t.pass("tests/ui/client_with_codec.rs");
    t.pass("tests/ui/client_for_stream_connect_with_pass.rs");
    t.compile_fail("tests/ui/client_for_stream_connect_rejected.rs");
    // Pooling needs a TCP stream the pool can dial, so `connect_pool` is
    // absent once a supplied stream is selected.
    #[cfg(feature = "pool")]
    t.compile_fail("tests/ui/client_for_stream_connect_pool_rejected.rs");
    t.compile_fail("tests/ui/client_codec_setter_after_with_codec.rs");
    t.compile_fail("tests/ui/client_codec_config_on_custom_codec.rs");
    t.compile_fail("tests/ui/message_assembly_error_exhaustive_match.rs");
    t.pass("tests/ui/wireframe_testing_exports.rs");
    t.pass("tests/ui/connection_context_default_construction.rs");
    t.compile_fail("tests/ui/connection_context_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/connection_context_preamble_requires_static.rs");
    t.pass("tests/ui/protocol_hooks_construction.rs");
    t.pass("tests/ui/server_shutdown_auto_traits.rs");
    t.pass("tests/ui/server_task_guard_join.rs");
    t.pass("tests/ui/join_outcome_is_handled.rs");
    t.compile_fail("tests/ui/server_task_guard_is_must_use.rs");
    t.compile_fail("tests/ui/join_outcome_is_must_use.rs");
    t.compile_fail("tests/ui/server_task_is_running_must_use.rs");
    t.pass("tests/ui/server_harness_exports.rs");
    t.compile_fail("tests/ui/running_server_handle_is_must_use.rs");
    t.compile_fail("tests/ui/shutdown_outcome_is_non_exhaustive.rs");
    // Trybuild forwards this build's features to the fixture, so the pool
    // accessors only exist here when `test-support` is enabled. `make test`
    // runs with `--all-features`, which is where this case gets its coverage.
    #[cfg(feature = "test-support")]
    t.pass("tests/ui/client_pool_test_support_api.rs");
    // The pooled client only exists with the `pool` feature. Without it the
    // fixture would fail for the wrong reason, so it runs where the method is
    // present and the codec bound is what rejects the call.
    #[cfg(feature = "pool")]
    t.compile_fail("tests/ui/client_connect_pool_after_with_codec.rs");
}

/// Register the connection-view, request-response, and hook fixtures.
fn register_connection_fixtures(t: &trybuild::TestCases) {
    t.pass("tests/ui/response_handler_borrows_request.rs");
    t.pass("tests/ui/response_follow_ups_construction.rs");
    t.compile_fail("tests/ui/response_follow_ups_exhaustive_match.rs");
    t.pass("tests/ui/fallback_borrows_request.rs");
    t.pass("tests/ui/connection_view_route.rs");
    t.pass("tests/ui/service_request_lifetime.rs");
    t.compile_fail("tests/ui/connection_setup_return_requires_sync.rs");
    t.compile_fail("tests/ui/connection_view_state_requires_send_sync.rs");
    t.compile_fail("tests/ui/connection_view_cannot_escape_handler.rs");
    t.compile_fail("tests/ui/from_fn_forwarding_rejected.rs");
    t.pass("tests/ui/from_fn_boxed_forwarding.rs");
    t.compile_fail("tests/ui/prepared_app_rejects_fallback.rs");
    t.pass("tests/ui/typed_protocol_error.rs");
    t.compile_fail("tests/ui/route_fallible_response_rejects_non_send_error.rs");
}

/// Register the inactivity deadline fixtures.
fn register_inactivity_fixtures(t: &trybuild::TestCases) {
    t.compile_fail("tests/ui/inactivity_decision_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/activity_rule_is_non_exhaustive.rs");
    t.pass("tests/ui/inactivity_const_api.rs");
}

/// Register the native adapter and three-parameter server fixtures.
fn register_native_adapter_fixtures(t: &trybuild::TestCases) {
    t.pass("tests/ui/server_type_has_three_parameters.rs");
    t.pass("tests/ui/native_adapter_needs_no_serializer.rs");
    // Reject both ticket forgery and cloning an Operation<()> with a copyable context.
    t.compile_fail("tests/ui/operation_ticket_is_not_an_integer.rs");
    t.pass("tests/ui/server_hosts_native_app.rs");
    t.compile_fail("tests/ui/server_application_is_sealed.rs");
    t.compile_fail("tests/ui/connection_service_is_sealed.rs");
    // Every new public `#[non_exhaustive]` type rejects an exhaustive
    // downstream match or construction; `NativeRequestContext` has private
    // fields, so its fixture pins the non-exhaustive error codes rather than
    // a plain privacy error. Each adapter vocabulary type keeps its own
    // single-error fixture because rustc may emit the `E0004` errors of
    // several functions in nondeterministic order.
    t.compile_fail("tests/ui/native_adapter_close_mode_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_adapter_disposition_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_adapter_abandon_cause_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_adapter_action_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_adapter_resource_kind_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_adapter_contract_error_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_adapter_session_error_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_adapter_config_error_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_adapter_decoded_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_request_context_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/native_request_context_literal.rs");
    t.compile_fail("tests/ui/hotline_frame_error_is_non_exhaustive.rs");
    t.compile_fail("tests/ui/modbus_frame_error_is_non_exhaustive.rs");
    // The public `#[must_use]` additions on the adapter and toy surfaces.
    t.compile_fail("tests/ui/native_limits_is_must_use.rs");
    t.compile_fail("tests/ui/native_app_builder_is_must_use.rs");
    t.compile_fail("tests/ui/operation_accessors_are_must_use.rs");
    t.compile_fail("tests/ui/modbus_toys_are_must_use.rs");
    t.compile_fail("tests/ui/hotline_toys_are_must_use.rs");
    // Test-support seams only exist when the feature is enabled; the workspace
    // dev-dependency enables it for this test binary.
    #[cfg(feature = "test-support")]
    {
        t.compile_fail("tests/ui/native_app_generation_source_is_must_use.rs");
    }
}

/// Register the typed and legacy preamble fixtures.
fn register_preamble_fixtures(t: &trybuild::TestCases) {
    t.pass("tests/ui/server_preamble_legacy_callbacks.rs");
    t.pass("tests/ui/server_preamble_typed_registration.rs");
    t.pass("tests/ui/preamble_rejection_wildcard_match.rs");
    t.compile_fail("tests/ui/preamble_rejection_exhaustive_match.rs");
}

/// Check public type contracts and reject a zero fixture budget at compile time.
///
/// The zero-budget fixture is driven here, beside the grouped registrations,
/// so this target's own body compiles a case under the fixture's budget.
#[test]
fn compile_tests() {
    let t = trybuild::TestCases::new();
    // The grouped helpers own the broad fixture lists; only the fixtures that
    // belong to this test's own contract are registered directly here.
    t.compile_fail("tests/ui/zero_test_budget.rs");
    t.pass("tests/ui/preamble_decode_step_wildcard_match.rs");
    t.compile_fail("tests/ui/preamble_decode_step_exhaustive_match.rs");
    register_transport_fixtures(&t);
    register_app_fixtures(&t);
    register_connection_fixtures(&t);
    register_inactivity_fixtures(&t);
    register_preamble_fixtures(&t);
    register_native_adapter_fixtures(&t);
}

/// Pin the v0.6 fallible scenario signature and strict missing-step validation.
#[test]
fn rstest_bdd_v06_contracts() -> Result<(), Box<dyn Error>> {
    stage_bdd_feature_files()?;
    let t = trybuild::TestCases::new();
    t.pass("tests/ui/rstest_bdd_v06/owned_fallible_fixture.rs");
    t.compile_fail("tests/ui/rstest_bdd_v06/strict_missing_step.rs");
    Ok(())
}

/// Stage feature inputs beneath the manifest directory created by trybuild.
fn stage_bdd_feature_files() -> Result<(), Box<dyn Error>> {
    // Cargo injects `CARGO` when it compiles this test, so capture it at
    // compile time instead of reading the process environment at run time.
    let target = trybuild_target_directory(option_env!("CARGO").unwrap_or("cargo"))?;
    let target_dir = Dir::open_ambient_dir(target, ambient_authority())?;
    let destination = Utf8PathBuf::from("tests/trybuild/wireframe/rstest_bdd_v06");
    target_dir.create_dir_all(&destination)?;
    let source = Dir::open_ambient_dir(
        Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/ui/rstest_bdd_v06"),
        ambient_authority(),
    )?;
    for name in ["owned_fallible.feature", "missing_step.feature"] {
        target_dir.write(destination.join(name), source.read(name)?)?;
    }
    Ok(())
}

/// Resolve the target root the same way trybuild does, including Cargo config.
fn trybuild_target_directory(cargo: &str) -> Result<Utf8PathBuf, Box<dyn Error>> {
    let output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version=1", "--locked"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "cargo metadata failed while locating the trybuild target: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
        .into());
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let target = metadata
        .get("target_directory")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| io::Error::other("cargo metadata omitted target_directory"))?;
    Ok(Utf8PathBuf::from(target))
}
