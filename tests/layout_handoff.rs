//! Exercise the public layout adapter through an asynchronous ownership transfer.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{future::pending, num::NonZeroUsize};

use tokio::sync::oneshot;
use wireframe::layout::{
    Encode,
    LayoutBudget,
    LayoutError,
    LayoutLimits,
    LayoutSession,
    LayoutWriter,
};

/// Independent header and body, emitted straight into shared output.
struct Reply;

impl Encode<()> for Reply {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, (): &()) -> Result<(), LayoutError> {
        writer.bytes(&[0x01, 0x02])?;
        writer.bytes(b"OK")
    }
}

#[tokio::test]
async fn cancelled_recipient_releases_the_last_backing_charge() {
    let four = NonZeroUsize::new(4).expect("positive frame size");
    let two = NonZeroUsize::new(2).expect("two live handles");
    let three = NonZeroUsize::new(3).expect("one scope and two live handles");
    let host = LayoutBudget::new(four, three);
    let connection = host.child(four, two).expect("admit connection");
    let limits = LayoutLimits {
        input: four,
        output: four,
        elements: two,
        depth: NonZeroUsize::MIN,
        work: NonZeroUsize::new(66).expect("two passes of 32 bits and one step each"),
    };
    let frame = LayoutSession::new(limits, &connection)
        .encode(&Reply, &())
        .expect("encode reply");
    let body = frame.subrange(2..4).expect("retain body");
    assert_eq!(
        frame.as_slice().get(2..).map(<[u8]>::as_ptr),
        Some(body.as_slice().as_ptr()),
        "handoff shares the payload"
    );
    let (observed, received) = oneshot::channel();
    let recipient = tokio::spawn(async move {
        observed
            .send(body.as_slice() == b"OK")
            .expect("observer present");
        pending::<()>().await;
        drop(body);
    });
    drop(frame);
    drop(connection);
    assert!(received.await.expect("recipient ran"), "native body");
    assert!(
        matches!(host.reserve(1, 0), Err(LayoutError::Limit)),
        "the live two-byte view retains the full four-byte allocation"
    );
    recipient.abort();
    assert!(
        recipient.await.expect_err("cancelled task").is_cancelled(),
        "task cancellation completed"
    );
    let _all = host.reserve(4, 3).expect("release all capacity");
}
