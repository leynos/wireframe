//! Cleanup ordering when a connection driver panics while releasing work.
//!
//! The shared lifecycle must always finalize teardown after processing stops,
//! even when the driver's `finish` step panics. A processing panic, when
//! present, is the original failure and must be the one re-raised.

use std::{
    io,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bytes::Bytes;
use futures::{Future, FutureExt};
use tokio::io::{AsyncRead, AsyncWrite, duplex};
use tokio_util::sync::CancellationToken;

use crate::{
    adapter::AbandonCause,
    app::{
        Envelope,
        PreparedApp,
        WireframeApp,
        connection_lifecycle::{
            ConnectionDriver,
            LifecycleContext,
            ProcessInput,
            run_connection_lifecycle,
        },
    },
    close::DrainSignal,
    hooks::ConnectionOrigin,
    push::PushQueuesBuilder,
    serializer::BincodeSerializer,
    session::SessionRegistry,
};

/// Build an application whose teardown counts its runs.
async fn app_with_counting_teardown(
    calls: Arc<AtomicUsize>,
) -> PreparedApp<BincodeSerializer, (), Envelope> {
    let teardown_calls = Arc::clone(&calls);
    WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("build application")
        .on_connection_setup(|_| async {})
        .expect("register setup hook")
        .on_connection_teardown(move |()| {
            let counter = Arc::clone(&teardown_calls);
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
            })
        })
        .expect("register teardown hook")
        .prepare()
        .await
        .expect("prepare application")
}

/// Driver whose `finish` panics; processing always returns cleanly.
struct PanickingFinishDriver;

impl<C, W> ConnectionDriver<C, Bytes, W> for PanickingFinishDriver
where
    C: Send + 'static,
    W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    fn process<'a>(
        &'a mut self,
        _input: ProcessInput<'a, W, Bytes>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn finish(&mut self, _cause: AbandonCause) {
        panic!("driver finish boom");
    }
}

/// The lifecycle still finalizes teardown when the driver panics in `finish`,
/// and re-raises that driver panic afterwards.
#[tokio::test]
async fn driver_finish_panic_still_runs_teardown() {
    let calls = Arc::new(AtomicUsize::new(0));
    let prepared = app_with_counting_teardown(Arc::clone(&calls)).await;
    let push_queues: PushQueuesBuilder<Bytes> = PushQueuesBuilder::default();
    let registry: Arc<SessionRegistry<Bytes>> = Arc::new(SessionRegistry::new());
    let drain = DrainSignal::never();
    let shutdown = CancellationToken::new();
    let context = LifecycleContext::<'_, (), Bytes> {
        setup: prepared.on_connect.as_ref(),
        teardown: prepared.on_disconnect.as_deref(),
        push_queues: &push_queues,
        session_registry: &registry,
        drain: &drain,
        origin: ConnectionOrigin::default(),
    };
    let (client, server) = duplex(64);
    let mut driver = PanickingFinishDriver;
    let outcome = AssertUnwindSafe(run_connection_lifecycle(server, context, &mut driver))
        .catch_unwind()
        .await;
    drop(client);
    drop(shutdown);
    assert!(
        outcome.is_err(),
        "the driver panic must be re-raised after teardown"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "teardown must run once even when the driver panics in finish"
    );
}
