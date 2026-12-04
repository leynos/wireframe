//! Charged-byte admission for streaming body chunks.
//!
//! The aggregate limit is shared by assembly partials, fragment buffers,
//! parked messages, and queued chunks. These cases pin the fixed assembly
//! entry charge into that shared total.

use std::{future, num::NonZeroUsize, sync::Arc, time::Duration};

use bytes::Bytes;
use rstest::{fixture, rstest};

use super::{stream_active::PendingEvent, stream_slot::ConnectionStreams};
use crate::{
    app::{
        StreamingHandler,
        inbound_handler::stream_handles::{ChunkBudget, FirstChunk, assembly_retained_bytes},
    },
    message_assembler::{
        EnvelopeRouting,
        FirstFrameHeader,
        FirstFrameInput,
        MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        MessageAssemblyState,
        MessageKey,
    },
    request::{QueuedBytes, RequestBodyStream, RequestParts, accounted_body_channel},
};

/// A handler that accepts its body and never resolves.
#[fixture]
fn stalled_handler() -> StreamingHandler {
    Arc::new(|_parts: RequestParts, body: RequestBodyStream, _| {
        Box::pin(async move {
            let _body = body;
            future::pending::<Option<Bytes>>().await
        })
    })
}

/// Build assembly state holding one empty buffered entry.
fn empty_assembly() -> MessageAssemblyState {
    let mut state = MessageAssemblyState::new(
        NonZeroUsize::new(1024).expect("the per-message cap is non-zero"),
        Duration::from_secs(30),
    );
    let header = FirstFrameHeader {
        message_key: MessageKey(7),
        metadata_len: 0,
        body_len: 0,
        total_body_len: None,
        is_last: false,
    };
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], b"")
        .expect("the empty first frame fits the per-message cap");
    state
        .accept_first_frame(input)
        .expect("the empty assembly is admissible");
    state
}

/// Queue `count` bytes on the connection account until the body is dropped.
async fn queue_bytes(streams: &ConnectionStreams<'_>, count: usize) -> RequestBodyStream {
    let (sender, body) = accounted_body_channel(1, streams.queued());
    sender
        .send_chunk(Bytes::from(vec![0_u8; count]), 0, usize::MAX)
        .await
        .expect("the consumer is still open");
    body
}

/// Charged assembly bytes hold a chunk until the queue releases its share.
///
/// A live empty assembly is charged 64 bytes. With 32 bytes queued and a
/// 48-byte chunk under a 128-byte limit, payload-only accounting would admit
/// the chunk at 80 bytes; the charged total is 144 and must hold it back.
#[rstest]
#[tokio::test(start_paused = true)]
async fn charged_assembly_bytes_hold_a_chunk_until_released(stalled_handler: StreamingHandler) {
    let mut streams = ConnectionStreams::new(QueuedBytes::new());
    let queued = queue_bytes(&streams, 32).await;
    let assembly = empty_assembly();
    let charged = assembly_retained_bytes(Some(&assembly));
    assert_eq!(
        charged, MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        "the empty assembly is charged the fixed overhead"
    );

    streams.start(
        FirstChunk {
            key: None,
            assembly: None,
            parts: RequestParts::new(1, None, Vec::new()),
            chunk: Bytes::from(vec![0_u8; 48]),
            is_last: false,
        },
        &stalled_handler,
    );

    let budget = ChunkBudget {
        other_retained: charged,
        limit: 128,
    };
    let refused = streams.drive_pending(Duration::from_secs(1), budget).await;
    assert!(
        matches!(refused, PendingEvent::Idle),
        "the charged assembly and queued bytes must hold the chunk back"
    );
    assert!(
        assembly.total_buffered_bytes() + 32 + 48 <= 128,
        "payload-only accounting would have admitted it"
    );

    drop(queued);
    let admitted = streams.drive_pending(Duration::from_secs(1), budget).await;
    assert!(
        matches!(admitted, PendingEvent::Send(Ok(()))),
        "releasing the queued bytes admits the chunk"
    );
    streams.complete_send(Ok(()));
}
