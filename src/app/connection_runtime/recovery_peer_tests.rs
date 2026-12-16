//! Recovery diagnostics keep the accepted peer address when setup replaces the
//! connection context.
//!
//! Protocol setup receives the context mutably, so a hook may overwrite it
//! wholesale. The accepted address must therefore be captured from the origin
//! before setup runs; otherwise a later codec-error recovery would name no peer
//! or another connection's peer.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use tokio::{
    io::{AsyncWriteExt, duplex},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    app::{
        Envelope,
        WireframeApp,
        inbound_handler::{ConnectionProcessingContext, process_connection},
    },
    close::DrainSignal,
    codec::{CodecError, CodecErrorContext, RecoveryPolicy, RecoveryPolicyHook},
    hooks::{ConnectionContext, ConnectionOrigin, WireframeProtocol},
    push::PushHandle,
    serializer::BincodeSerializer,
    test_helpers::{BadCodec, BadFrame},
};

/// Address the accept side is imagined to have resolved.
const ACCEPTED_PEER: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 41_000);

/// Protocol whose setup replaces the context, as an application hook may.
struct ContextReplacingProtocol;

impl WireframeProtocol for ContextReplacingProtocol {
    type Frame = BadFrame;
    type ProtocolError = ();

    fn on_connection_setup(&self, _handle: PushHandle<BadFrame>, ctx: &mut ConnectionContext) {
        *ctx = ConnectionContext::default();
    }
}

/// Recovery hook that records the peer address each decision was given.
#[derive(Clone, Default)]
struct PeerRecordingHook(Arc<Mutex<Vec<Option<SocketAddr>>>>);

impl PeerRecordingHook {
    /// Return the addresses observed so far.
    fn observed(&self) -> Vec<Option<SocketAddr>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl RecoveryPolicyHook for PeerRecordingHook {
    fn recovery_policy(&self, _error: &CodecError, ctx: &CodecErrorContext) -> RecoveryPolicy {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(ctx.peer_address);
        RecoveryPolicy::Drop
    }

    fn quarantine_duration(&self, _error: &CodecError, _ctx: &CodecErrorContext) -> Duration {
        Duration::ZERO
    }
}

/// Borrow the prepared application as the runtime's processing context.
fn context<'a>(
    prepared: &'a crate::app::PreparedApp<BincodeSerializer, (), Envelope, BadCodec>,
    shutdown: &'a CancellationToken,
    drain: &'a DrainSignal,
    origin: ConnectionOrigin,
) -> ConnectionProcessingContext<'a, BincodeSerializer, (), Envelope, BadCodec> {
    ConnectionProcessingContext {
        routes: &prepared.routes,
        streaming_routes: &prepared.streaming_routes,
        fallback: prepared.fallback.as_ref(),
        serializer: prepared.serializer.as_ref(),
        codec: &prepared.codec,
        on_connect: prepared.on_connect.as_ref(),
        on_disconnect: prepared.on_disconnect.as_deref(),
        message_assembler: prepared.message_assembler.as_deref(),
        fragmentation: prepared.fragmentation,
        protocol_hooks: prepared.protocol_hooks(),
        memory_budgets: prepared.memory_budgets,
        message_assembly: prepared.message_assembly,
        read_timeout_ms: prepared.read_timeout_ms,
        inactivity: prepared.inactivity,
        shutdown,
        drain,
        push_queues: prepared.push_queues(),
        session_registry: Arc::clone(&prepared.session_registry),
        origin,
        recovery_hook: prepared.recovery_hook.as_deref(),
        recovery_config: prepared.recovery_config.clone(),
    }
}

/// A codec failure after setup replaced the context still names the accepted
/// peer.
#[tokio::test]
async fn recovery_reports_the_accepted_peer_after_setup_replaces_the_context() {
    let hook = PeerRecordingHook::default();
    let prepared = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("build application")
        .with_codec(BadCodec)
        .with_protocol(ContextReplacingProtocol)
        .with_recovery_hook(hook.clone())
        .prepare()
        .await
        .expect("prepare application");

    let shutdown = CancellationToken::new();
    let drain = DrainSignal::default();
    let origin = ConnectionOrigin {
        peer_addr: Some(ACCEPTED_PEER),
        preamble: None,
    };
    let (mut client, server) = duplex(64);
    client.write_all(&[1]).await.expect("write malformed frame");
    client.shutdown().await.expect("close client");

    let _outcome = timeout(
        Duration::from_secs(5),
        process_connection(server, context(&prepared, &shutdown, &drain, origin)),
    )
    .await
    .expect("connection should finish");

    // The hook chooses Drop, so the loop may continue past the failure; the
    // assertion below is what this test is about.
    assert_eq!(
        hook.observed(),
        vec![Some(ACCEPTED_PEER)],
        "recovery must report the address the accept side resolved"
    );
}
