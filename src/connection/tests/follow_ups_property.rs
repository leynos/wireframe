//! Property coverage for generated follow-up sequences.
//!
//! Whatever sequence the generator produces, the reply is stamped with the
//! request identifier, each follow-up keeps the identifier and payload the
//! handler supplied (including an absent identifier), and the hook runs
//! exactly once at the end.

use proptest::prelude::*;

use super::{observed, run_response};
use crate::{app::Envelope, connection::ResponseOutcome, response::Response};

proptest! {
    /// Any generated follow-up sequence keeps its order, identifiers and
    /// payloads: the reply is stamped with the request id, each follow-up
    /// keeps the id and bytes the handler supplied (including an absent id),
    /// and the hook runs exactly once.
    #[test]
    fn generated_follow_ups_keep_their_order_identifiers_and_payloads(
        follow_ups in proptest::collection::vec(
            (any::<u8>(), proptest::option::of(0u64..1000)),
            0..=8,
        ),
    ) {
        let frames: Vec<Envelope> = follow_ups
            .iter()
            .map(|(payload, correlation_id)| Envelope::new(2, *correlation_id, vec![*payload]))
            .collect();
        let expected_frames: Vec<(u32, Option<u64>, Vec<u8>)> =
            std::iter::once((1u32, Some(7u64), vec![9u8]))
                .chain(follow_ups.iter().map(|(payload, correlation_id)| {
                    (2u32, *correlation_id, vec![*payload])
                }))
                .collect();
        let expected_refs: Vec<(u32, Option<u64>, &[u8])> = expected_frames
            .iter()
            .map(|(id, correlation_id, payload)| (*id, *correlation_id, payload.as_slice()))
            .collect();
        let response =
            Response::Single(Envelope::new(1, None, vec![9])).with_follow_ups(frames);

        let result = futures::executor::block_on(run_response(response, Some(7)));

        prop_assert_eq!(result.outcome, ResponseOutcome::Completed);
        prop_assert_eq!(result.events, observed(&expected_refs));
    }
}
