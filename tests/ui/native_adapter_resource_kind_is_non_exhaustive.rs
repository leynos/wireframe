//! `ResourceKind` requires a wildcard arm downstream.
//!
//! `ResourceKind` is `#[non_exhaustive]` so a later kind can be added without
//! a breaking change. A downstream match over today's variants must therefore
//! be rejected.
use wireframe::adapter::ResourceKind;

fn describe_kind(kind: ResourceKind) -> &'static str {
    match kind {
        ResourceKind::InboundBytes => "inbound bytes",
        ResourceKind::OutboundBytes => "outbound bytes",
        ResourceKind::Actions => "actions",
        ResourceKind::PendingOperations => "pending operations",
        ResourceKind::FrameOrdinal => "frame ordinal",
        ResourceKind::SessionGenerations => "session generations",
    }
}

fn main() {
    let _ = describe_kind;
}
