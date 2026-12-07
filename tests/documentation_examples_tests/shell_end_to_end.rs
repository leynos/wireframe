//! End-to-end contracts that launch the built example binaries.
//!
//! These run the real `echo` and `client_echo_login` executables, so the
//! suite needs the `examples` feature that builds them.

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use serial_test::serial;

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
#[serial(login_port)]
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
        stdout
            .lines()
            .any(|line| line.contains("decoded login acknowledgement") && line.contains("guest")),
        "client_echo_login should decode the guest \
         acknowledgement\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// Output captured from running the client against the hostile fixture.
struct HostileRun {
    /// Whether the client process exited successfully.
    status: ExitStatus,
    /// Captured standard output, holding the tracing events.
    stdout: String,
    /// Captured standard error, holding `main`'s error report.
    stderr: String,
}

impl HostileRun {
    /// Asserts the client rejected the acknowledgement with escaped output.
    fn assert_rejected(&self) {
        let (stdout, stderr) = (&self.stdout, &self.stderr);
        assert!(
            !self.status.success(),
            "the hostile acknowledgement must fail the \
             client\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            !stdout.contains('\r') && !stderr.contains('\r'),
            "the client must not emit a raw carriage return\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        // Strip styling so the event can be isolated by its message field.
        // Each line carrying the message must also carry every field: a raw
        // line feed in the payload would split it into incomplete fragments.
        let plain = strip_ansi(stdout);
        let events: Vec<&str> = plain
            .lines()
            .filter(|line| line.contains("login acknowledgement mismatch"))
            .collect();
        assert!(
            !events.is_empty(),
            "the rejection must be logged as an event\nstdout:\n{plain}"
        );
        for event in &events {
            assert!(
                event.contains(r#"sent="guest""#),
                "the event must carry the sent username\nstdout:\n{plain}"
            );
            assert!(
                event.contains(r#"received="a\r\n\"\\b""#),
                "the event must carry the escaped received username\nstdout:\n{plain}"
            );
            assert!(
                event.contains("correlation_id=Some("),
                "the event must keep the correlation ID\nstdout:\n{plain}"
            );
        }
        assert!(
            plain
                .lines()
                .all(|line| !line.contains("decoded login acknowledgement")),
            "a rejected acknowledgement must not be logged as accepted\nstdout:\n{plain}"
        );
        // `main` renders the error with Debug, so the report carries the
        // already-escaped message inside a quoted, escaped string literal.
        assert!(
            stderr.contains(r#"received \"a\\r\\n\\\"\\\\b\""#),
            "the failure must report the escaped received \
             username\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stderr.contains(r#"sent \"guest\""#),
            "the failure must report the escaped sent \
             username\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        // The hostile line breaks appear only as escape sequences.
        assert!(
            stderr.contains("\\\\r\\\\n"),
            "the failure report must escape the hostile line breaks\nstderr:\n{stderr}"
        );
    }
}

/// Removes ANSI colour escape sequences from `text`.
fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            // Consume the CSI parameters and the final command byte.
            chars.by_ref().any(|next| next.is_ascii_alphabetic());
        } else {
            plain.push(ch);
        }
    }
    plain
}

/// Starts the hostile fixture and waits until it is listening.
fn spawn_hostile_server() -> RunningChild {
    let test_binary = std::env::current_exe().expect("the test executable path is available");
    let mut server = RunningChild(
        Command::new(test_binary)
            .args([
                "--ignored",
                "--exact",
                "hostile_login_server::fixture_server",
            ])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the hostile login fixture should start"),
    );
    let mut ready = [0_u8; crate::hostile_login_server::HOSTILE_SERVER_READY.len()];
    server
        .0
        .stderr
        .as_mut()
        .expect("the fixture stderr is piped")
        .read_exact(&mut ready)
        .expect("the fixture should announce readiness");
    assert_eq!(
        ready.as_slice(),
        crate::hostile_login_server::HOSTILE_SERVER_READY,
        "the fixture should report that it is listening"
    );
    server
}

/// Runs the client against the hostile fixture and captures its output.
fn run_against_hostile_server() -> HostileRun {
    let deadline = Instant::now() + CLIENT_TIMEOUT;
    let client = RunningChild(
        spawn_example("client_echo_login")
            .env("RUST_LOG", "info")
            .spawn()
            .expect("the client example should start"),
    );
    let (exit_status, stdout_bytes, stderr_bytes) = capture_client(client, deadline);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&stdout_bytes).into_owned(),
        String::from_utf8_lossy(&stderr_bytes).into_owned(),
    );
    let Some(status) = exit_status else {
        panic!(
            "client_echo_login did not finish against the hostile fixture within \
             {CLIENT_TIMEOUT:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    };
    HostileRun {
        status,
        stdout,
        stderr,
    }
}

/// A hostile acknowledgement must be rejected without forging log lines.
///
/// The fixture answers the real binary with a username carrying CR, LF, a
/// double quote and a backslash. The client must fail, keep its output to
/// whole lines, and escape both usernames and the correlation ID.
#[test]
#[serial(login_port)]
fn a_hostile_acknowledgement_fails_with_escaped_diagnostics() {
    let _server = spawn_hostile_server();
    run_against_hostile_server().assert_rejected();
}
