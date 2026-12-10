//! Unit tests for the parked-message queue bounds.

use std::collections::VecDeque;

use bytes::Bytes;
use proptest::prelude::*;

use super::{MAX_PARKED_MESSAGES, ParkedMessage, ParkedQueue, park, parked_bytes};
use crate::{app::Envelope, request::RequestParts};

#[cfg(test)]
#[path = "stream_parked_delivery_tests.rs"]
mod delivery_tests;

/// Message identifier the pre-filled delivery tests report under.
const PARKED_MESSAGE_ID: u32 = 10;

/// An empty payload is the case the byte-based memory budget cannot see.
fn empty_envelope() -> ParkedMessage { ParkedMessage::Envelope(Envelope::new(9, None, Vec::new())) }

#[test]
fn park_refuses_to_grow_past_the_cap() {
    let mut parked = ParkedQueue::new();
    for _ in 0..MAX_PARKED_MESSAGES {
        assert!(
            park(&mut parked, empty_envelope()).is_ok(),
            "every message below the cap should be parked"
        );
    }
    assert_eq!(parked.len(), MAX_PARKED_MESSAGES);

    let error = park(&mut parked, empty_envelope())
        .expect_err("a full queue should refuse another message");

    assert_eq!(
        error.kind(),
        std::io::ErrorKind::InvalidData,
        "the refusal should end the connection as invalid peer input"
    );
    assert_eq!(
        parked.len(),
        MAX_PARKED_MESSAGES,
        "a refused message should not be queued"
    );
}

#[test]
fn park_accepts_a_message_once_the_queue_drains() {
    let mut parked = ParkedQueue::new();
    for _ in 0..MAX_PARKED_MESSAGES {
        assert!(park(&mut parked, empty_envelope()).is_ok());
    }
    assert!(
        parked.pop_front().is_some(),
        "the queue should have an entry"
    );

    assert!(
        park(&mut parked, empty_envelope()).is_ok(),
        "draining one message should free a place for the next"
    );
}

/// The message shape one generated park operation offers.
#[derive(Clone, Copy, Debug)]
enum ParkedShape {
    /// A buffered message with a payload of this many bytes.
    Envelope(usize),
    /// A pre-filled streaming body with this much metadata and body.
    Stream {
        /// Routing metadata bytes the message retains.
        metadata: usize,
        /// Assembled body bytes the message retains.
        body: usize,
    },
}

impl ParkedShape {
    /// Return the bytes this shape contributes to the queue.
    const fn contribution(self) -> usize {
        match self {
            Self::Envelope(payload) => payload,
            Self::Stream { metadata, body } => metadata.saturating_add(body),
        }
    }

    /// Build the message this shape describes.
    fn message(self) -> ParkedMessage {
        match self {
            Self::Envelope(payload) => {
                ParkedMessage::Envelope(Envelope::new(9, None, vec![0; payload]))
            }
            Self::Stream { metadata, body } => ParkedMessage::Stream {
                parts: RequestParts::new(9, None, vec![0; metadata]),
                body: Bytes::from(vec![0; body]),
            },
        }
    }
}

/// One operation on the parked queue.
#[derive(Clone, Copy, Debug)]
enum Operation {
    /// Park a message of the given shape.
    Park(ParkedShape),
    /// Serve the message at the front.
    Drain,
}

/// Generate a history weighted towards parking, so the cap is reached often.
fn operation() -> impl Strategy<Value = Operation> {
    prop_oneof![
        4 => (0_usize..=64).prop_map(|payload| Operation::Park(ParkedShape::Envelope(payload))),
        4 => (0_usize..=16, 0_usize..=64).prop_map(|(metadata, body)| {
            Operation::Park(ParkedShape::Stream { metadata, body })
        }),
        2 => Just(Operation::Drain),
    ]
}

/// Return the bytes one parked message retains, computed independently.
fn retained(message: &ParkedMessage) -> usize {
    match message {
        ParkedMessage::Envelope(envelope) => envelope.payload.len(),
        ParkedMessage::Stream { parts, body } => parts.metadata().len() + body.len(),
    }
}

proptest! {
    /// The queue never exceeds its cap and its bytes match its entries.
    ///
    /// A refused message changes nothing, a served message releases exactly
    /// the bytes it retained, and the total always equals the sum over the
    /// entries still waiting — for buffered payloads and pre-filled bodies
    /// alike.
    #[test]
    fn parking_and_draining_conserve_the_queue(
        operations in prop::collection::vec(operation(), 1..80),
    ) {
        let mut parked = ParkedQueue::new();
        let mut model: VecDeque<usize> = VecDeque::new();
        for step in operations {
            match step {
                Operation::Park(shape) => {
                    let outcome = park(&mut parked, shape.message());
                    if model.len() < MAX_PARKED_MESSAGES {
                        prop_assert!(
                            outcome.is_ok(),
                            "a queue below the cap must accept the message"
                        );
                        model.push_back(shape.contribution());
                    } else {
                        prop_assert!(
                            outcome.is_err(),
                            "a full queue must refuse another message"
                        );
                    }
                }
                Operation::Drain => {
                    let expected = model.pop_front();
                    let drained = parked.pop_front().map(|message| retained(&message));
                    prop_assert_eq!(
                        drained,
                        expected,
                        "draining must release exactly the oldest message's bytes"
                    );
                }
            }
            prop_assert!(
                parked.len() <= MAX_PARKED_MESSAGES,
                "the queue must never exceed its cap"
            );
            prop_assert_eq!(parked.len(), model.len());
            prop_assert_eq!(
                parked_bytes(&parked),
                model.iter().copied().sum::<usize>(),
                "the retained total must equal the sum over the parked entries"
            );
        }
    }
}
