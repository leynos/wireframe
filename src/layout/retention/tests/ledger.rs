//! Compare `LayoutBudget` transitions with an independent live-guard model.
//! This property test checks that `Reservation` creation and release keep the
//! parent retention ledger consistent through generated operation sequences.

use std::collections::BTreeMap;

use proptest::{prelude::*, test_runner::RngSeed};

use super::{
    super::{LayoutBudget, LayoutError, Reservation, lock},
    nonzero,
};

const LIMIT: usize = 4;

#[derive(Clone, Copy, Debug)]
enum Operation {
    Child(u8),
    Reserve(u8, u8, u8),
    DropReservation(u8),
    DropScope(u8),
    RetainItems(u8, u8),
    Split(u8),
}

fn operation() -> impl Strategy<Value = Operation> {
    prop_oneof![
        any::<u8>().prop_map(Operation::Child),
        (any::<u8>(), 0_u8..=6, 0_u8..=3)
            .prop_map(|(scope, bytes, items)| Operation::Reserve(scope, bytes, items)),
        any::<u8>().prop_map(Operation::DropReservation),
        any::<u8>().prop_map(Operation::DropScope),
        (any::<u8>(), 1_u8..=3)
            .prop_map(|(reservation, items)| Operation::RetainItems(reservation, items)),
        any::<u8>().prop_map(Operation::Split),
    ]
}

struct ScopeState {
    id: usize,
    parent: Option<usize>,
    budget: Option<LayoutBudget>,
}

struct ReservationState {
    scope: usize,
    bytes: usize,
    items: usize,
    guard: Reservation,
}

struct LedgerModel {
    scopes: Vec<ScopeState>,
    reservations: Vec<Option<ReservationState>>,
}

fn select_index(live: &[usize], selector: u8) -> Option<usize> {
    live.get(usize::from(selector).checked_rem(live.len())?)
        .copied()
}

impl LedgerModel {
    fn scope(&self, index: usize) -> &ScopeState {
        self.scopes.get(index).expect("scope indices remain stable")
    }

    fn new() -> Self {
        let host = LayoutBudget::new(nonzero(LIMIT), nonzero(LIMIT));
        let id = host.scope.id;
        Self {
            scopes: vec![ScopeState {
                id,
                parent: None,
                budget: Some(host),
            }],
            reservations: Vec::new(),
        }
    }

    fn apply(&mut self, operation: Operation) -> Result<(), TestCaseError> {
        match operation {
            Operation::Child(selector) => self.child(selector)?,
            Operation::Reserve(selector, bytes, items) => {
                self.reserve(selector, usize::from(bytes), usize::from(items))?;
            }
            Operation::DropReservation(selector) => self.drop_reservation(selector),
            Operation::DropScope(selector) => self.drop_scope(selector),
            Operation::RetainItems(selector, items) => {
                self.retain_items(selector, usize::from(items))?;
            }
            Operation::Split(selector) => self.split(selector),
        }
        self.assert_consistent(operation)
    }

    fn child(&mut self, selector: u8) -> Result<(), TestCaseError> {
        let Some(parent) = self.choose_budget(selector) else {
            return Ok(());
        };
        let before = self.snapshot();
        let result = self
            .scope(parent)
            .budget
            .as_ref()
            .expect("selected scope has a budget")
            .child(nonzero(LIMIT), nonzero(LIMIT));
        match result {
            Ok(budget) => {
                let id = budget.scope.id;
                self.scopes.push(ScopeState {
                    id,
                    parent: Some(parent),
                    budget: Some(budget),
                });
            }
            Err(LayoutError::Limit) => prop_assert_eq!(self.snapshot(), before),
            Err(error) => {
                return Err(TestCaseError::fail(format!(
                    "unexpected child error: {error:?}"
                )));
            }
        }
        Ok(())
    }

    fn reserve(&mut self, selector: u8, bytes: usize, items: usize) -> Result<(), TestCaseError> {
        let Some(scope) = self.choose_budget(selector) else {
            return Ok(());
        };
        let before = self.snapshot();
        let result = self
            .scope(scope)
            .budget
            .as_ref()
            .expect("selected scope has a budget")
            .reserve(bytes, items);
        match result {
            Ok(guard) => self.add_reservation(scope, (bytes, items), guard),
            Err(LayoutError::Limit) => prop_assert_eq!(self.snapshot(), before),
            Err(error) => {
                return Err(TestCaseError::fail(format!(
                    "unexpected reserve error: {error:?}"
                )));
            }
        }
        Ok(())
    }

    fn retain_items(&mut self, selector: u8, items: usize) -> Result<(), TestCaseError> {
        let Some(index) = self.choose_reservation(selector) else {
            return Ok(());
        };
        let selected = self
            .reservations
            .get(index)
            .and_then(Option::as_ref)
            .expect("selected reservation exists");
        let scope = selected.scope;
        let before = self.snapshot();
        let result = selected.guard.retain_items(items);
        match result {
            Ok(guard) => self.add_reservation(scope, (0, items), guard),
            Err(LayoutError::Limit) => prop_assert_eq!(self.snapshot(), before),
            Err(error) => {
                return Err(TestCaseError::fail(format!(
                    "unexpected retain error: {error:?}"
                )));
            }
        }
        Ok(())
    }

