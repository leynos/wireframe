//! Witness assertions for the contract-forced serializer materialization.
//!
//! These tests read [`SERIALIZER_OUTPUT`] and assert the model that contract
//! predicts. With the switch on `Materialized` they state today's copy: the
//! frame payload has a different address from the message's shared buffer, and
//! the serializer seam records one payload. Setting the switch to `Shared` is
//! the red evidence that the post-migration statement is falsifiable: the same
//! assertions then require address equality and zero serializer bytes.
//!
//! The counters are process-global, so every test that reads them runs under
//! `#[serial]`.

use bytes::Bytes;
use googletest::prelude::{assert_that, eq, not};
use pretty_assertions::assert_eq;
use proptest::prelude::*;
use rstest::rstest;
use serial_test::serial;
use wireframe::benchmark_counters::{self, CopiedBytes};
use wireframe_testing::codec_benchmarks::{CodecUnderTest, LARGE_PAYLOAD_BYTES};

use crate::witness::{
    SERIALIZER_OUTPUT,
    SERIALIZER_OUTPUTS,
    SerializerOutput,
    encode_through_seam,
    payload_address,
    shared_payload_message,
    wrap_directly,
};

/// Serializer bytes the contract in force must record for `len` payload bytes.
const fn expected_serialized(len: usize) -> u64 {
    match SERIALIZER_OUTPUT {
        SerializerOutput::Materialized => len as u64,
        SerializerOutput::Shared => 0,
    }
}

/// Asserts the witness observations the table test predicts for the switch.
fn assert_witness_matches_switch(message: &Bytes, frame_payload: &Bytes, len: usize) {
    assert_eq!(
        benchmark_counters::snapshot(),
        CopiedBytes {
            serialized: expected_serialized(len),
            handoff: 0,
            framed: 0,
            deserialized: 0,
        },
        "the witness seam must record only the serializer bytes its contract forces"
    );
    assert_eq!(
        frame_payload, message,
        "the frame must carry the message's bytes unchanged"
    );
    match SERIALIZER_OUTPUT {
        SerializerOutput::Materialized => assert_that!(
            payload_address(frame_payload),
            not(eq(payload_address(message)))
        ),
        SerializerOutput::Shared => {
            assert_that!(payload_address(frame_payload), eq(payload_address(message)));
        }
    }
}

/// The switch selects one of the contracts the witness names.
#[test]
fn the_switch_selects_a_named_serializer_contract() {
    assert!(
        SERIALIZER_OUTPUTS.contains(&SERIALIZER_OUTPUT),
        "the witness switch must select one of its named contracts"
    );
}

#[rstest]
#[case(CodecUnderTest::LengthDelimited, 1)]
#[case(CodecUnderTest::LengthDelimited, 2)]
#[case(CodecUnderTest::LengthDelimited, 4_096)]
#[case(CodecUnderTest::LengthDelimited, LARGE_PAYLOAD_BYTES)]
#[case(CodecUnderTest::FixedHeader, 1)]
#[case(CodecUnderTest::FixedHeader, 2)]
#[case(CodecUnderTest::FixedHeader, 4_096)]
#[case(CodecUnderTest::FixedHeader, LARGE_PAYLOAD_BYTES)]
#[serial]
fn shared_payload_output_matches_the_switch(#[case] codec: CodecUnderTest, #[case] len: usize) {
    let message = shared_payload_message(len);

    benchmark_counters::reset();
    let frame_payload = encode_through_seam(codec, &message).expect("the witness must encode");

    assert_witness_matches_switch(message.payload(), &frame_payload, len);
}

proptest! {
    /// The same contract holds at every non-empty length.
    ///
    /// The table pins the codec and length matrix the benchmarks sample. This
    /// property covers the sizes between and around them, so an off-by-one
    /// length, a truncated shared buffer, or a skipped copy fails here rather
    /// than being assumed away by four sampled sizes.
    #[test]
    #[serial]
    fn shared_payload_output_matches_the_switch_at_any_length(
        codec in prop_oneof![
            Just(CodecUnderTest::LengthDelimited),
            Just(CodecUnderTest::FixedHeader),
        ],
        len in 1_usize..=LARGE_PAYLOAD_BYTES,
    ) {
        let message = shared_payload_message(len);

        benchmark_counters::reset();
        let frame_payload = encode_through_seam(codec, &message)
            .expect("the witness must encode");

        let copied = benchmark_counters::snapshot();
        prop_assert_eq!(copied.serialized, expected_serialized(len));
        prop_assert_eq!(copied.handoff, 0);
        prop_assert_eq!(copied.framed, 0);
        prop_assert_eq!(&frame_payload, message.payload());
        let same_address =
            payload_address(&frame_payload) == payload_address(message.payload());
        prop_assert_eq!(same_address, SERIALIZER_OUTPUT == SerializerOutput::Shared);
    }
}

/// The direct control keeps the address, so the witness comparison is sound.
///
/// `wrap_directly` hands the codec an already-shared clone without a copy. If
/// this control failed, the address helper or the codec's `wrap_payload` would
/// be broken, and no witness result would be meaningful.
#[rstest]
#[case(CodecUnderTest::LengthDelimited)]
#[case(CodecUnderTest::FixedHeader)]
#[serial]
fn direct_wrap_keeps_the_address(#[case] codec: CodecUnderTest) {
    let message = shared_payload_message(LARGE_PAYLOAD_BYTES);
    let wrapped = wrap_directly(codec, message.payload().clone());

    assert_that!(
        payload_address(&wrapped),
        eq(payload_address(message.payload()))
    );
    assert_eq!(
        &wrapped,
        message.payload(),
        "the control must preserve the payload bytes"
    );
}
