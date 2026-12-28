//! Preserve signal errors across the server's unit-valued shutdown future.

use std::io;

/// Store the listener result so the caller can report it after the server drains.
pub(super) async fn record_signal(
    signal: impl Future<Output = io::Result<()>>,
    outcome: &mut io::Result<()>,
) {
    *outcome = signal.await;
}

#[cfg(test)]
mod tests {
    //! Check the error reported after the shutdown future completes.

    use std::{future::ready, io};

    #[tokio::test]
    async fn signal_registration_failure_survives_shutdown() {
        let mut outcome = Ok(());
        let failure = io::Error::from(io::ErrorKind::PermissionDenied);
        super::record_signal(ready(Err(failure)), &mut outcome).await;
        assert_eq!(
            outcome.expect_err("registration failed").kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
