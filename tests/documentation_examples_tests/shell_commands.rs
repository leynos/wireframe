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
mod end_to_end {
    //! Runs the built example pair, so it needs the feature that builds them.
    //!
    //! The coverage run enables default features only, and compiler-driven
    //! suites stay out of it by policy, so `make test-documentation-contracts`
    //! runs this as its own bounded CI step.

    use std::{
        io::{self, Read, Write},
        net::{SocketAddr, TcpStream},
        path::PathBuf,
        process::{Child, Command, ExitStatus, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const ECHO_ADDRESS: &str = "127.0.0.1:7878";
    const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);
    const POLL_INTERVAL: Duration = Duration::from_millis(50);
    const STALLED_CLIENT_READY: &str = "stalled login fixture started\n";
    const STALLED_CLIENT_FINISHED: &str = "stalled login fixture finished";

    /// Kill and reap the child on drop, including when an assertion unwinds.
    struct RunningChild(Child);

    impl Drop for RunningChild {
        fn drop(&mut self) {
            // The child may already have exited, and either way cleanup is done.
            drop(self.0.kill());
            drop(self.0.wait());
        }
    }

    /// Directory holding Cargo's final build outputs.
    ///
    /// Test executables may sit in a separate build directory, and coverage tools
    /// override the target directory, so only Cargo can say where this is.
    fn target_directory() -> PathBuf {
        let output = Command::new(env!("CARGO"))
            .args(["metadata", "--format-version=1", "--no-deps"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("cargo metadata should run");
        assert!(output.status.success(), "cargo metadata should succeed");
        let metadata: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("cargo metadata should print JSON");
        metadata
            .get("target_directory")
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from)
            .expect("cargo metadata should report the target directory")
    }

    /// Path of an application built by the Make target before running this test.
    fn built_example(name: &str) -> PathBuf {
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        let path = target_directory().join(profile).join("examples").join(name);
        assert!(
            path.is_file(),
            "{} is missing; build examples with `--all-features` first",
            path.display()
        );
        path
    }

    /// Start a built example with a cleared environment.
    fn spawn_example(name: &str) -> Command {
        let mut command = Command::new(built_example(name));
        command
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn wait_until_listening(address: SocketAddr, server: &mut Child) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Some(status) = server.try_wait().expect("server status is readable") {
                panic!("echo server exited early with {status}");
            }
            if TcpStream::connect(address).is_ok() {
                return;
            }
            thread::sleep(POLL_INTERVAL);
        }
        panic!("echo server did not listen on {address} within 30 seconds");
    }

    /// Poll until the client exits or the deadline requires killing it.
    fn wait_for_client(mut client: RunningChild, deadline: Instant) -> Option<ExitStatus> {
        loop {
            if let Some(status) = client.0.try_wait().expect("client status is readable") {
                return Some(status);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            thread::sleep(remaining.min(POLL_INTERVAL));
        }
    }

    /// Drain one captured stream so a full pipe cannot stall the client.
    fn drain_client_output(mut stream: impl Read) -> Vec<u8> {
        let mut output = Vec::new();
        stream
            .read_to_end(&mut output)
            .expect("client output is readable");
        output
    }

    /// Capture both streams until the client exits or is killed on timeout.
    fn capture_client(
        mut client: RunningChild,
        deadline: Instant,
    ) -> (Option<ExitStatus>, Vec<u8>, Vec<u8>) {
        let stdout_pipe = client.0.stdout.take().expect("client stdout is piped");
        let stderr_pipe = client.0.stderr.take().expect("client stderr is piped");
        thread::scope(move |scope| {
            let guarded_client = client;
            let stdout_reader = scope.spawn(move || drain_client_output(stdout_pipe));
            let stderr_reader = scope.spawn(move || drain_client_output(stderr_pipe));
            // The wait owns the child, so it is reaped before the readers join.
            let status = wait_for_client(guarded_client, deadline);
            let stdout = stdout_reader
                .join()
                .expect("the stdout reader should complete");
            let stderr = stderr_reader
                .join()
                .expect("the stderr reader should complete");
            (status, stdout, stderr)
        })
    }

    /// Run only in the child selected by the timeout regression.
    #[test]
    #[ignore = "subprocess fixture for the client timeout regression"]
    fn stalled_client_fixture() -> io::Result<()> {
        let mut signal = io::stderr().lock();
        signal.write_all(STALLED_CLIENT_READY.as_bytes())?;
        signal.flush()?;
        // A finite stall leaves evidence if the parent fails to kill the child.
        thread::sleep(Duration::from_secs(3));
        signal.write_all(STALLED_CLIENT_FINISHED.as_bytes())?;
        signal.flush()
    }

    /// The timeout path must stop a running client before it finishes by itself.
    #[test]
    fn a_stalled_client_times_out_and_is_cleaned_up() {
        let test_binary = std::env::current_exe().expect("the test executable path is available");
        let mut client = RunningChild(
            Command::new(test_binary)
                .args([
                    "--ignored",
                    "--nocapture",
                    "--exact",
                    "shell_commands::end_to_end::stalled_client_fixture",
                ])
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("the stalled client fixture should start"),
        );
        // Start the deadline after the fixture has run, independent of spawn latency.
        let mut ready = [0; STALLED_CLIENT_READY.len()];
        client
            .0
            .stderr
            .as_mut()
            .expect("the fixture stderr is piped")
            .read_exact(&mut ready)
            .expect("the stalled fixture should announce readiness");
        assert_eq!(ready.as_slice(), STALLED_CLIENT_READY.as_bytes());

        let (exit_status, _, stderr_bytes) = capture_client(client, Instant::now() + POLL_INTERVAL);
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        assert!(exit_status.is_none(), "the stalled client should time out");
        assert!(
            !stderr.contains(STALLED_CLIENT_FINISHED),
            "the timed-out client should be killed before finishing its stall"
        );
    }

    /// The README's two-terminal walkthrough should succeed end to end.
    #[test]
    fn the_documented_login_succeeds_against_the_documented_echo_server() {
        let address: SocketAddr = ECHO_ADDRESS.parse().expect("the address is valid");
        let mut server = RunningChild(
            spawn_example("echo")
                .spawn()
                .expect("the echo example should start"),
        );
        wait_until_listening(address, &mut server.0);

        let deadline = Instant::now() + CLIENT_TIMEOUT;
        let client = RunningChild(
            spawn_example("client_echo_login")
                .env("RUST_LOG", "info")
                .spawn()
                .expect("the client example should start"),
        );
        let (exit_status, stdout_bytes, stderr_bytes) = capture_client(client, deadline);
        let (stdout, stderr) = (
            String::from_utf8_lossy(&stdout_bytes),
            String::from_utf8_lossy(&stderr_bytes),
        );
        let Some(status) = exit_status else {
            panic!(
                "client_echo_login did not finish against {address} within \
                 {CLIENT_TIMEOUT:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        };
        assert!(
            status.success(),
            "client_echo_login failed with {status}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.lines().any(
                |line| line.contains("decoded login acknowledgement") && line.contains("guest")
            ),
            "client_echo_login should decode the guest \
             acknowledgement\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}
