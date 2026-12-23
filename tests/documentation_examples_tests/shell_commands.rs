//! Contracts for documented shell commands.
//!
//! A shell fence cannot run as a doctest, so these tests check each documented
//! command against the manifest, and run the example pair the README promises
//! the way a reader would: the server first, then the client against it.

use rstest::rstest;

use super::{load_documented_examples, parsed_manifest};

/// Setup commands that have nothing in this repository to check them against,
/// other than the clone URL, which must name this project.
const RECOGNIZED_COMMANDS: &[&str] = &[
    "cargo new hello-wireframe",
    "cd hello-wireframe",
    "cargo run",
    "git clone https://github.com/leynos/wireframe.git",
    "cd wireframe",
];

/// Validate the example name and required features against the manifest.
fn check_example_command(line: &str, manifest: &toml::Table) -> Result<(), String> {
    let Some(name) = line
        .strip_prefix("cargo run --example ")
        .and_then(|rest| rest.strip_suffix(" --features examples"))
    else {
        return Err(format!("should use `--features examples`: {line}"));
    };
    let Some(declared) = manifest
        .get("example")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .find(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(name))
    else {
        return Err(format!("names undeclared example '{name}'"));
    };
    let required: Vec<_> = declared
        .get("required-features")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .collect();
    if required != ["examples"] {
        return Err(format!(
            "example '{name}' has different required features in Cargo.toml"
        ));
    }
    Ok(())
}

/// Validate a documented shell command against the recognized forms.
fn check_command(line: &str, manifest: &toml::Table) -> Result<(), String> {
    if line.starts_with("cargo run --example") {
        return check_example_command(line, manifest);
    }
    if !RECOGNIZED_COMMANDS.contains(&line) {
        return Err(format!("uses unrecognized command `{line}`"));
    }
    Ok(())
}

/// Every documented command is one this suite understands.
///
/// An unrecognized command fails here, so adding one forces a decision about
/// how it is validated rather than letting it go unchecked.
#[test]
fn documented_commands_are_recognized_and_match_the_repository() {
    let manifest = parsed_manifest();
    let examples = load_documented_examples();
    for example in examples.iter().filter(|example| example.language == "bash") {
        for line in example.source.lines() {
            check_command(line, &manifest)
                .unwrap_or_else(|reason| panic!("{} {reason}", example.id));
        }
    }
}

/// Invalid commands must fail through the same validator the real documents use.
#[rstest]
#[case::unrecognized("cargo publish", "uses unrecognized command `cargo publish`")]
#[case::unenabled_example(
    "cargo run --example echo",
    "should use `--features examples`: cargo run --example echo"
)]
#[case::undeclared_example(
    "cargo run --example missing --features examples",
    "names undeclared example 'missing'"
)]
#[case::feature_mismatch(
    "cargo run --example metrics_echo --features examples",
    "example 'metrics_echo' has different required features in Cargo.toml"
)]
fn invalid_documented_commands_are_rejected(#[case] line: &str, #[case] reason: &str) {
    let manifest = toml::from_str(
        r#"
[[example]]
name = "echo"
required-features = ["examples"]

[[example]]
name = "metrics_echo"
required-features = ["examples", "metrics"]
"#,
    )
    .expect("the fixture manifest should parse");
    assert_eq!(check_command(line, &manifest), Err(reason.to_owned()));
}

#[cfg(feature = "examples")]
#[path = "shell_end_to_end.rs"]
mod end_to_end;
