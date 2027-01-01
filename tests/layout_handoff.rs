//! Check public layout storage across an asynchronous ownership transfer.
//! The integration test verifies that `LayoutBudget` reservations remain
//! charged while an encoded value moves between task owners.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{future::pending, num::NonZeroUsize};

use tokio::sync::oneshot;
use wireframe::layout::{
    Decode,
    Encode,
    LayoutBudget,
    LayoutError,
    LayoutLimits,
    LayoutReader,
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

#[derive(Debug, PartialEq)]
struct Counted<'a>(&'a [u8]);

impl<'a> Decode<'a, ()> for Counted<'a> {
    fn decode(reader: &mut LayoutReader<'a, '_, '_>, (): &()) -> Result<Self, LayoutError> {
        let count = usize::try_from(reader.bits(8)?).map_err(|_| LayoutError::Limit)?;
        let _items = reader.collection(count, 8, 0)?;
        reader.take(count).map(Self)
    }
}

struct Unpadded;

impl Encode<()> for Unpadded {
    fn encode(&self, writer: &mut LayoutWriter<'_, '_>, (): &()) -> Result<(), LayoutError> {
        writer.bits(1, 1)
    }
}

#[rstest::fixture]
fn policy() -> (LayoutLimits, LayoutBudget) {
    let bound = NonZeroUsize::new(64).expect("positive bound");
    let limits = LayoutLimits {
        input: bound,
        output: bound,
        elements: NonZeroUsize::new(2).expect("two elements"),
        depth: NonZeroUsize::MIN,
        work: bound,
    };
    (limits, LayoutBudget::new(bound, bound))
}

#[rstest::rstest]
#[case(&[1, 7], Ok(Counted(&[7])))]
#[case(&[2, 7, 8], Ok(Counted(&[7, 8])))]
#[case(&[3, 7, 8, 9], Err(LayoutError::Limit))]
#[case(&[1, 7, 8], Err(LayoutError::Trailing))]
fn exact_counted_body(
    policy: (LayoutLimits, LayoutBudget),
    #[case] input: &[u8],
    #[case] expected: Result<Counted<'_>, LayoutError>,
) {
    let (limits, budget) = policy;
    let actual = LayoutSession::new(limits, &budget).exact::<Counted<'_>, _>(input, &());
    match (actual, expected) {
        (Ok(body), Ok(want)) => assert_eq!(body, want),
        (Err(LayoutError::Limit), Err(LayoutError::Limit))
        | (Err(LayoutError::Trailing), Err(LayoutError::Trailing)) => {}
        pair => panic!("unexpected decode result and expectation: {pair:?}"),
    }
}

#[rstest::rstest]
fn measurement_requires_final_padding(policy: (LayoutLimits, LayoutBudget)) {
    let (limits, budget) = policy;
    assert!(matches!(
        LayoutSession::new(limits, &budget).measure(&Unpadded, &()),
        Err(LayoutError::Output)
    ));
}
