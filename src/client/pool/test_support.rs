//! Shared test support for client-pool bookkeeping modules.

use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bb8::Pool;
use tracing_subscriber::fmt::MakeWriter;

use super::{manager::WireframeConnectionManager, slot::PoolSlot, sync::lock_or_recover};
use crate::{
    client::{
        ClientCodecConfig,
        SocketOptions,
        connect_parts::ClientBuildParts,
        hooks::{LifecycleHooks, RequestHooks},
        tracing_config::TracingConfig,
    },
    serializer::BincodeSerializer,
};

/// Yield until the pool records at least `target` capacity waits.
pub(super) async fn wait_for_capacity_waits(
    observer: &crate::client::PoolTaskChurnObserver,
    target: u64,
    message: &str,
) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while observer.snapshot().capacity_waits < target {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect(message);
}

/// Yield until both the core and its by-value slot have dropped.
pub(super) async fn wait_for_core_drops(drops: &Arc<AtomicUsize>, expected: usize, message: &str) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while drops.load(Ordering::Acquire) != expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect(message);
}

/// Build a slot without connecting; `build_unchecked` creates its pool lazily.
pub(super) fn test_pool_slot(
    max_in_flight: usize,
    idle_timeout: Duration,
) -> PoolSlot<BincodeSerializer, (), ()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], 1));
    let parts = ClientBuildParts {
        serializer: BincodeSerializer,
        codec: ClientCodecConfig::default(),
        socket_options: SocketOptions::default(),
        preamble_config: None,
        preamble_timeout: Some(crate::preamble::DEFAULT_PREAMBLE_TIMEOUT),
        lifecycle_hooks: LifecycleHooks::default(),
        request_hooks: RequestHooks::default(),
        tracing_config: TracingConfig::default(),
        fragmentation: None,
        message_assembler: None,
        envelope_ops: None,
    };
    let pool = Pool::builder()
        .max_size(1)
        .build_unchecked(WireframeConnectionManager::new(addr, parts));
    PoolSlot::new(pool, max_in_flight, idle_timeout)
}

/// Test-only lifetime witness shared by one core and its slots.
pub(super) struct DropProbe(Arc<AtomicUsize>);

impl DropProbe {
    /// Count one owner releasing its probed value.
    pub(super) fn new(drops: Arc<AtomicUsize>) -> Self { Self(drops) }
}

impl Drop for DropProbe {
    fn drop(&mut self) { self.0.fetch_add(1, Ordering::AcqRel); }
}

#[derive(Clone)]
pub(super) struct CaptureWriter {
    captured: Arc<Mutex<Vec<u8>>>,
}

impl CaptureWriter {
    pub(super) fn new(captured: Arc<Mutex<Vec<u8>>>) -> Self { Self { captured } }
}

impl<'a> MakeWriter<'a> for CaptureWriter {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer { self.clone() }
}

impl io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock_or_recover(&self.captured).extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
