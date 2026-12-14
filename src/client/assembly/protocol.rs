//! Protocol message-assembly stage of the client assembly layer.
//!
//! The stage mirrors the server's buffered assembly path: the assembler parses
//! only a per-frame header, the first frame splits protocol metadata from body
//! bytes, and continuations append body bytes in validated order. A completed
//! message becomes an envelope whose payload is the metadata followed by the
//! body, exactly as the server builds it.

use std::{io, time::Instant};

use super::{ClientAssembly, ClientError};
use crate::{
    app::{Envelope, Packet},
    correlation::CorrelatableFrame,
    message_assembler::{
        AssembledMessage,
        ContinuationFrameHeader,
        EnvelopeRouting,
        FirstFrameHeader,
        FirstFrameInput,
        FrameHeader,
        MessageAssemblyState,
    },
};

/// Borrowed state needed to admit one frame.
struct Admission<'a> {
    /// Connection-local assembly state.
    state: &'a mut MessageAssemblyState,
    /// Clock reading shared by every admission during one frame.
    now: Instant,
}

impl<S> ClientAssembly<S> {
    /// Feed one envelope through protocol-level message assembly.
    ///
    /// Returns the completed logical envelope when the frame finishes a
    /// message, or `Ok(None)` while more frames are needed.
    pub(super) fn absorb_protocol(
        &mut self,
        envelope: Envelope,
        now: Instant,
    ) -> Result<Option<Envelope>, ClientError> {
        let (Some(assembler), Some(state)) =
            (self.assembler.as_ref(), self.assembly_state.as_mut())
        else {
            return Ok(Some(envelope));
        };

        let parsed = assembler
            .parse_frame_header(envelope.payload_bytes())
            .map_err(|err| ClientError::decode(Box::new(err)))?;
        let Some(frame_bytes) = envelope.payload_bytes().get(parsed.header_len()..) else {
            return Err(malformed("message assembly header length exceeds payload"));
        };
        let routing = EnvelopeRouting {
            envelope_id: envelope.id().into(),
            correlation_id: envelope.correlation_id().map(Into::into),
        };
        let mut admission = Admission { state, now };
        let completed = match parsed.into_header() {
            FrameHeader::First(header) => {
                accept_first(&mut admission, &header, frame_bytes, routing)?
            }
            FrameHeader::Continuation(header) => {
                accept_continuation(&mut admission, &header, frame_bytes)?
            }
        };
        Ok(completed.map(|message| envelope_from_assembled(&message)))
    }
}

/// Validate and admit a first frame.
fn accept_first(
    admission: &mut Admission<'_>,
    header: &FirstFrameHeader,
    frame_bytes: &[u8],
    routing: EnvelopeRouting,
) -> Result<Option<AssembledMessage>, ClientError> {
    let expected = header
        .metadata_len
        .checked_add(header.body_len)
        .ok_or_else(|| malformed("message assembly first-frame declared length overflow"))?;
    if frame_bytes.len() != expected {
        return Err(malformed(format!(
            "message assembly first-frame length mismatch: expected {expected}, got {}",
            frame_bytes.len()
        )));
    }
    let (metadata, body) = frame_bytes
        .split_at_checked(header.metadata_len)
        .ok_or_else(|| malformed("message assembly first-frame metadata split failed"))?;
    let input =
        FirstFrameInput::new(header, routing, metadata.to_vec(), body).map_err(malformed)?;
    admission
        .state
        .accept_first_frame_at(input, admission.now)
        .map_err(ClientError::MessageAssembly)
}

/// Validate and admit a continuation frame.
fn accept_continuation(
    admission: &mut Admission<'_>,
    header: &ContinuationFrameHeader,
    frame_bytes: &[u8],
) -> Result<Option<AssembledMessage>, ClientError> {
    if frame_bytes.len() != header.body_len {
        return Err(malformed(format!(
            "message assembly continuation length mismatch: expected {}, got {}",
            header.body_len,
            frame_bytes.len()
        )));
    }
    admission
        .state
        .accept_continuation_frame_at(header, frame_bytes, admission.now)
        .map_err(ClientError::MessageAssembly)
}

/// Rebuild the logical envelope from a completed assembly.
fn envelope_from_assembled(assembled: &AssembledMessage) -> Envelope {
    let routing = assembled.routing();
    let metadata = assembled.metadata();
    let body = assembled.body();
    let mut payload = Vec::with_capacity(metadata.len().saturating_add(body.len()));
    payload.extend_from_slice(metadata);
    payload.extend_from_slice(body);
    Envelope::new(
        routing.envelope_id.into(),
        routing.correlation_id.map(Into::into),
        payload,
    )
}

/// Build a protocol decode error for malformed assembly frames.
fn malformed(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> ClientError {
    ClientError::decode(Box::new(io::Error::new(io::ErrorKind::InvalidData, error)))
}
