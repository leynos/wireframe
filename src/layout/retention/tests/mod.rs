//! Check layout storage ownership across nested budgets and retained views.
//! These tests exercise the parent `retention` module's `LayoutBudget` and
//! `Reservation` behaviour, including cleanup when operations are cancelled.

use std::{
    future::{Future, pending},
    num::NonZeroUsize,
    task::{Context, Poll, Waker},
};

use super::{ChargedBytes, LayoutBudget, LayoutError};

mod ledger;

fn nonzero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("test limits are non-zero")
}

#[test]
fn nested_reservations_obey_each_ancestor_and_roll_back_on_refusal() {
    let host = LayoutBudget::new(nonzero(10), nonzero(4));
    let connection = host
        .child(nonzero(10), nonzero(3))
        .expect("child fits parent");
    let stage = connection
        .child(nonzero(10), nonzero(2))
        .expect("stage fits parent");
    let held = host.reserve(7, 1).expect("host admits initial use");

    assert!(
        matches!(stage.reserve(4, 1), Err(LayoutError::Limit)),
        "stage reservation must respect the host's existing charge"
    );
    drop(held);

    let boundary = stage
        .reserve(10, 2)
        .expect("dropped reservation freed every ancestor");
    assert!(
        matches!(stage.reserve(1, 1), Err(LayoutError::Limit)),
        "reservation must stop at the item threshold"
    );
    drop(boundary);
    assert!(
        stage.reserve(10, 2).is_ok(),
        "dropping the last reservation must restore the full budget"
    );
}

#[test]
fn dropping_a_pending_future_releases_its_reservation() {
    let budget = LayoutBudget::new(nonzero(4), nonzero(1));
    let future_budget = budget.clone();
    let mut future = Box::pin(async move {
        let _reservation = future_budget.reserve(4, 1)?;
        pending::<()>().await;
        Ok::<(), LayoutError>(())
    });
    let mut context = Context::from_waker(Waker::noop());

    assert!(
        matches!(future.as_mut().poll(&mut context), Poll::Pending),
        "future must hold its reservation while suspended"
    );
    assert!(
        matches!(budget.reserve(1, 0), Err(LayoutError::Limit)),
        "suspended future must retain its byte charge"
    );

    drop(future);
    assert!(
        budget.reserve(4, 1).is_ok(),
        "cancelling the future must release its reservation"
    );
}

#[test]
fn child_limits_cannot_exceed_the_parent_policy() {
    let host = LayoutBudget::new(nonzero(8), nonzero(3));

    assert!(
        matches!(host.child(nonzero(9), nonzero(3)), Err(LayoutError::Limit)),
        "child byte limit must not exceed parent policy"
    );
    assert!(
        matches!(host.child(nonzero(8), nonzero(4)), Err(LayoutError::Limit)),
        "child item limit must not exceed parent policy"
    );
}

#[test]
fn live_child_scopes_consume_parent_items_until_dropped() {
    let host = LayoutBudget::new(nonzero(8), nonzero(1));
    let child = host
        .child(nonzero(8), nonzero(1))
        .expect("one child fits the host item budget");

    assert!(
        matches!(host.child(nonzero(8), nonzero(1)), Err(LayoutError::Limit)),
        "a one-item host must reject a sibling while the first child is live"
    );
    assert!(
        matches!(child.child(nonzero(8), nonzero(1)), Err(LayoutError::Limit)),
        "a nested scope must also respect the exhausted host ancestor"
    );

    drop(child);
    let replacement = host
        .child(nonzero(8), nonzero(1))
        .expect("dropping the child must release its parent item");
    drop(replacement);
    assert!(
        host.reserve(0, 1).is_ok(),
        "dropping the replacement must restore the host item"
    );
}

#[test]
fn reservation_keeps_its_child_scope_charge_alive() {
    let host = LayoutBudget::new(nonzero(8), nonzero(2));
    let child = host
        .child(nonzero(8), nonzero(2))
        .expect("child fits the host item budget");
    let reservation = child.reserve(1, 1).expect("child admits one item");
    drop(child);

    assert!(
        matches!(host.child(nonzero(8), nonzero(2)), Err(LayoutError::Limit)),
        "a reservation must keep its child scope charged after the budget is dropped"
    );

    drop(reservation);
    let replacement = host
        .child(nonzero(8), nonzero(2))
        .expect("dropping the last reservation must release the child scope charge");
    drop(replacement);
}

#[test]
fn child_scope_id_exhaustion_releases_the_parent_charge() {
    let host = LayoutBudget::new(nonzero(8), nonzero(1));
    super::lock(&host.scope.ledger).next_scope_id = usize::MAX;

    assert!(
        matches!(host.child(nonzero(8), nonzero(1)), Err(LayoutError::Limit)),
        "scope identifier exhaustion must refuse child creation"
    );
    assert!(
        host.reserve(0, 1).is_ok(),
        "failed child creation must release its parent charge after unlocking"
    );
}

