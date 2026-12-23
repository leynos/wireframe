//! Property coverage for buffered-route selection.
//!
//! The selector decides which service answers one buffered message. These
//! properties hold for arbitrary identifier values, route tables, and fallback
//! presence, so they catch a lookup that keys on the wrong value or loses the
//! incoming identifier on the fallback path. Fixed regression cases stay in
//! `builder::routing_tests`, where they read as examples.

use std::{collections::HashMap, sync::Arc};

use proptest::prelude::*;

use super::{BufferedRoute, select_buffered_route};
use crate::{
    app::{Envelope, Handler, ResponseHandler},
    middleware::HandlerService,
    response::Response,
};

/// Identifier space kept small so collisions and hits are both common.
const ID_BOUND: u32 = 8;

/// A response handler that replies with an empty response.
fn empty_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_, _| Box::pin(async { Response::Empty }))
}

/// Build one registered service for `id`.
fn registered(id: u32) -> HandlerService<Envelope> {
    let handler: Handler<Envelope> = Arc::new(|_, _| Box::pin(async {}));
    HandlerService::new(id, handler)
}

/// Build a route table from the distinct identifiers in `ids`.
fn route_table(ids: &[u32]) -> HashMap<u32, HandlerService<Envelope>> {
    ids.iter().copied().map(|id| (id, registered(id))).collect()
}

proptest! {
    /// A registered identifier always wins and keeps its own service identity.
    #[test]
    fn a_registered_identifier_selects_its_own_service(
        registered_ids in prop::collection::vec(0_u32..ID_BOUND, 1..6),
        incoming in 0_u32..ID_BOUND,
    ) {
        let routes = route_table(&registered_ids);
        let fallback = empty_handler();
        let selected = select_buffered_route(&routes, Some(&fallback), incoming);

        if let Some(expected) = routes.get(&incoming) {
            let registered = selected.expect("a registered identifier must select");
            prop_assert!(registered.is_registered(), "a registered route must win");
            prop_assert_eq!(registered.service().id(), expected.id());
        } else {
            let unmatched = selected.expect("a fallback must answer an unregistered id");
            prop_assert!(!unmatched.is_registered(), "an unregistered id must use the fallback");
            prop_assert_eq!(
                unmatched.service().id(),
                incoming,
                "the fallback service must carry the incoming identifier"
            );
        }
    }

    /// With no fallback, only a registered identifier produces a selection.
    #[test]
    fn a_missing_fallback_yields_none_for_unregistered_identifiers(
        registered_ids in prop::collection::vec(0_u32..ID_BOUND, 0..6),
        incoming in 0_u32..ID_BOUND,
    ) {
        let routes = route_table(&registered_ids);
        let selected = select_buffered_route(&routes, None, incoming);

        prop_assert_eq!(
            selected.is_some(),
            routes.contains_key(&incoming),
            "a selection exists exactly when the identifier is registered"
        );
        if let Some(registered) = selected {
            prop_assert!(registered.is_registered());
            prop_assert_eq!(registered.service().id(), incoming);
        }
    }

    /// A registered identifier anywhere in the `u32` range wins.
    #[test]
    fn a_registered_identifier_wins_across_the_identifier_range(
        incoming in any::<u32>(),
        extra_ids in prop::collection::vec(any::<u32>(), 0..6),
    ) {
        let mut routes = route_table(&extra_ids);
        routes.insert(incoming, registered(incoming));
        let fallback = empty_handler();
        let selection = select_buffered_route(&routes, Some(&fallback), incoming)
            .expect("the registered identifier must select");
        prop_assert!(selection.is_registered(), "a registered route must win");
        prop_assert_eq!(selection.service().id(), incoming);
    }

    /// An unregistered identifier anywhere in the `u32` range uses the
    /// fallback.
    #[test]
    fn an_unregistered_identifier_uses_the_fallback_across_the_identifier_range(
        registered_ids in prop::collection::vec(any::<u32>(), 0..6),
        incoming in any::<u32>(),
    ) {
        let mut routes = route_table(&registered_ids);
        routes.remove(&incoming);
        let fallback = empty_handler();
        let selection = select_buffered_route(&routes, Some(&fallback), incoming)
            .expect("the fallback must answer");
        prop_assert!(
            !selection.is_registered(),
            "an unregistered id must use the fallback"
        );
        prop_assert_eq!(selection.service().id(), incoming);
    }

    /// A fallback selection is built per dispatch, not shared between calls.
    #[test]
    fn each_fallback_selection_carries_its_own_incoming_identifier(
        incoming in 0_u32..ID_BOUND,
        other in 0_u32..ID_BOUND,
    ) {
        let routes: HashMap<u32, HandlerService<Envelope>> = HashMap::new();
        let fallback = empty_handler();
        let first: BufferedRoute<'_, Envelope> =
            select_buffered_route(&routes, Some(&fallback), incoming)
                .expect("the fallback must answer");
        let second = select_buffered_route(&routes, Some(&fallback), other)
            .expect("the fallback must answer");

        prop_assert_eq!(first.service().id(), incoming);
        prop_assert_eq!(second.service().id(), other);
    }
}
