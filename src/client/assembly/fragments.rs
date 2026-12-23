//! Transport-fragment stage of the client assembly layer.
//!
//! Inbound frames are decoded into envelopes before this stage runs. A frame
//! whose envelope payload carries the `FRAG` marker is handed to the
//! connection's [`Reassembler`](crate::fragment::Reassembler); an unmarked
//! frame passes through untouched so the caller receives its original bytes.

use std::time::Instant;

use super::{ClientAssembly, ClientError};
use crate::{
    app::{Envelope, Packet},
    correlation::CorrelatableFrame,
    fragment::{FragmentAdapterError, decode_fragment_payload},
};

/// Result of the fragment stage for one envelope.
pub(super) enum FragmentStage {
    /// The frame carried no fragment marker and passed through unchanged.
    Passthrough(Envelope),
    /// The frame completed a transport-level reassembly.
    Reassembled(Envelope),
}

impl FragmentStage {
    /// Return the envelope to hand to the protocol stage.
    #[must_use]
    pub(super) fn into_envelope(self) -> Envelope {
        match self {
            Self::Passthrough(envelope) | Self::Reassembled(envelope) => envelope,
        }
    }
}

impl<S> ClientAssembly<S> {
    /// Feed one envelope through transport-fragment reassembly.
    ///
    /// Returns `Ok(None)` while more fragments are needed.
    pub(super) fn absorb_fragments(
        &mut self,
        envelope: Envelope,
        now: Instant,
    ) -> Result<Option<FragmentStage>, ClientError> {
        let Some(reassembler) = self.reassembler.as_mut() else {
            return Ok(Some(FragmentStage::Passthrough(envelope)));
        };

        match decode_fragment_payload(envelope.payload_bytes()) {
            Ok(None) => Ok(Some(FragmentStage::Passthrough(envelope))),
            Ok(Some((header, fragment))) => {
                let completed = reassembler.push_at(header, fragment, now).map_err(|err| {
                    ClientError::FragmentReassembly(Box::new(FragmentAdapterError::Reassembly(err)))
                })?;
                Ok(completed.map(|message| {
                    let rebuilt = Envelope::new(
                        envelope.id(),
                        envelope.correlation_id(),
                        message.into_payload(),
                    );
                    FragmentStage::Reassembled(rebuilt)
                }))
            }
            Err(err) => Err(ClientError::FragmentReassembly(Box::new(
                FragmentAdapterError::Decode(err),
            ))),
        }
    }
}