#[test]
fn failed_item_admission_rolls_back_its_byte_charge() {
    let budget = LayoutBudget::new(nonzero(8), nonzero(1));
    let occupied_item = budget.reserve(0, 1).expect("one item fits");

    assert!(
        matches!(
            ChargedBytes::copy_from_slice(&budget, b"payload"),
            Err(LayoutError::Limit)
        ),
        "a charged item must prevent a second allocation"
    );
    assert!(
        budget.reserve(8, 0).is_ok(),
        "failed item admission must roll back its tentative byte charge"
    );
    drop(occupied_item);
}

#[test]
fn shared_subranges_charge_one_backing_and_one_item_per_view() {
    let budget = LayoutBudget::new(nonzero(6), nonzero(2));
    let original = ChargedBytes::copy_from_slice(&budget, b"abcdef").expect("payload fits");
    let subrange = original.subrange(1..4).expect("subrange is in bounds");

    assert_eq!(
        original.as_slice().as_ptr().wrapping_add(1),
        subrange.as_slice().as_ptr(),
        "subrange must view the original backing allocation"
    );
    assert_eq!(
        subrange.as_slice(),
        b"bcd",
        "subrange must expose only its selected bytes"
    );
    assert!(
        matches!(original.subrange(0..1), Err(LayoutError::Limit)),
        "each additional view must consume an item"
    );

    drop(original);
    assert!(
        matches!(budget.reserve(1, 0), Err(LayoutError::Limit)),
        "backing bytes must remain charged while a view owns them"
    );
    let replacement = budget.reserve(0, 1).expect("original released one item");
    assert!(
        matches!(budget.reserve(0, 1), Err(LayoutError::Limit)),
        "the surviving view must retain its item charge"
    );
    drop(replacement);

    drop(subrange);
    assert!(
        budget.reserve(6, 2).is_ok(),
        "dropping the last view must release backing and item charges"
    );
}

#[test]
fn malformed_subrange_does_not_consume_an_item() {
    let budget = LayoutBudget::new(nonzero(4), nonzero(2));
    let original = ChargedBytes::copy_from_slice(&budget, b"data").expect("payload fits");

    assert!(
        matches!(original.subrange(3..5), Err(LayoutError::Malformed)),
        "out-of-bounds subrange must be rejected"
    );
    assert!(
        original.subrange(0..1).is_ok(),
        "invalid subrange must not consume an item"
    );
}

#[test]
fn failed_writer_fill_releases_output_and_item_reservations() {
    let budget = LayoutBudget::new(nonzero(8), nonzero(1));
    let result = ChargedBytes::build(&budget, 8, |_| Err(LayoutError::Output));

    assert!(
        matches!(result, Err(LayoutError::Output)),
        "writer error must be preserved"
    );
    assert!(
        budget.reserve(8, 1).is_ok(),
        "failed writer fill must release both reservations"
    );
}

#[test]
fn concurrent_reservations_cannot_exceed_shared_limits() {
    let budget = LayoutBudget::new(nonzero(2), nonzero(2));
    let workers = (0..8)
        .map(|_| {
            let worker_budget = budget.clone();
            std::thread::spawn(move || worker_budget.reserve(1, 1))
        })
        .collect::<Vec<_>>();
    let reservations = workers
        .into_iter()
        .map(|worker| worker.join().expect("worker does not panic"))
        .collect::<Vec<_>>();

    assert_eq!(
        reservations.iter().filter(|result| result.is_ok()).count(),
        2,
        "concurrent reservations must stop at both shared limits"
    );
    drop(reservations);
    assert!(
        budget.reserve(2, 2).is_ok(),
        "dropping all concurrent reservations must restore capacity"
    );
}

#[rstest::rstest]
#[case(7)]
#[case(8)]
#[case(9)]
fn output_admission_precedes_fill(#[case] length: usize) {
    let budget = LayoutBudget::new(nonzero(8), nonzero(1));
    let mut filled = None;
    let result = ChargedBytes::build(&budget, length, |target| {
        filled = Some(target.len());
        assert!(budget.reserve(9 - length, 0).is_err());
        Ok(())
    });
    if length > 8 {
        assert!(matches!(result, Err(LayoutError::Limit)));
        assert_eq!(filled, None);
    } else {
        assert_eq!(filled, Some(length));
        assert_eq!(result.expect("admitted output").backing_len(), length);
    }
    assert!(budget.reserve(8, 1).is_ok());
}
