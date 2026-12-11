//! Compile-time trait-bound and public-default tests.

#![cfg(not(coverage))]
#![forbid(unsafe_code)]

use std::{error::Error, io, process::Command};

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};

/// The verdict a compile-time fixture must produce.
#[derive(Clone, Copy)]
enum Verdict {
    /// The fixture must compile.
    Pass,
    /// The fixture must fail, with the diagnostics in its snapshot.
    CompileFail,
}

/// Fixtures every build checks, in the order trybuild runs them.
///
/// Feature-gated fixtures are registered by the test itself, because a
/// `const` cannot observe this build's features.
const FIXTURES: &[(&str, Verdict)] = &[
    ("tests/ui/server_from_app.rs", Verdict::Pass),
    ("tests/ui/server_factory_forms.rs", Verdict::Pass),
    (
        "tests/ui/wireframe_result_default_no_protocol.rs",
        Verdict::Pass,
    ),
    ("tests/ui/client_const_api.rs", Verdict::Pass),
    ("tests/ui/client_request_hook_forms.rs", Verdict::Pass),
    (
        "tests/ui/client_request_hook_state_type_mismatch.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/client_multiplex_api.rs", Verdict::Pass),
    ("tests/ui/codec_shared_const_api.rs", Verdict::Pass),
    ("tests/ui/const_config_docs_example.rs", Verdict::Pass),
    ("tests/ui/fragment_const_api.rs", Verdict::Pass),
    ("tests/ui/streaming_route_const_api.rs", Verdict::Pass),
    (
        "tests/ui/streaming_route_rejects_non_send_handler.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/app_const_api.rs", Verdict::Pass),
    ("tests/ui/close_const_api.rs", Verdict::Pass),
    (
        "tests/ui/response_exhaustive_match.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/close_outcome_exhaustive_match.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/close_request_exhaustive_match.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/close_error_exhaustive_match.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/app_recovery_hook.rs", Verdict::Pass),
    ("tests/ui/app_response_sends_const_api.rs", Verdict::Pass),
    ("tests/ui/server_const_api.rs", Verdict::Pass),
    (
        "tests/ui/server_rejects_non_send_factory.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/wireframe_result_default_rejects_unit_protocol.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/prepared_app_rejects_route.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/removed_extractor_and_app_data.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/prepared_app_rejects_route_response.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/codec_without_default_serializer.rs",
        Verdict::Pass,
    ),
    (
        "tests/ui/prepared_app_owns_non_clone_serializer.rs",
        Verdict::Pass,
    ),
    (
        "tests/ui/prepared_app_borrows_message_assembler.rs",
        Verdict::Pass,
    ),
    (
        "tests/ui/prepared_app_rejects_borrowed_serializer.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/response_handler_borrows_request.rs",
        Verdict::Pass,
    ),
    ("tests/ui/fallback_borrows_request.rs", Verdict::Pass),
    ("tests/ui/connection_view_route.rs", Verdict::Pass),
    ("tests/ui/service_request_lifetime.rs", Verdict::Pass),
    (
        "tests/ui/connection_setup_return_requires_sync.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/connection_view_state_requires_send_sync.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/connection_view_cannot_escape_handler.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/from_fn_forwarding_rejected.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/from_fn_boxed_forwarding.rs", Verdict::Pass),
    (
        "tests/ui/prepared_app_rejects_fallback.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/typed_protocol_error.rs", Verdict::Pass),
    (
        "tests/ui/route_fallible_response_rejects_non_send_error.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/zero_test_budget.rs", Verdict::CompileFail),
    ("tests/ui/client_error_wildcard_match.rs", Verdict::Pass),
    (
        "tests/ui/client_error_pool_lifecycle_variants.rs",
        Verdict::Pass,
    ),
    (
        "tests/ui/client_error_exhaustive_match.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/client_preamble_legacy_handler.rs", Verdict::Pass),
    ("tests/ui/client_preamble_reply_handler.rs", Verdict::Pass),
    ("tests/ui/client_with_codec.rs", Verdict::Pass),
    (
        "tests/ui/client_for_stream_connect_with_pass.rs",
        Verdict::Pass,
    ),
    (
        "tests/ui/client_for_stream_connect_rejected.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/client_codec_setter_after_with_codec.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/client_codec_config_on_custom_codec.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/message_assembly_error_exhaustive_match.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/wireframe_testing_exports.rs", Verdict::Pass),
    (
        "tests/ui/connection_context_default_construction.rs",
        Verdict::Pass,
    ),
    (
        "tests/ui/connection_context_is_non_exhaustive.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/connection_context_preamble_requires_static.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/protocol_hooks_construction.rs", Verdict::Pass),
    ("tests/ui/server_shutdown_auto_traits.rs", Verdict::Pass),
    ("tests/ui/server_task_guard_join.rs", Verdict::Pass),
    (
        "tests/ui/server_task_guard_is_must_use.rs",
        Verdict::CompileFail,
    ),
    ("tests/ui/server_harness_exports.rs", Verdict::Pass),
    (
        "tests/ui/running_server_handle_is_must_use.rs",
        Verdict::CompileFail,
    ),
    (
        "tests/ui/shutdown_outcome_is_non_exhaustive.rs",
        Verdict::CompileFail,
    ),
];

/// Check public type contracts and reject a zero fixture budget at compile time.
#[test]
fn compile_tests() {
    let cases = trybuild::TestCases::new();
    for &(path, verdict) in FIXTURES {
        match verdict {
            Verdict::Pass => cases.pass(path),
            Verdict::CompileFail => cases.compile_fail(path),
        }
    }
    // Pooling needs a TCP stream the pool can dial, so `connect_pool` is
    // absent once a supplied stream is selected. Both fixtures only fail for
    // the intended reason when the feature is present.
    if cfg!(feature = "pool") {
        cases.compile_fail("tests/ui/client_for_stream_connect_pool_rejected.rs");
        cases.compile_fail("tests/ui/client_connect_pool_after_with_codec.rs");
    }
    // Trybuild forwards this build's features to the fixture, so the pool
    // accessors only exist here when `test-support` is enabled. `make test`
    // runs with `--all-features`, which is where this case gets its coverage.
    if cfg!(feature = "test-support") {
        cases.pass("tests/ui/client_pool_test_support_api.rs");
    }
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
