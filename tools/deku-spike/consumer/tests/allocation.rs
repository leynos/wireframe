//! Run the allocation witnesses outside the multi-threaded test harness.

use std::process::Command;

#[test]
fn allocation_and_identity_witnesses_hold_in_a_fresh_process() {
    // The global allocator would also count unrelated harness activity.
    let output = Command::new(env!("CARGO_BIN_EXE_peer-probe"))
        .env_clear()
        .output()
        .expect("start the Cargo-built peer probe");
    assert!(
        output.status.success(),
        "allocation probe exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
