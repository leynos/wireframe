//! Property evidence for shared packet fragmentation.
//!
//! The deterministic pointer-sharing cases live in `shared_packet_tests`;
//! this module compares the production packet entry point against an
//! independent slice-`chunks` oracle across generated payloads, capacities and
//! correlations.

use std::num::NonZeroUsize;

use proptest::prelude::*;

use crate::{
    app::{Envelope, Packet},
    correlation::CorrelatableFrame,
    fragment::{Fragmenter, MessageId, decode_fragment_payload, fragment_packet},
};

/// Route identifier used by the generated packets.
const ROUTE: u32 = 7;

/// Independent chunk oracle for a payload split at `cap`.
///
/// Empty and in-cap payloads stay one packet, so this explicit branch keeps
/// `chunks` from yielding zero chunks for an empty payload.
fn oracle_chunks(payload: &[u8], cap: usize) -> Vec<&[u8]> {
    if payload.len() <= cap {
        vec![payload]
    } else {
        payload.chunks(cap).collect()
    }
}

/// Expected header and suffix for one first-call fragmented frame.
#[derive(Clone, Copy)]
struct FirstFrameExpectation<'a> {
    /// Zero-based fragment position.
    position: usize,
    /// Total number of fragments in the batch.
    total: usize,
    /// Oracle chunk for this fragment.
    chunk: &'a [u8],
    /// Correlation stamped on the packet.
    correlation: Option<u64>,
}

/// Check one fragmented first-call frame against its oracle chunk.
fn check_first_frame<'a>(
    frame: &'a Envelope,
    expectation: FirstFrameExpectation<'_>,
) -> Result<&'a [u8], TestCaseError> {
    let FirstFrameExpectation {
        position,
        total,
        chunk,
        correlation,
    } = expectation;
    prop_assert_eq!(frame.id(), ROUTE, "fragment must keep the route");
    prop_assert_eq!(
        frame.correlation_id(),
        correlation,
        "fragment must keep the correlation"
    );
    let Some((header, suffix)) =
        decode_fragment_payload(frame.payload_bytes()).expect("fragment payload decodes")
    else {
        return Err(TestCaseError::fail(
            "fragmented frame must carry a fragment header",
        ));
    };
    prop_assert_eq!(
        header.message_id(),
        MessageId::new(0),
        "first call must allocate id zero"
    );
    prop_assert_eq!(
        header.fragment_index().get(),
        u32::try_from(position).expect("position fits in u32"),
        "indices must ascend from zero"
    );
    prop_assert_eq!(
        header.is_last_fragment(),
        position + 1 == total,
        "only the final fragment must carry the last marker"
    );
    prop_assert_eq!(suffix, chunk, "fragment suffix must match the oracle chunk");
    Ok(suffix)
}

/// Check the first call's frames against the slice-chunks oracle.
fn check_first_call(
    frames: &[Envelope],
    payload: &[u8],
    cap: usize,
    correlation: Option<u64>,
) -> Result<(), TestCaseError> {
    let oracle = oracle_chunks(payload, cap);
    prop_assert_eq!(
        frames.len(),
        oracle.len(),
        "frame count must match the chunks oracle"
    );
    if payload.len() <= cap {
        let frame = frames.first().expect("singleton frame");
        prop_assert_eq!(frame.id(), ROUTE, "singleton must keep the route");
        prop_assert_eq!(
            frame.correlation_id(),
            correlation,
            "singleton must keep the correlation"
        );
        prop_assert_eq!(
            frame.payload_bytes(),
            payload,
            "singleton payload must stay raw"
        );
        return Ok(());
    }
    let mut recovered = Vec::with_capacity(payload.len());
    for (position, (frame, chunk)) in frames.iter().zip(oracle.iter()).enumerate() {
        let suffix = check_first_frame(
            frame,
            FirstFrameExpectation {
                position,
                total: oracle.len(),
                chunk,
                correlation,
            },
        )?;
        recovered.extend_from_slice(suffix);
    }
    prop_assert_eq!(
        recovered.as_slice(),
        payload,
        "concatenating suffixes must recover the payload"
    );
    Ok(())
}

/// Check the second call allocated the next id and split a cap-plus-one
/// payload.
fn check_second_call(
    frames: &[Envelope],
    payload: &[u8],
    cap: usize,
    correlation: Option<u64>,
) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        frames.len(),
        2,
        "cap plus one must split into two fragments"
    );
    let mut recovered = Vec::with_capacity(payload.len());
    for (position, frame) in frames.iter().enumerate() {
        prop_assert_eq!(frame.id(), ROUTE, "second call must keep the route");
        prop_assert_eq!(
            frame.correlation_id(),
            correlation,
            "second call must keep the correlation"
        );
        let Some((header, suffix)) =
            decode_fragment_payload(frame.payload_bytes()).expect("second call fragment decodes")
        else {
            return Err(TestCaseError::fail(
                "second call frame must carry a fragment header",
            ));
        };
        prop_assert_eq!(
            header.message_id(),
            MessageId::new(1),
            "second call must allocate id one"
        );
        prop_assert_eq!(
            header.fragment_index().get(),
            u32::try_from(position).expect("position fits in u32"),
            "second call indices must ascend from zero"
        );
        prop_assert_eq!(
            header.is_last_fragment(),
            position == 1,
            "only the final second-call fragment must carry the last marker"
        );
        let expected_len = if position == 0 { cap } else { 1 };
        prop_assert_eq!(
            suffix.len(),
            expected_len,
            "second call fragment size must match the cap"
        );
        prop_assert!(
            suffix.iter().all(|byte| *byte == 0x5a),
            "second call must keep payload bytes"
        );
        recovered.extend_from_slice(suffix);
    }
    prop_assert_eq!(
        recovered.as_slice(),
        payload,
        "second call must recover its payload"
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        rng_seed: prop::test_runner::RngSeed::Fixed(0x5eed_1111),
        ..ProptestConfig::default()
    })]

    /// Production packet fragmentation matches a slice-chunks oracle and
    /// allocates consecutive message identifiers.
    #[test]
    fn shared_packet_property_matches_chunk_oracle(
        payload in prop::collection::vec(any::<u8>(), 0..=4096),
        cap in 1_usize..=256,
        correlation in prop::option::of(any::<u64>()),
    ) {
        let fragmenter = Fragmenter::new(NonZeroUsize::new(cap).expect("cap is non-zero"));
        let frames = fragment_packet(
            &fragmenter,
            Envelope::new(ROUTE, correlation, payload.clone()),
        )
        .expect("bounded payload fragments");
        check_first_call(&frames, &payload, cap, correlation)?;
        let next_payload = vec![0x5a_u8; cap + 1];
        let next = fragment_packet(
            &fragmenter,
            Envelope::new(ROUTE, correlation, next_payload.clone()),
        )
        .expect("second packet fragments");
        check_second_call(&next, &next_payload, cap, correlation)?;
    }
}
