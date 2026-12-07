//! What the accept side knows about a connection before the application runs.
//!
//! [`crate::server::WireframeServer`] resolves the peer address and decodes a
//! typed preamble before the application sees the stream. [`ConnectionOrigin`]
//! is how both travel from the accept side to the connection's
//! [`ConnectionContext`](super::ConnectionContext), so a protocol whose opening
//! exchange selects per-connection behaviour does not need a side channel.
//!
//! The application graph is not generic over the preamble type, so the value
//! is carried type-erased and recovered by its concrete type. Wireframe never
//! interprets it. See
//! [ADR 027](https://github.com/leynos/wireframe/blob/main/docs/adrs/adr-0027-carry-the-decoded-preamble-into-the-connection-context.md).

use std::{any::Any, fmt, net::SocketAddr, sync::Arc};

/// Accept-side facts handed to one connection.
///
/// Grouped because they are produced together by the server's handshake and
/// consumed together when the connection's context is built. The default value
/// describes a connection with no accept side, such as an in-memory stream.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConnectionOrigin {
    /// Peer address of the accepted socket, when the transport reported one.
    pub(crate) peer_addr: Option<SocketAddr>,
    /// Preamble the success callback accepted, when a server decoded one.
    pub(crate) preamble: Option<DecodedPreamble>,
}

/// A successfully decoded and accepted preamble, owned by one connection.
///
/// The value is shared behind an [`Arc`] so the context that carries it stays
/// cheap to clone. Every clone belongs to the same connection, and the
/// preamble is dropped once the last of them goes with that connection.
#[derive(Clone)]
pub(crate) struct DecodedPreamble(Arc<dyn Any + Send + Sync>);

impl DecodedPreamble {
    /// Take ownership of a preamble the success callback accepted.
    ///
    /// The server's accept path constructs the carrier for a real connection.
    /// [`ConnectionView::with_preamble`](crate::app::ConnectionView::with_preamble)
    /// constructs one for a test, and `app` is present in Loom builds, so the
    /// constructor is too.
    pub(crate) fn new<P>(preamble: P) -> Self
    where
        P: Any + Send + Sync,
    {
        Self(Arc::new(preamble))
    }

    /// Borrow the preamble as `P`, or `None` when it is a different type.
    pub(crate) fn downcast_ref<P: Any>(&self) -> Option<&P> { self.0.downcast_ref::<P>() }
}

impl fmt::Debug for DecodedPreamble {
    /// Report only that a preamble is present.
    ///
    /// The value is the consumer's own type and may hold credentials, so its
    /// contents must not reach a log through a derived `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedPreamble").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    //! Type recovery and ownership of the carried preamble.

    use std::sync::Arc;

    use super::{ConnectionOrigin, DecodedPreamble};
    use crate::hooks::ConnectionContext;

    /// Preamble stand-in that reveals when its last owner has gone.
    struct Tracked(#[expect(dead_code, reason = "held only to observe the drop")] Arc<()>);

    #[test]
    fn recovers_the_preamble_by_its_own_type() {
        let carried = DecodedPreamble::new(7_u16);

        assert_eq!(carried.downcast_ref::<u16>(), Some(&7));
    }

    #[test]
    fn refuses_a_different_type() {
        let carried = DecodedPreamble::new(7_u16);

        assert_eq!(carried.downcast_ref::<u32>(), None);
    }

    #[test]
    fn drops_the_preamble_with_its_last_clone() {
        let witness = Arc::new(());
        let carried = DecodedPreamble::new(Tracked(Arc::clone(&witness)));
        let copy = carried.clone();

        drop(carried);
        assert_eq!(Arc::strong_count(&witness), 2, "a clone still owns it");
        drop(copy);
        assert_eq!(Arc::strong_count(&witness), 1, "the last clone frees it");
    }

    #[test]
    fn context_reports_the_preamble_its_origin_carried() {
        let context = ConnectionContext::from_origin(ConnectionOrigin {
            peer_addr: None,
            preamble: Some(DecodedPreamble::new(7_u16)),
        });

        assert_eq!(context.preamble::<u16>(), Some(&7));
        assert_eq!(context.preamble::<u32>(), None);
    }

    #[test]
    fn context_without_an_accept_side_reports_no_preamble() {
        let context = ConnectionContext::from_origin(ConnectionOrigin::default());

        assert_eq!(context.preamble::<u16>(), None);
        assert_eq!(context.peer_addr(), None);
    }

    #[test]
    fn context_clones_share_one_preamble() {
        let witness = Arc::new(());
        let context = ConnectionContext::from_origin(ConnectionOrigin {
            peer_addr: None,
            preamble: Some(DecodedPreamble::new(Tracked(Arc::clone(&witness)))),
        });
        let copy = context.clone();

        assert_eq!(Arc::strong_count(&witness), 2, "cloning must not copy it");
        drop(context);
        drop(copy);
        assert_eq!(Arc::strong_count(&witness), 1, "the connection frees it");
    }

    #[test]
    fn debug_output_hides_the_value() {
        let carried = DecodedPreamble::new(String::from("secret"));

        assert!(!format!("{carried:?}").contains("secret"));
    }
}
