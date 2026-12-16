//! Unit tests for the bytes charged against a body chunk's admission.

use std::{
    collections::HashMap,
    io,
    num::NonZeroUsize,
    pin::Pin,
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use bytes::Bytes;
use futures::Sink;
use tokio_util::sync::CancellationToken;

use super::{ChunkBudget, DispatchHandles, retained_outside_queue};
use crate::{
    app::{
        BudgetBytes,
        Envelope,
        MemoryBudgets,
        StreamingHandler,
        codec_driver::FramePipeline,
        inbound_handler::{
            stream_parked::{ParkedMessage, ParkedQueue, park},
            stream_types::DispatchContext,
        },
    },
    connection::{ConnectionActor, ConnectionChannels, UntrackedActorInit},
    hooks::{ConnectionContext, ProtocolHooks},
    message_assembler::{
        EnvelopeRouting,
        FirstFrameHeader,
        FirstFrameInput,
        MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        MessageAssemblyState,
        MessageKey,
    },
    middleware::HandlerService,
    push::PushQueues,
    request::{QueuedBytes, RequestParts},
    serializer::BincodeSerializer,
    test_helpers::frame_codec::{TestCodec, TestFrame},
};

/// Build a queue holding one message of each parked shape.
fn mixed_queue() -> ParkedQueue {
    let mut parked = ParkedQueue::new();
    for message in [
        ParkedMessage::Envelope(Envelope::new(9, None, vec![b'e'; 2])),
        ParkedMessage::Stream {
            parts: RequestParts::new(10, None, vec![b'm']),
            body: Bytes::from_static(b"body"),
        },
    ] {
        park(&mut parked, message).expect("the queue is below its cap");
    }
    parked
}

#[test]
fn every_retained_holder_counts_towards_the_chunk_budget() {
    // Assembly 3 + fragments 5 + parked (envelope 2, stream metadata 1 +
    // body 4) = 15. Dropping the parked queue would under-report by 7 and
    // admit a chunk the aggregate account cannot hold.
    assert_eq!(retained_outside_queue(3, 5, &mixed_queue()), 15);
}

#[test]
fn an_empty_parked_queue_retains_only_assembly_and_fragments() {
    assert_eq!(retained_outside_queue(3, 5, &ParkedQueue::new()), 8);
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

/// A frame sink that discards everything, standing in for the transport.
struct DiscardSink;

impl Sink<TestFrame> for DiscardSink {
    type Error = io::Error;

    fn poll_ready(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, _item: TestFrame) -> Result<(), io::Error> { Ok(()) }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }
}

/// Build the connection handles a chunk budget is measured from.
///
/// Only the assembly and the memory budgets influence the measurement, but the
/// bundle names every connection handle, so the test builds each one at its
/// smallest valid size rather than narrowing the production signature.
fn measure_with(assembly: &mut Option<MessageAssemblyState>, parked: &ParkedQueue) -> ChunkBudget {
    let limit = 4096;
    let budget = NonZeroUsize::new(limit).expect("the test budget is non-zero");
    let mut pipeline: FramePipeline<TestFrame> = FramePipeline::new(None);
    let mut sink = DiscardSink;
    let (queues, handle) = PushQueues::<TestFrame>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .expect("the test capacities are valid");
    let mut actor = ConnectionActor::new_untracked(UntrackedActorInit {
        channels: ConnectionChannels::new(queues, handle),
        response: None,
        shutdown: CancellationToken::new(),
        hooks: ProtocolHooks::default(),
        ctx: ConnectionContext::default(),
    });
    let routes: HashMap<u32, HandlerService<Envelope>> = HashMap::new();
    let streaming_routes: HashMap<u32, StreamingHandler> = HashMap::new();
    let serializer = BincodeSerializer;
    let codec = TestCodec::new(1024);
    let ctx = DispatchContext {
        connection: crate::app::ConnectionView::detached(),
        routes: &routes,
        streaming_routes: &streaming_routes,
        fallback: None,
        serializer: &serializer,
        codec: &codec,
        message_assembler: None,
        effective_budgets: MemoryBudgets::new(
            BudgetBytes::new(budget),
            BudgetBytes::new(budget),
            BudgetBytes::new(budget),
        ),
        read_timeout_ms: 0,
    };
    let close = crate::close::CloseControl::new();
    let handles = DispatchHandles {
        assembly,
        pipeline: &mut pipeline,
        sink: &mut sink,
        actor: &mut actor,
        queued: QueuedBytes::new(),
        ctx: &ctx,
        wait: Duration::ZERO,
        close: &close,
    };
    ChunkBudget::measure(&handles, parked)
}

/// `ChunkBudget::measure` counts the fixed assembly entry charge.
///
/// The charge-bearing helpers are unit-tested separately; this case proves the
/// production measurement wires the live assembly state into them. Payload
/// alone is zero, so a measurement that ignored the entry charge would report
/// no retained bytes.
#[test]
fn measure_counts_the_assembly_entry_charge() {
    let mut assembly = Some(empty_assembly());
    let budget = measure_with(&mut assembly, &ParkedQueue::new());

    assert_eq!(
        budget.other_retained, MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        "the empty assembly must be measured at its charged total"
    );
    assert_eq!(budget.limit, 4096, "the configured aggregate limit applies");
}

/// Without an assembly, `ChunkBudget::measure` reports what the queue holds.
#[test]
fn measure_without_an_assembly_retains_only_parked_messages() {
    let mut assembly = None;
    let budget = measure_with(&mut assembly, &mixed_queue());

    assert_eq!(
        budget.other_retained,
        b"e".len() * 2 + b"m".len() + b"body".len(),
        "parked messages are the only retained bytes"
    );
}
