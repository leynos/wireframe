//! Shared request builders for streaming helper tests.

use futures::TryStreamExt;

use super::streaming_infra::{
    CorrelationId,
    MessageId,
    Payload,
    TestStreamEnvelope,
    run_scripted_stream,
};
use crate::{
    client::{ClientError, StreamingResponseExt},
    testkit::TestResult,
};

pub(super) fn build_request(correlation_id: CorrelationId) -> TestStreamEnvelope {
    TestStreamEnvelope::data(MessageId::new(99), correlation_id, Payload::new(vec![]))
}

pub(super) async fn collect_typed_items<F>(
    cid: CorrelationId,
    frames: Vec<TestStreamEnvelope>,
    mapper: F,
) -> TestResult<Vec<Vec<u8>>>
where
    F: FnMut(TestStreamEnvelope) -> Result<Option<Vec<u8>>, ClientError> + Send + Unpin + 'static,
{
    run_scripted_stream(frames, |mut client| async move {
        let items: Vec<Vec<u8>> = client
            .call_streaming(build_request(cid))
            .await?
            .typed_with(mapper)
            .try_collect()
            .await?;
        Ok(items)
    })
    .await
}
