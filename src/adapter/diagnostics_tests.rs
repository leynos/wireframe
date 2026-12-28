//! Snapshot tests pinning the operator-facing diagnostics of the adapter.
//!
//! Compare error displays and ticket vocabulary with stored snapshots.
//! A separate check keeps peer-controlled source text out of debug logs.

use super::{
    AbandonCause,
    AdapterContractError,
    NativeConfigError,
    NativeSessionError,
    ResourceKind,
    ticket::OperationTicket,
};

/// A stand-in source error for the boxed error classes.
#[derive(Debug, thiserror::Error)]
#[error("bad frame")]
struct BadFrame;

/// A source error whose text stands in for peer-derived bytes.
#[derive(Debug, thiserror::Error)]
#[error("peer-payload-sentinel")]
struct PeerText;

/// Render every error family's `Display` output in a fixed order.
fn render_errors() -> String {
    let mut lines = Vec::new();
    for contract in [
        AdapterContractError::ActionAfterClose,
        AdapterContractError::DuplicateCompletion,
        AdapterContractError::UnknownOperation,
        AdapterContractError::ForeignSession,
    ] {
        lines.push(format!("contract: {contract}"));
    }
    for kind in [
        ResourceKind::InboundBytes,
        ResourceKind::OutboundBytes,
        ResourceKind::Actions,
        ResourceKind::PendingOperations,
        ResourceKind::FrameOrdinal,
        ResourceKind::SessionGenerations,
    ] {
        lines.push(format!("resource: {kind}"));
    }
    let session_errors = [
        NativeSessionError::malformed(BadFrame),
        NativeSessionError::adapter(BadFrame),
        NativeSessionError::Contract(AdapterContractError::ActionAfterClose),
        NativeSessionError::ResourceExhausted {
            kind: ResourceKind::InboundBytes,
        },
        NativeSessionError::Transport(std::io::Error::other("broken pipe")),
    ];
    for error in session_errors {
        lines.push(format!("session: {error}"));
    }
    lines.push(format!(
        "config: {}",
        NativeConfigError::PendingLimitTooLarge {
            limit: 99,
            maximum: 64,
        }
    ));
    lines.join("\n")
}

/// Render the non-error vocabulary operators filter logs on.
fn render_vocabulary() -> String {
    let ticket = OperationTicket::new(7, 3);
    let causes = [
        AbandonCause::Closed,
        AbandonCause::Cancelled,
        AbandonCause::ProcessingPanicked,
    ];
    let mut lines = vec![format!("ticket: {ticket:?}")];
    for cause in causes {
        lines.push(format!("cause: {cause} ({cause:?})"));
    }
    lines.join("\n")
}

#[test]
fn error_displays_are_stable() {
    insta::assert_snapshot!(render_errors());
}

#[test]
fn ticket_and_cause_vocabulary_is_stable() {
    insta::assert_snapshot!(render_vocabulary());
}

/// `Debug` is the bounded logging format: source text never appears, while
/// `Display` still carries it for callers.
#[test]
fn session_error_debug_omits_source_text() {
    let boxed = [
        NativeSessionError::malformed(PeerText),
        NativeSessionError::adapter(PeerText),
    ];
    for error in boxed {
        let debug = format!("{error:?}");
        assert!(
            !debug.contains("peer-payload-sentinel"),
            "Debug must not render source text: {debug}"
        );
        assert!(
            debug.contains("NativeSessionError { class: \"malformed\" }")
                || debug.contains("NativeSessionError { class: \"adapter\" }"),
            "Debug must name the class: {debug}"
        );
        assert!(
            error.to_string().contains("peer-payload-sentinel"),
            "Display must keep the source text"
        );
    }
    let transport = NativeSessionError::Transport(std::io::Error::other("peer-payload-sentinel"));
    let debug = format!("{transport:?}");
    assert!(!debug.contains("peer-payload-sentinel"), "{debug}");
    assert!(
        debug.contains("kind: Other"),
        "Debug must name the io kind: {debug}"
    );
    assert!(transport.to_string().contains("peer-payload-sentinel"));
}
