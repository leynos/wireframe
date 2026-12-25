//! The accept-side spawner hands the handshaken stream to a `ConnectionService`.
//!
//! `EP-M1` requires the spawner to hold only an erased service. These tests
//! install a stub service that records its calls and prove the spawner invokes
//! it exactly once with the accepted stream and the accept-side context.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::future::BoxFuture;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_util::task::TaskTracker;

use super::{
    ActiveConnection,
    ConnectionService,
    ConnectionServiceContext,
    ConnectionStop,
    ConnectionTask,
    PreambleHooks,
    RewindStream,
    spawn_connection_task,
};
use crate::server::connection_service::sealed;

/// Shared recorder for one stub service.
#[derive(Clone, Debug, Default)]
struct CallLog(Arc<Mutex<Vec<String>>>);

impl CallLog {
    /// Append one recorded event.
    fn push(&self, event: impl Into<String>) {
        let mut events = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        events.push(event.into());
    }

    /// Return a copy of every recorded event.
    fn snapshot(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Stub service that records each `serve` call, the context it received, and
/// the bytes it read from the stream.
#[derive(Clone, Debug)]
struct RecordingService {
    /// Shared call recorder.
    log: CallLog,
}

impl sealed::Sealed for RecordingService {}

impl ConnectionService for RecordingService {
    fn serve(
        &self,
        mut stream: RewindStream<TcpStream>,
        context: ConnectionServiceContext,
    ) -> BoxFuture<'_, io::Result<()>> {
        let log = self.log.clone();
        Box::pin(async move {
            let peer_known = context.origin.peer_addr.is_some();
            let stopping = context.stop.shutdown.is_cancelled();
            log.push(format!("serve:peer={peer_known}:stopping={stopping}"));
            let mut buf = [0_u8; 4];
            match stream.read_exact(&mut buf).await {
                Ok(_) => log.push(format!("read:{}", String::from_utf8_lossy(&buf))),
                Err(error) => log.push(format!("read-error:{}", error.kind())),
            }
            Ok(())
        })
    }
}

/// Connect one client, accept it, and spawn the stub service task.
async fn spawn_stub_connection(log: CallLog) -> io::Result<(TcpStream, TaskTracker)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let client = TcpStream::connect(addr).await?;
    let (stream, _) = listener.accept().await?;
    let tracker = TaskTracker::new();
    let service: Arc<dyn ConnectionService> = Arc::new(RecordingService { log });
    spawn_connection_task(
        ConnectionTask {
            stream,
            service,
            hooks: PreambleHooks::<()>::default(),
            connection: ActiveConnection::new(),
            stop: ConnectionStop::default(),
        },
        &tracker,
    );
    Ok((client, tracker))
}

/// Wait until the stub service has recorded a read event, or fail on timeout.
async fn wait_for_read(log: &CallLog) -> io::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !log.snapshot().iter().any(|event| event == "read:ping") {
        if tokio::time::Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "service was not called: {:?}",
                log.snapshot()
            )));
        }
        sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// The spawner calls the erased service once with the accepted stream and a
/// context carrying the peer-derived origin and the server's stop signals.
#[tokio::test]
async fn spawner_calls_the_erased_service_once() -> io::Result<()> {
    let log = CallLog::default();
    let (mut client, tracker) = spawn_stub_connection(log.clone()).await?;
    client.write_all(b"ping").await?;
    client.flush().await?;

    wait_for_read(&log).await?;
    drop(client);
    tracker.close();
    timeout(Duration::from_secs(5), tracker.wait())
        .await
        .map_err(|_| io::Error::other("tracker did not drain"))?;
    let events = log.snapshot();
    let serves: Vec<_> = events
        .iter()
        .filter(|event| event.starts_with("serve:"))
        .collect();
    if serves != vec![&"serve:peer=true:stopping=false".to_owned()] {
        return Err(io::Error::other(format!(
            "expected exactly one serve call with an accept context, got {events:?}"
        )));
    }
    if !events.iter().any(|event| event == "read:ping") {
        return Err(io::Error::other(format!(
            "service did not read the peer payload: {events:?}"
        )));
    }
    Ok(())
}
