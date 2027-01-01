//! Fragment rejection tests for malformed and out-of-order fragments.
//!
//! Verifies that the fragment transport layer correctly rejects invalid fragment
//! sequences and prevents them from reaching the application handler.

use std::time::Duration;

use rstest::rstest;
use tokio::{sync::mpsc, time::timeout};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Envelope, Packet, PacketParts},
    fragment::{FRAGMENT_MAGIC, FragmentationConfig, Fragmenter},
    test_helpers::ServerTaskGuard,
};

use crate::fragment_helpers::{
    CORRELATION,
    ROUTE_ID,
    TestError,
    TestResult,
    fragment_envelope,
    fragmentation_config,
    make_app,
    run_against_server,
    send_envelopes,
    spawn_app,
};

/// Test setup holding client, server, fragments, and receiver channel.
struct FragmentRejectionSetup {
    client: Framed<tokio::io::DuplexStream, LengthDelimitedCodec>,
    server: ServerTaskGuard<std::io::Result<()>>,
    fragments: Vec<Envelope>,
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
}

impl FragmentRejectionSetup {
    /// Create a new rejection test setup with the given fragment mutator.
    fn new(
        capacity: usize,
        config: FragmentationConfig,
        fragment_mutator: impl FnOnce(Vec<Envelope>) -> TestResult<Vec<Envelope>>,
    ) -> TestResult<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        let app = make_app(capacity, config, &tx)?;
        let (client, server) = spawn_app(app);
        let fragmenter = Fragmenter::new(config.fragment_payload_cap);

        let payload = vec![1_u8; 800];
        let request = Envelope::new(ROUTE_ID, CORRELATION, payload);
        let fragments = fragment_mutator(fragment_envelope(&request, &fragmenter)?)?;

        Ok(Self {
            client,
            server,
            fragments,
            rx,
        })
    }
}

/// Execute a fragment rejection test with the given mutator.
async fn test_fragment_rejection<F>(fragment_mutator: F, rejection_message: &str) -> TestResult
where
    F: FnOnce(Vec<Envelope>) -> TestResult<Vec<Envelope>>,
{
    let buffer_capacity = 512;
    let config = fragmentation_config(buffer_capacity)?;
    let FragmentRejectionSetup {
        mut client,
        server,
        fragments,
        mut rx,
    } = FragmentRejectionSetup::new(buffer_capacity, config, fragment_mutator)?;

    run_against_server(server, async {
        send_envelopes(&mut client, &fragments).await?;
        tokio::io::AsyncWriteExt::shutdown(client.get_mut()).await?;

        if let Ok(Some(_)) = timeout(Duration::from_millis(200), rx.recv()).await {
            return Err(TestError::Assertion(rejection_message.to_owned()));
        }
        drop(client);
        Ok::<_, TestError>(())
    })
    .await?;

    Ok(())
}

/// Type alias for fragment mutator functions.
type FragmentMutator = fn(Vec<Envelope>) -> TestResult<Vec<Envelope>>;

/// Mutate fragments by swapping the first two (out-of-order delivery).
fn mutate_out_of_order(mut fragments: Vec<Envelope>) -> TestResult<Vec<Envelope>> {
    if fragments.len() < 2 {
        return Err(TestError::Setup("expected at least two fragments"));
    }

    fragments.swap(0, 1);
    Ok(fragments)
}

/// Mutate fragments by truncating the header of the first fragment.
fn mutate_malformed_header(mut fragments: Vec<Envelope>) -> TestResult<Vec<Envelope>> {
    let parts = fragments
        .first()
        .cloned()
        .ok_or(TestError::Setup(
            "fragmenter must produce at least one fragment",
        ))?
        .into_parts();
    let mut payload = parts.clone().into_payload();
    if !payload.starts_with(FRAGMENT_MAGIC) {
        return Err(TestError::Assertion(
            "expected fragment to start with marker".into(),
        ));
    }
    let truncate_len = FRAGMENT_MAGIC.len() + 2;
    if payload.len() > truncate_len {
        payload.truncate(truncate_len);
    } else {
        while payload.len() < truncate_len {
            payload.push(0);
        }
    }
    if let Some(first) = fragments.first_mut() {
        *first = Envelope::from_parts(PacketParts::new(
            parts.id(),
            parts.correlation_id(),
            payload,
        ));
    } else {
        return Err(TestError::Setup("fragment list unexpectedly empty"));
    }
    fragments.truncate(1);
    Ok(fragments)
}

#[rstest]
#[case::out_of_order(
    mutate_out_of_order,
    "handler should not receive out-of-order fragments"
)]
#[case::malformed(mutate_malformed_header, "malformed fragment header is rejected")]
#[tokio::test]
async fn fragment_rejection_cases(
    #[case] mutator: FragmentMutator,
    #[case] rejection_message: &str,
) -> TestResult {
    test_fragment_rejection(mutator, rejection_message).await
}
