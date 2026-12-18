//! Cross-connection sharing proofs for the prepared application root.
//!
//! Two connections interleave the fragments of one message key, so each
//! connection's reassembly state must stay its own while both connections
//! reach the one prepared serializer and the one prepared assembler.

use std::{
    error::Error,
    panic::{AssertUnwindSafe, resume_unwind},
    sync::Arc,
    time::Duration,
};

use futures::FutureExt;
use tokio::{
    io::{AsyncWriteExt, duplex},
    sync::mpsc,
    time::{sleep, timeout},
};
use wireframe::{
    app::{Envelope, Handler, PreparedApp, WireframeApp},
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    message_assembler::{FrameSequence, MessageKey},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{JoinOutcome, ServerTaskGuard, continuation_frame_payload, first_frame_payload},
};
use wireframe_testing::TestResult;

use super::{
    build_frame,
    fallible_check_equal::check_equal,
    ownership_support::{
        ASSEMBLER_ID,
        CallRecorder,
        DropLedger,
        ProbeAssembler,
        ProbeSerializer,
        SERIALIZER_ID,
        sorted,
    },
};

/// Wait until a recorder has observed at least `expected` calls.
async fn wait_for_calls(recorder: &CallRecorder, expected: usize) -> TestResult<()> {
    timeout(Duration::from_secs(2), async {
        while recorder.calls() < expected {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| format!("probe was not called {expected} times"))?;
    Ok(())
}

/// Two clients' pipes while they interleave one message: A then B, B then A.
struct Interleaved {
    /// Client side of the first connection.
    client_a: tokio::io::DuplexStream,
    /// Client side of the second connection.
    client_b: tokio::io::DuplexStream,
    /// Assembled payloads in the order the handler delivered them.
    received: mpsc::UnboundedReceiver<Vec<u8>>,
    /// Task driving the first connection.
    task_a: ServerTaskGuard<()>,
    /// Task driving the second connection.
    task_b: ServerTaskGuard<()>,
}

impl Interleaved {
    /// Drive both connections through one complete two-fragment message each.
    ///
    /// The fragments alternate deliberately — A's first, B's first, A's last,
    /// B's last — so each connection's reassembly state must be its own while
    /// both connections reach the one prepared assembler.
    async fn exchange_fragments(
        &mut self,
        assembler: &CallRecorder,
    ) -> TestResult<(Vec<u8>, Vec<u8>)> {
        let key = MessageKey::from(9);
        let sequence = FrameSequence(1);

        self.client_a
            .write_all(&build_frame(
                1,
                first_frame_payload(key, b"one", false, Some(6))?,
            )?)
            .await?;
        wait_for_calls(assembler, 1).await?;
        self.client_b
            .write_all(&build_frame(
                1,
                first_frame_payload(key, b"red", false, Some(6))?,
            )?)
            .await?;
        wait_for_calls(assembler, 2).await?;

        self.client_a
            .write_all(&build_frame(
                1,
                continuation_frame_payload(key, sequence, b"two", true)?,
            )?)
            .await?;
        let payload_a = recv_payload(&mut self.received).await?;
        self.client_b
            .write_all(&build_frame(
                1,
                continuation_frame_payload(key, sequence, b"blu", true)?,
            )?)
            .await?;
        let payload_b = recv_payload(&mut self.received).await?;
        Ok((payload_a, payload_b))
    }

    /// Close both clients and await both connection tasks.
    ///
    /// Every shutdown and join is attempted before any failure is returned, so
    /// a failure on one connection cannot leave the other task unjoined.
    async fn finish(self) -> TestResult<()> {
        let Self {
            mut client_a,
            mut client_b,
            task_a,
            task_b,
            ..
        } = self;
        let shutdown_a = client_a.shutdown().await;
        let shutdown_b = client_b.shutdown().await;
        let join_a = finish_connection(task_a).await;
        let join_b = finish_connection(task_b).await;
        shutdown_a?;
        shutdown_b?;
        join_a?;
        join_b
    }
}

/// One prepared root plus the recorders that observe its shared components.
struct ProbedRoot {
    /// Shared root both connections are driven from.
    root: Arc<PreparedApp<ProbeSerializer, (), Envelope>>,
    /// Recorder attached to the one prepared serializer.
    serializer_recorder: CallRecorder,
    /// Recorder attached to the one prepared assembler.
    assembler_recorder: CallRecorder,
}

/// Build one prepared root whose serializer and assembler are probes.
async fn prepare_probed_root(
    handler: Handler<Envelope>,
    ledger: &DropLedger,
) -> TestResult<ProbedRoot> {
    let serializer = ProbeSerializer::new(SERIALIZER_ID, ledger.clone());
    let assembler = ProbeAssembler::new(ASSEMBLER_ID, ledger.clone());
    let serializer_recorder = serializer.recorder();
    let assembler_recorder = assembler.recorder();
    let prepared = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .serializer(serializer)
        .with_message_assembler(assembler)
        .route(1, handler)?
        .prepare()
        .await
        .map_err(|error| -> Box<dyn Error + Send + Sync> { Box::new(error) })?;
    Ok(ProbedRoot {
        root: Arc::new(prepared),
        serializer_recorder,
        assembler_recorder,
    })
}

/// Two connections interleave the same message key on one assembler.
#[tokio::test]
async fn overlapping_connections_share_one_assembler_and_serializer() -> TestResult<()> {
    let ledger = DropLedger::default();
    let (payload_sender, received) = mpsc::unbounded_channel::<Vec<u8>>();
    let handler: Handler<Envelope> = Arc::new(move |envelope: &Envelope, _| {
        let payload = envelope.payload_bytes().to_vec();
        let reply = payload_sender.clone();
        Box::pin(async move {
            drop(reply.send(payload));
        })
    });

    let ProbedRoot {
        root,
        serializer_recorder,
        assembler_recorder,
    } = prepare_probed_root(handler, &ledger).await?;

    let (client_a, server_a) = duplex(4096);
    let (client_b, server_b) = duplex(4096);
    let task_a = spawn_connection(Arc::clone(&root), server_a);
    let task_b = spawn_connection(Arc::clone(&root), server_b);
    let mut interleaved = Interleaved {
        client_a,
        client_b,
        received,
        task_a,
        task_b,
    };
    let exchange = AssertUnwindSafe(interleaved.exchange_fragments(&assembler_recorder))
        .catch_unwind()
        .await;
    let finish = interleaved.finish().await;
    let (payload_a, payload_b) = match exchange {
        Ok(Ok(pair)) => {
            finish?;
            pair
        }
        Ok(Err(error)) => {
            let _cleanup = finish;
            return Err(error);
        }
        Err(payload) => {
            let _cleanup = finish;
            resume_unwind(payload);
        }
    };

    assert_interleaved_payloads(&payload_a, &payload_b)?;
    assert_shared_probes(&assembler_recorder, &serializer_recorder)?;

    drop(root);
    assert_released_once(&ledger)?;
    Ok(())
}

/// Assert each connection assembled its own payload.
fn assert_interleaved_payloads(payload_a: &[u8], payload_b: &[u8]) -> TestResult<()> {
    check_equal(
        payload_a,
        &b"onetwo".to_vec(),
        "connection A assembled its message",
    )?;
    Ok(check_equal(
        payload_b,
        &b"redblu".to_vec(),
        "connection B assembled its message",
    )?)
}

/// Assert both connections reached the one prepared assembler and serializer.
fn assert_shared_probes(assembler: &CallRecorder, serializer: &CallRecorder) -> TestResult<()> {
    let parsed_all_fragments = assembler.calls() >= 4;
    check_equal(
        &parsed_all_fragments,
        &true,
        "both connections should parse their first and final fragments",
    )?;
    let one_assembler = assembler.single_address().is_some();
    check_equal(
        &one_assembler,
        &true,
        "every connection should reach the one prepared assembler",
    )?;
    let one_serializer = serializer.single_address().is_some();
    Ok(check_equal(
        &one_serializer,
        &true,
        "every connection should reach the one prepared serializer",
    )?)
}

/// Assert dropping the root released both probed components once.
fn assert_released_once(ledger: &DropLedger) -> TestResult<()> {
    Ok(check_equal(
        &sorted(ledger.dropped()),
        &sorted(vec![SERIALIZER_ID, ASSEMBLER_ID]),
        "dropping the root should release the serializer and assembler once",
    )?)
}

/// Spawn one connection task that owns a clone of the shared root.
pub(super) fn spawn_connection<S, C>(
    root: Arc<PreparedApp<S, C, Envelope>>,
    stream: tokio::io::DuplexStream,
) -> ServerTaskGuard<()>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    C: Send + 'static,
    Envelope: DecodeWith<S> + EncodeWith<S>,
{
    ServerTaskGuard::new(tokio::spawn(async move {
        root.handle_connection(stream).await;
    }))
}

/// Receive one assembled payload with a bounded wait.
async fn recv_payload(receiver: &mut mpsc::UnboundedReceiver<Vec<u8>>) -> TestResult<Vec<u8>> {
    timeout(Duration::from_secs(2), receiver.recv())
        .await
        .map_err(|_| "assembled payload did not arrive")?
        .ok_or_else(|| "handler channel closed".into())
}

/// Await a connection task and surface a panic or timeout as a test error.
pub(super) async fn finish_connection(task: ServerTaskGuard<()>) -> TestResult<()> {
    match task.join_within(Duration::from_secs(2)).await {
        JoinOutcome::Finished(()) => Ok(()),
        JoinOutcome::Failed(error) => Err(format!("connection task failed: {error}").into()),
        JoinOutcome::TimedOut => Err("connection task did not finish".into()),
    }
}
