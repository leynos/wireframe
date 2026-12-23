//! A close stops the read half being polled during a push write.
//!
//! A push write polls the peer's read half so a half-close is noticed while
//! the transport stalls. Once a close is recorded, nothing read can be
//! dispatched, so polling the reader would buffer a frame that can never be
//! served. Both tests assert the frame is never buffered, and each fails if
//! the rule it covers is removed: the close clause in `observes_reader`, or the
//! `drain_requested` arm inside the write wait.

use std::{io, time::Duration};

use bytes::Bytes;
use futures::channel::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    PushBatch,
    READ_TIMEOUT_MS,
    empty_inbound,
    transport::{TransportRig, blocked_transport},
};
use crate::{
    app::inbound_handler::{
        frames::{InboundExpiry, InboundFrames},
        push_write::write_frame,
    },
    close::{CloseControl, CloseMode},
    codec::LengthDelimitedFrameCodec,
    connection::PEER_CLOSED_RESPONSE_GRACE,
    message_assembler::StreamingAssemblyId,
};

/// Reader half the close-reading cases drive.
type ByteReader = mpsc::UnboundedReceiver<io::Result<Bytes>>;
/// One push batch over that reader.
type CloseBatch<'a> = PushBatch<'a, LengthDelimitedFrameCodec, ByteReader, Bytes>;

/// The borrows one stalled push batch is built from.
///
/// Grouped so the batch helper takes one value rather than six positional
/// borrows that are easy to pass in the wrong order.
struct BatchBorrows<'a> {
    /// Reader polled while the write is pending.
    reader: &'a mut ByteReader,
    /// Inbound state whose expiry the write keeps running.
    inbound: &'a mut InboundFrames<Bytes, Bytes>,
    /// Streaming bodies an expiry-purge would evict.
    evicted: &'a mut Vec<StreamingAssemblyId>,
    /// Cancelled once the peer's write half ends.
    peer_eof: &'a CancellationToken,
    /// Cancelled when the server stops the connection.
    shutdown: &'a CancellationToken,
    /// Close control observed by the write.
    close: &'a CloseControl,
}

/// Build the batch one stalled write borrows.
fn stalled_batch(parts: BatchBorrows<'_>) -> CloseBatch<'_> {
    let BatchBorrows {
        reader,
        inbound,
        evicted,
        peer_eof,
        shutdown,
        close,
    } = parts;
    PushBatch {
        frames: Vec::new(),
        priority: None,
        reader,
        pending_frame: &mut inbound.pending,
        expiry: InboundExpiry::new(
            &mut inbound.message_assembly,
            &mut inbound.read_deadline,
            READ_TIMEOUT_MS,
            evicted,
        ),
        peer_eof,
        shutdown,
        close,
    }
}

/// After a close was requested, a readable peer frame is not buffered.
///
/// The write is stalled on a transport that never accepts it. When the write
/// is polled again with both a readable frame and a recorded close, the close
/// must win: the frame is discarded with the loop state instead of buffered.
#[rstest::rstest]
#[tokio::test(start_paused = true)]
async fn a_graceful_close_stops_a_stalled_write_reading(
    #[from(blocked_transport)] mut harness: TransportRig,
) {
    let shutdown = CancellationToken::new();
    let control = CloseControl::new();
    control.attach();
    let peer_eof = CancellationToken::new();
    let mut inbound = empty_inbound();
    let (reader_tx, mut reader) = mpsc::unbounded::<io::Result<Bytes>>();
    let mut evicted = Vec::new();
    let mut batch = stalled_batch(BatchBorrows {
        reader: &mut reader,
        inbound: &mut inbound,
        evicted: &mut evicted,
        peer_eof: &peer_eof,
        shutdown: &shutdown,
        close: &control,
    });

    // The pinned write borrows the batch until this block ends, so the batch
    // is only released afterwards.
    let written = {
        let mut transport = harness.transport();
        let write = write_frame(
            &mut transport,
            Bytes::from_static(b"queued"),
            &mut batch,
            false,
        );
        tokio::pin!(write);
        assert!(
            futures::poll!(write.as_mut()).is_pending(),
            "the blocked transport must keep the write pending"
        );

        // The peer frame and the close are both ready before the next poll.
        reader_tx
            .unbounded_send(Ok(Bytes::from_static(b"inbound")))
            .expect("the reader stays open");
        control
            .request(CloseMode::graceful(Duration::from_secs(30)))
            .expect("the control is attached");
        tokio::time::timeout(PEER_CLOSED_RESPONSE_GRACE * 2, write.as_mut())
            .await
            .expect("the idle grace must bound the stalled write")
            .expect("an abandoned write is not an error")
    };
    drop(batch);

    assert!(
        inbound.pending.is_none(),
        "a close must discard the readable frame instead of buffering it"
    );
    assert!(
        !written.may_continue(),
        "the stalled transport must end the write"
    );
}

/// An immediate close recorded before the write enters no reader loop at all.
///
/// An immediate close cancels no drain token, so only `observes_reader` keeps
/// the read half from being polled. Without that check the readable frame is
/// buffered, and the connection would carry it past the point it can be
/// served.
#[rstest::rstest]
#[tokio::test(start_paused = true)]
async fn an_immediate_close_stops_reading_at_the_write_boundary(
    #[from(blocked_transport)] mut harness: TransportRig,
) {
    let shutdown = CancellationToken::new();
    let control = CloseControl::new();
    control.attach();
    control
        .request(CloseMode::Immediate)
        .expect("the control is attached");
    let peer_eof = CancellationToken::new();
    let mut inbound = empty_inbound();
    let (reader_tx, mut reader) = mpsc::unbounded::<io::Result<Bytes>>();
    reader_tx
        .unbounded_send(Ok(Bytes::from_static(b"inbound")))
        .expect("the reader stays open");
    let mut evicted = Vec::new();
    let mut batch = stalled_batch(BatchBorrows {
        reader: &mut reader,
        inbound: &mut inbound,
        evicted: &mut evicted,
        peer_eof: &peer_eof,
        shutdown: &shutdown,
        close: &control,
    });

    let mut transport = harness.transport();
    let written = tokio::time::timeout(
        PEER_CLOSED_RESPONSE_GRACE * 2,
        write_frame(
            &mut transport,
            Bytes::from_static(b"queued"),
            &mut batch,
            false,
        ),
    )
    .await
    .expect("the idle grace must bound the stalled write")
    .expect("an abandoned write is not an error");
    drop(batch);

    assert!(
        inbound.pending.is_none(),
        "an immediate close must not poll the reader during a push write"
    );
    assert!(
        !written.may_continue(),
        "the stalled transport must end the write"
    );
}
