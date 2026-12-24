//! Discarding the server task's running state must be rejected.
#![deny(unused_must_use)]

use wireframe::test_helpers::ServerTaskGuard;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let guard = ServerTaskGuard::new(tokio::spawn(async {}));
    guard.is_running();
    let _outcome = guard.join().await;
}
