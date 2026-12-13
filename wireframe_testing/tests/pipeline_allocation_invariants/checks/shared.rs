//! Allocation checks for the shared-payload serializer witness.
//!
//! The copied-byte recorder and the allocator are independent instruments. This
//! check reads the same witness through both: the seam's allocation window must
//! show the contract-forced payload under `Materialized`, and must fall below
//! one payload under `Shared`. The control wraps an already-cloned shared buffer
//! so the clone itself is never charged to the measurement.

use std::hint::black_box;

use wireframe_testing::codec_benchmarks::{CodecUnderTest, LARGE_PAYLOAD_BYTES};

use crate::{
    support::traffic,
    witness::{
        SERIALIZER_OUTPUT,
        SERIALIZER_OUTPUTS,
        SerializerOutput,
        encode_through_seam,
        payload_address,
        shared_payload_message,
        wrap_directly,
    },
};

/// The witness allocation matches the serializer contract in force.
pub(super) fn shared_payload_allocation_matches_the_switch() {
    assert!(
        SERIALIZER_OUTPUTS.contains(&SERIALIZER_OUTPUT),
        "the witness switch must select one of its named contracts"
    );
    for codec in [CodecUnderTest::LengthDelimited, CodecUnderTest::FixedHeader] {
        let message = shared_payload_message(LARGE_PAYLOAD_BYTES);
        let message_address = payload_address(message.payload());
        // The clone is shared-buffer bookkeeping, not payload traffic, and it
        // happens before either window opens.
        let control_payload = message.payload().clone();
        let control = traffic("shared-payload control", move || {
            let wrapped = wrap_directly(codec, control_payload);
            let _payload = black_box(wrapped.as_ref());
            Ok(())
        });

        let mut frame_address = 0_usize;
        let measured = traffic("shared-payload seam", || {
            let frame_payload = encode_through_seam(codec, &message)
                .map_err(|error| format!("the witness must encode: {error}"))?;
            frame_address = payload_address(&frame_payload);
            let _payload = black_box(frame_payload.as_ref());
            Ok(())
        });

        let extra_bytes = measured.bytes.saturating_sub(control.bytes);
        match SERIALIZER_OUTPUT {
            SerializerOutput::Materialized => {
                assert!(
                    extra_bytes >= LARGE_PAYLOAD_BYTES,
                    "the materialized {codec:?} seam allocated only {extra_bytes} bytes beyond \
                     the control; the serializer payload was never copied"
                );
                assert!(
                    extra_bytes < 2 * LARGE_PAYLOAD_BYTES,
                    "the materialized {codec:?} seam allocated {extra_bytes} bytes beyond the \
                     control for a {LARGE_PAYLOAD_BYTES}-byte payload; two payload-sized \
                     allocations mean an extra copy"
                );
                assert!(
                    frame_address != message_address,
                    "the materialized {codec:?} frame payload must not share the message buffer"
                );
            }
            SerializerOutput::Shared => {
                assert!(
                    extra_bytes < LARGE_PAYLOAD_BYTES,
                    "the shared {codec:?} seam allocated {extra_bytes} bytes beyond the control \
                     for a {LARGE_PAYLOAD_BYTES}-byte payload; the serializer materialized it"
                );
                assert!(
                    frame_address == message_address,
                    "the shared {codec:?} frame payload must keep the message buffer address"
                );
            }
        }
    }
}
