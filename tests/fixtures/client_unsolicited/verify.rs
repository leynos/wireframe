//! Verification helpers for the routed client BDD world.
//!
//! These methods read the observations recorded by the world's operations and
//! turn them into step results. They live in their own module to keep
//! `mod.rs` within the repository's module-size limit.

use wireframe::client::{ClientError, UnsolicitedSinkError};

use super::{ClientUnsolicitedWorld, TestError, TestResult};
use crate::fixtures::unsolicited_envelope::TestEnvelope;

impl ClientUnsolicitedWorld {
    /// Return the last routed call's reply payload byte.
    pub fn reply_payload(&self) -> TestResult<u8> {
        let reply = self
            .reply
            .as_ref()
            .ok_or_else(|| TestError::Msg("no routed reply was recorded".into()))?;
        payload_byte(reply)
    }

    /// Report whether a sink frame carried `payload`.
    pub fn sink_contains(&self, payload: u8) -> bool {
        self.sink_observed
            .iter()
            .any(|frame| frame.payload == vec![payload])
    }

    /// Return every reply payload the stream yielded, in order.
    pub fn stream_payloads(&self) -> TestResult<Vec<u8>> {
        self.stream_frames.iter().map(payload_byte).collect()
    }

    /// Return the sink frame count observed after one stream reply frame.
    pub fn sink_count_after(&self, index: usize) -> TestResult<usize> {
        self.sink_counts_after_frames
            .get(index)
            .copied()
            .ok_or_else(|| TestError::Msg(format!("missing sink observation {index}")))
    }

    /// Report whether the routed stream ended through its terminator.
    pub const fn stream_terminated(&self) -> bool { self.stream_terminated }

    /// Recover the retained packet, if any.
    pub fn take_rejected(&mut self) -> Option<TestEnvelope> {
        self.router.as_mut()?.take_rejected()
    }

    /// Return the retained packet's payload byte.
    pub fn take_rejected_payload(&mut self) -> TestResult<u8> {
        let rejected = self
            .take_rejected()
            .ok_or_else(|| TestError::Msg("no rejected frame was retained".into()))?;
        payload_byte(&rejected)
    }

    /// Return the last error, failing when no error was recorded.
    pub fn last_error(&self) -> TestResult<&ClientError> {
        self.last_error
            .as_ref()
            .ok_or_else(|| TestError::Msg("no routed error was recorded".into()))
    }

    /// Assert the recorded error is one of the sink failures.
    pub fn require_sink_error(
        &self,
        matches: impl Fn(&UnsolicitedSinkError) -> bool,
    ) -> TestResult {
        match self.last_error()? {
            ClientError::UnsolicitedSink(error) if matches(error) => Ok(()),
            other => Err(TestError::Msg(format!(
                "expected an unsolicited sink error, got {other:?}"
            ))),
        }
    }
}

/// Return the single payload byte a step assertion names.
fn payload_byte(frame: &TestEnvelope) -> TestResult<u8> {
    match frame.payload.as_slice() {
        [byte] => Ok(*byte),
        other => Err(TestError::Msg(format!(
            "expected a one-byte payload, got {other:?}"
        ))),
    }
}
