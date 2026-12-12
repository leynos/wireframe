//! Final send of a reserved non-blocking push.
//!
//! `try_push` reserves lane capacity before it may send, so the last thing it
//! does is recheck that the connection still accepts pushes and hand the frame
//! to the lane. That check and the send must be atomic with a close-time seal:
//! otherwise a producer can report success for a frame the drain has already
//! snapshotted, and nothing will write it.

use tokio::sync::mpsc;

use super::{
    super::{FrameLike, PushError},
    PushHandle,
};

impl<F: FrameLike> PushHandle<F> {
    /// Send a frame whose lane capacity is already reserved.
    ///
    /// The final closure check and the send are atomic with the drain's seal,
    /// so a frame this call accepts is one the drain can still write. The
    /// closed state is rechecked here because the receiver may close, or the
    /// close control may start refusing pushes, while the producer waits for
    /// capacity.
    ///
    /// # Errors
    ///
    /// Returns [`PushError::Closed`] when the lane is closed or the close
    /// control refuses new pushes; the reservation is released and the frame
    /// is not counted.
    pub(super) fn send_reserved(
        &self,
        permit: mpsc::Permit<'_, F>,
        tx: &mpsc::Sender<F>,
        frame: F,
    ) -> Result<(), PushError> {
        let _seal = super::super::seal::enter(&self.0.seal);
        // Test-only synchronization point inside the gate.
        #[cfg(test)]
        self.run_test_hook("try_in_gate");
        if tx.is_closed()
            || self
                .0
                .close
                .refuses_new_pushes_at(tokio::time::Instant::now())
        {
            return Err(PushError::Closed);
        }
        // Counted before the send for the same reason the awaited path is: the
        // consumer may take the frame immediately.
        self.0.close.frame_queued();
        permit.send(frame);
        Ok(())
    }
}