    fn split(&mut self, selector: u8) {
        let Some(index) = self.choose_reservation(selector) else {
            return;
        };
        let slot = self
            .reservations
            .get_mut(index)
            .expect("selected slot exists");
        let previous = slot.take().expect("selected reservation exists");
        let ReservationState {
            scope,
            bytes,
            items,
            guard,
        } = previous;
        let (backing, view) = guard.split();
        *slot = Some(ReservationState {
            scope,
            bytes,
            items: 0,
            guard: backing,
        });
        self.add_reservation(scope, (0, items), view);
    }

    fn drop_reservation(&mut self, selector: u8) {
        if let Some(index) = self.choose_reservation(selector) {
            self.reservations
                .get_mut(index)
                .expect("selected slot exists")
                .take();
        }
    }

    fn drop_scope(&mut self, selector: u8) {
        let live_children = self
            .scopes
            .iter()
            .enumerate()
            .filter(|(index, scope)| *index != 0 && scope.budget.is_some())
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if let Some(index) = select_index(&live_children, selector) {
            self.scopes
                .get_mut(index)
                .expect("selected child exists")
                .budget
                .take();
        }
    }

    fn add_reservation(
        &mut self,
        scope: usize,
        (bytes, items): (usize, usize),
        guard: Reservation,
    ) {
        let reservation = Some(ReservationState {
            scope,
            bytes,
            items,
            guard,
        });
        if let Some(slot) = self.reservations.iter_mut().find(|slot| slot.is_none()) {
            *slot = reservation;
        } else {
            self.reservations.push(reservation);
        }
    }

    fn choose_budget(&self, selector: u8) -> Option<usize> {
        let live = self
            .scopes
            .iter()
            .enumerate()
            .filter_map(|(index, scope)| scope.budget.as_ref().map(|_| index))
            .collect::<Vec<_>>();
        select_index(&live, selector)
    }

    fn choose_reservation(&self, selector: u8) -> Option<usize> {
        let live = self
            .reservations
            .iter()
            .enumerate()
            .filter_map(|(index, reservation)| reservation.as_ref().map(|_| index))
            .collect::<Vec<_>>();
        select_index(&live, selector)
    }

    fn is_active(&self, index: usize) -> bool {
        self.scope(index).budget.is_some()
            || self
                .reservations
                .iter()
                .flatten()
                .any(|reservation| reservation.scope == index)
            || self
                .scopes
                .iter()
                .enumerate()
                .any(|(child, scope)| scope.parent == Some(index) && self.is_active(child))
    }

    fn expected(&self) -> BTreeMap<usize, (usize, usize)> {
        let mut usage = self
            .scopes
            .iter()
            .enumerate()
            .filter(|(index, _)| self.is_active(*index))
            .map(|(_, scope)| (scope.id, (0, 0)))
            .collect::<BTreeMap<_, _>>();

        for reservation in self.reservations.iter().flatten() {
            self.charge_path(
                &mut usage,
                reservation.scope,
                (reservation.bytes, reservation.items),
            );
        }
        for (index, scope) in self.scopes.iter().enumerate() {
            if let Some(parent) = scope.parent
                && self.is_active(index)
            {
                self.charge_path(&mut usage, parent, (0, 1));
            }
        }
        usage
    }

    fn charge_path(
        &self,
        usage: &mut BTreeMap<usize, (usize, usize)>,
        mut scope: usize,
        (bytes, items): (usize, usize),
    ) {
        loop {
            let state = self.scope(scope);
            let total = usage
                .get_mut(&state.id)
                .expect("a live charge has a live scope");
            total.0 += bytes;
            total.1 += items;
            let Some(parent) = state.parent else { break };
            scope = parent;
        }
    }

    fn snapshot(&self) -> BTreeMap<usize, (usize, usize)> {
        let host = self
            .scope(0)
            .budget
            .as_ref()
            .expect("the host budget remains live");
        lock(&host.scope.ledger)
            .scopes
            .iter()
            .map(|(id, usage)| (*id, (usage.bytes.used(), usage.items.used())))
            .collect()
    }

    fn assert_consistent(&self, operation: Operation) -> Result<(), TestCaseError> {
        prop_assert_eq!(
            self.snapshot(),
            self.expected(),
            "ledger differs after {:?}",
            operation
        );
        Ok(())
    }

    fn release_all(&mut self) -> Result<(), TestCaseError> {
        for reservation in &mut self.reservations {
            reservation.take();
        }
        for scope in self.scopes.iter_mut().skip(1).rev() {
            scope.budget.take();
        }
        let actual = self.snapshot();
        let root = self.scope(0).id;
        prop_assert_eq!(actual, BTreeMap::from([(root, (0, 0))]));
        Ok(())
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        rng_seed: RngSeed::Fixed(1153),
        ..ProptestConfig::default()
    })]

    #[test]
    fn arbitrary_budget_operations_preserve_the_live_guard_model(
        operations in prop::collection::vec(operation(), 1..=96),
    ) {
        let mut model = LedgerModel::new();
        for operation in operations {
            model.apply(operation)?;
        }
        model.release_all()?;
    }
}
