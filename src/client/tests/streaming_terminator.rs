//! Regression tests for stream terminator correlation validation.
//!
//! A terminator ends a stream cleanly only when it carries no correlation
//! identifier or the request's own. A foreign identifier must surface
//! [`ClientError::StreamCorrelationMismatch`] rather than a clean end, so a
//! frame meant for another request cannot silently truncate the stream.

use futures::StreamExt;
use rstest::rstest;

use super::streaming_infra::{
    CorrelationId,
    MessageId,
    Payload,
    TestStreamEnvelope,
    correlation_id,
    run_scripted_stream,
};
use crate::client::ClientError;

/// Correlation a terminator carries in the regression table.
#[derive(Clone, Copy, Debug)]
enum TerminatorCorrelation {
    /// Stamped with the stream's own identifier.
    Matching,
    /// Carries no identifier at all.
    Absent,
    /// Stamped for a different request.
    Mismatched,
}

/// Correlation carried by the deliberately foreign terminator, chosen to
/// differ from the `correlation_id` fixture (42).
const MISMATCHED_TERMINATOR_CORRELATION: u64 = 1042;

impl TerminatorCorrelation {
    /// Build the terminator this case sends.
    fn frame(self, stream_id: CorrelationId) -> TestStreamEnvelope {
        match self {
            Self::Matching => TestStreamEnvelope::terminator(stream_id),
            Self::Absent => TestStreamEnvelope::terminator_without_correlation(),
            Self::Mismatched => TestStreamEnvelope::terminator(CorrelationId::new(
                MISMATCHED_TERMINATOR_CORRELATION,
            )),
        }
    }
}

/// A terminator ends the stream cleanly only when its correlation identifier
/// is absent or matches the request.
#[rstest]
#[case::matching(TerminatorCorrelation::Matching)]
#[case::absent(TerminatorCorrelation::Absent)]
#[case::mismatched(TerminatorCorrelation::Mismatched)]
#[tokio::test]
async fn response_stream_validates_terminator_correlation(
    correlation_id: CorrelationId,
    #[case] terminator: TerminatorCorrelation,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let cid = correlation_id;
    let frames = vec![
        TestStreamEnvelope::data(MessageId::new(1), cid, Payload::new(vec![10])),
        TestStreamEnvelope::data(MessageId::new(2), cid, Payload::new(vec![20])),
        terminator.frame(cid),
    ];
    run_scripted_stream(frames, |mut client| async move {
        let request = TestStreamEnvelope::data(MessageId::new(99), cid, Payload::new(vec![]));
        let mut stream = client
            .call_streaming::<TestStreamEnvelope>(request)
            .await
            .expect("call_streaming");

        let first = stream.next().await.expect("first data frame").expect("Ok");
        assert_eq!(first.payload, vec![10], "first payload");
        let second = stream.next().await.expect("second data frame").expect("Ok");
        assert_eq!(second.payload, vec![20], "second payload");

        let end = stream.next().await;
        match terminator {
            TerminatorCorrelation::Matching | TerminatorCorrelation::Absent => {
                assert!(
                    end.is_none(),
                    "a matching or absent terminator ends the stream cleanly"
                );
            }
            TerminatorCorrelation::Mismatched => match end {
                Some(Err(ClientError::StreamCorrelationMismatch { expected, received })) => {
                    assert_eq!(expected, Some(cid.get()), "expected stream correlation");
                    assert_eq!(
                        received,
                        Some(MISMATCHED_TERMINATOR_CORRELATION),
                        "received terminator correlation"
                    );
                }
                other => panic!("expected StreamCorrelationMismatch, got {other:?}"),
            },
        }

        assert_eq!(stream.frame_count(), 2, "terminators are not data frames");
        assert!(stream.is_terminated(), "the stream has ended");
        let further = stream.next().await;
        assert!(further.is_none(), "no items after the stream ends");
        drop(stream);

        Ok(())
    })
    .await?;
    Ok(())
}

/// A terminator stamped for another request fails a pre-sent request's stream
/// instead of completing it.
#[rstest]
#[tokio::test]
async fn receive_streaming_rejects_a_foreign_terminator(
    correlation_id: CorrelationId,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let cid = correlation_id;
    let foreign = CorrelationId::new(MISMATCHED_TERMINATOR_CORRELATION);
    let frames = vec![TestStreamEnvelope::terminator(foreign)];
    run_scripted_stream(frames, |mut client| async move {
        let request = TestStreamEnvelope::data(MessageId::new(99), cid, Payload::new(vec![]));
        let sent_cid = client.send_envelope(request).await.expect("send");
        let mut stream = client.receive_streaming::<TestStreamEnvelope>(sent_cid);

        match stream.next().await {
            Some(Err(ClientError::StreamCorrelationMismatch { expected, received })) => {
                assert_eq!(expected, Some(cid.get()), "expected sent correlation");
                assert_eq!(
                    received,
                    Some(foreign.get()),
                    "received terminator correlation"
                );
            }
            other => panic!("expected StreamCorrelationMismatch, got {other:?}"),
        }
        assert!(stream.is_terminated(), "the stream has ended");
        let further = stream.next().await;
        assert!(further.is_none(), "no items after the mismatch");
        drop(stream);

        Ok(())
    })
    .await?;
    Ok(())
}
