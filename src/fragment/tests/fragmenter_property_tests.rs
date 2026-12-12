//! Property tests for outbound fragment batches.
//!
//! The example-based cases live in `fragmenter_tests`; these properties hold
//! the same frame-sequence invariant across every payload length and fragment
//! size in a bounded range.

use std::num::NonZeroUsize;

use proptest::prelude::*;

use super::fragmenter_tests::concatenate_payloads;
use crate::fragment::{FragmentFrame, FragmentIndex, Fragmenter, MessageId};

proptest! {
    /// `into_fragments` and `IntoIterator` expose the same frame sequence, and
    /// that sequence reconstructs the payload.
    ///
    /// The fragmenter always yields at least one frame: an empty payload
    /// produces a single empty final frame rather than none.
    #[test]
    fn fragment_batch_into_fragments_matches_iteration(
        payload in prop::collection::vec(any::<u8>(), 0..=64),
        max_fragment_size in 1_usize..=8,
    ) {
        let fragmenter = Fragmenter::new(
            NonZeroUsize::new(max_fragment_size).expect("bounded fragment size is non-zero"),
        );
        let message_id = MessageId::new(700);
        let batch = fragmenter
            .fragment_with_id(message_id, payload.clone())
            .expect("bounded payload fragments");
        let iterated: Vec<FragmentFrame> = batch.clone().into_iter().collect();
        let fragments = batch.into_fragments();

        prop_assert_eq!(
            fragments.len(),
            payload.len().div_ceil(max_fragment_size).max(1),
            "into_fragments must return one frame per payload chunk"
        );
        prop_assert_eq!(
            &fragments,
            &iterated,
            "into_fragments must match the batch's IntoIterator output"
        );
        for (position, fragment) in fragments.iter().enumerate() {
            prop_assert_eq!(
                fragment.header().fragment_index(),
                FragmentIndex::new(u32::try_from(position).expect("frame position fits in u32")),
                "fragment indices must ascend from zero"
            );
            prop_assert_eq!(
                fragment.header().is_last_fragment(),
                position + 1 == fragments.len(),
                "only the final fragment should carry the last-fragment flag"
            );
        }
        prop_assert_eq!(
            concatenate_payloads(&fragments),
            payload,
            "concatenating fragment payloads must reconstruct the message"
        );
    }
}
