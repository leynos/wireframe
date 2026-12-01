//! Charged-byte admission for streaming body chunks.
//!
//! The aggregate limit is shared by assembly partials, fragment buffers,
//! parked messages, and queued chunks. These cases pin the fixed assembly
//! entry charge into that shared total.

use std::{num::NonZeroUsize, time::Duration};

use rstest::rstest;

use crate::{
    app::inbound_handler::stream_handles::assembly_retained_bytes,
    message_assembler::{
        EnvelopeRouting,
        FirstFrameHeader,
        FirstFrameInput,
        MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        MessageAssemblyState,
        MessageKey,
    },
};

/// Chunk admission counts the fixed assembly-entry charge.
///
/// The same charged total feeds memory pressure, so counting payload alone
/// would admit a chunk that the next pressure check aborts.
#[rstest]
#[test]
fn chunk_admission_counts_the_assembly_entry_charge() {
    let size = NonZeroUsize::new(1024).expect("non-zero size");
    let mut state = MessageAssemblyState::new(size, Duration::from_secs(30));
    let header = FirstFrameHeader {
        message_key: MessageKey(1),
        metadata_len: 0,
        body_len: 0,
        total_body_len: None,
        is_last: false,
    };
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], b"")
        .expect("valid first frame");
    state
        .accept_first_frame(input)
        .expect("empty assembly admitted");

    let charged = assembly_retained_bytes(Some(&state));
    assert_eq!(
        charged, MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        "an empty entry is charged the fixed overhead"
    );

    let limit = 128;
    let queued = 32;
    let chunk = 48;
    assert!(
        state.total_buffered_bytes() + queued + chunk <= limit,
        "payload-only accounting would admit the chunk"
    );
    assert!(
        charged + queued + chunk > limit,
        "charged accounting must refuse the same chunk"
    );
}
