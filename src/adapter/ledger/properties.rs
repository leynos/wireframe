//! Property test comparing the production ledger with an independent model.
//!
//! The oracle is a `BTreeSet`-based model written from the abstract state
//! `(cap, next, out, done, open)` and shares no code with the ledger.

use std::{cell::RefCell, collections::BTreeSet};

use proptest::{
    prelude::*,
    test_runner::{Config, RngSeed, TestRunner},
};

use super::{LedgerError, SettlementLedger};
use crate::adapter::ticket::OperationTicket;

/// Compile-time slot capacity; the runtime limit varies from 1 to this value.
const MAX_CAP: usize = 64;
/// Fixed generation used for the ledger under test.
const GENERATION: u64 = 7_001;

/// Deterministic operation generated for one step.
#[derive(Debug, Clone)]
enum Step {
    /// Attempt to issue a ticket.
    Issue,
    /// Settle the outstanding ordinal selected by `pick`, or an arbitrary one.
    SettleOutstanding(u64),
    /// Settle an arbitrary ordinal, hitting stale or future values.
    SettleArbitrary(u64),
    /// Settle a ticket from another ledger generation.
    SettleForeign(u64),
    /// Close the ledger.
    Close,
}

impl Arbitrary for Step {
    type Parameters = ();
    type Strategy = BoxedStrategy<Self>;

    fn arbitrary_with((): Self::Parameters) -> Self::Strategy {
        prop_oneof![
            Just(Self::Issue),
            any::<u64>().prop_map(Self::SettleOutstanding),
            any::<u64>().prop_map(Self::SettleArbitrary),
            any::<u64>().prop_map(Self::SettleForeign),
            Just(Self::Close),
        ]
        .boxed()
    }
}

/// Error oracle mirroring the ledger's failure classes independently.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum ModelError {
    Closed,
    Saturated,
    Exhausted,
    NeverIssued,
    AlreadySettled,
    ForeignSession,
}

/// Reference model of the ledger over sets.
struct Model {
    /// Positive pending capacity.
    cap: usize,
    /// Next ordinal to issue.
    next: u64,
    /// Issued, not yet settled ordinals.
    out: BTreeSet<u64>,
    /// Settled ordinals.
    done: BTreeSet<u64>,
    /// Whether new issues are accepted.
    open: bool,
}

impl Model {
    /// Build the initial model state starting at `next`.
    fn new_from(cap: usize, next: u64) -> Self {
        Self {
            cap,
            next,
            out: BTreeSet::new(),
            done: BTreeSet::new(),
            open: true,
        }
    }

    /// Reference issue step.
    fn issue(&mut self) -> Result<u64, ModelError> {
        if !self.open {
            return Err(ModelError::Closed);
        }
        if self.out.len() >= self.cap {
            return Err(ModelError::Saturated);
        }
        let Some(next) = self.next.checked_add(1) else {
            return Err(ModelError::Exhausted);
        };
        let ordinal = self.next;
        self.out.insert(ordinal);
        self.next = next;
        Ok(ordinal)
    }

    /// Reference settle step.
    fn settle(&mut self, ordinal: u64, generation_matches: bool) -> Result<(), ModelError> {
        if !generation_matches {
            return Err(ModelError::ForeignSession);
        }
        if ordinal >= self.next {
            return Err(ModelError::NeverIssued);
        }
        if self.done.contains(&ordinal) || !self.out.contains(&ordinal) {
            return Err(ModelError::AlreadySettled);
        }
        self.out.remove(&ordinal);
        self.done.insert(ordinal);
        Ok(())
    }
}

/// Translate a ledger failure into the independent error oracle.
fn model_error(error: LedgerError) -> ModelError {
    match error {
        LedgerError::Closed => ModelError::Closed,
        LedgerError::Saturated { .. } => ModelError::Saturated,
        LedgerError::Exhausted => ModelError::Exhausted,
        LedgerError::NeverIssued => ModelError::NeverIssued,
        LedgerError::AlreadySettled => ModelError::AlreadySettled,
        LedgerError::ForeignSession => ModelError::ForeignSession,
    }
}

/// Coverage counters proving every class and a full drain occurred.
#[derive(Default)]
struct Counters {
    /// Closed issue attempts.
    closed: usize,
    /// Saturated issue attempts.
    saturated: usize,
    /// Exhausted issue attempts.
    exhausted: usize,
    /// Never-issued settle attempts.
    never_issued: usize,
    /// Already-settled settle attempts.
    already_settled: usize,
    /// Foreign-session settle attempts.
    foreign: usize,
    /// States observed with the ledger closed and empty.
    drained: usize,
}

impl Counters {
    /// Record one outcome for non-vacuity assertions.
    fn record(&mut self, outcome: Result<(), ModelError>) {
        match outcome {
            Err(ModelError::Closed) => self.closed += 1,
            Err(ModelError::Saturated) => self.saturated += 1,
            Err(ModelError::Exhausted) => self.exhausted += 1,
            Err(ModelError::NeverIssued) => self.never_issued += 1,
            Err(ModelError::AlreadySettled) => self.already_settled += 1,
            Err(ModelError::ForeignSession) => self.foreign += 1,
            Ok(()) => {}
        }
    }
}

/// One settle operation a generated step asks the ledger and model to perform.
#[derive(Debug, Clone, Copy)]
struct SettleRequest {
    /// Ordinal to settle.
    target: u64,
    /// Whether the ticket generation matches the ledger's generation.
    generation_matches: bool,
    /// Operation name used in failure messages.
    label: &'static str,
}

/// Execute one generated step against both ledger and model.
fn run_step(
    step: &Step,
    ledger: &mut SettlementLedger<MAX_CAP>,
    model: &mut Model,
    counters: &mut Counters,
) {
    match step {
        Step::Issue => run_issue_step(ledger, model, counters),
        Step::SettleOutstanding(pick) => {
            let target = outstanding_target(model, *pick);
            run_settle_step(
                ledger,
                model,
                counters,
                SettleRequest {
                    target,
                    generation_matches: true,
                    label: "outstanding",
                },
            );
        }
        Step::SettleArbitrary(ordinal) => run_settle_step(
            ledger,
            model,
            counters,
            SettleRequest {
                target: *ordinal,
                generation_matches: true,
                label: "arbitrary",
            },
        ),
        Step::SettleForeign(ordinal) => run_settle_step(
            ledger,
            model,
            counters,
            SettleRequest {
                target: *ordinal,
                generation_matches: false,
                label: "foreign",
            },
        ),
        Step::Close => {
            ledger.close();
            model.open = false;
        }
    }
}

/// Compare one issue step between the ledger and the reference model.
fn run_issue_step(
    ledger: &mut SettlementLedger<MAX_CAP>,
    model: &mut Model,
    counters: &mut Counters,
) {
    let expected = model.issue();
    let actual = ledger.issue();
    counters.record(expected.map(|_| ()));
    match (actual, expected) {
        (Ok(ticket), Ok(ordinal)) => {
            assert_eq!(ticket.ordinal(), ordinal, "issued ordinal differs");
            assert_eq!(ticket.generation(), GENERATION, "ledger generation differs");
        }
        (Err(error), Err(expected_error)) => {
            assert_eq!(model_error(error), expected_error, "issue failure differs");
        }
        (actual_outcome, expected_outcome) => {
            panic!(
                concat!("issue outcome mismatch: actual={:?}, ", "expected={:?}"),
                actual_outcome, expected_outcome
            );
        }
    }
}

/// Choose the ordinal an outstanding settle step targets.
fn outstanding_target(model: &Model, pick: u64) -> u64 {
    if model.out.is_empty() {
        return pick;
    }
    let len = u64::try_from(model.out.len()).unwrap_or(u64::MAX).max(1);
    let index = usize::try_from(pick.wrapping_rem(len)).unwrap_or(0);
    model.out.iter().nth(index).copied().unwrap_or(pick)
}

/// Compare one settle step between the ledger and the reference model.
fn run_settle_step(
    ledger: &mut SettlementLedger<MAX_CAP>,
    model: &mut Model,
    counters: &mut Counters,
    request: SettleRequest,
) {
    let SettleRequest {
        target,
        generation_matches,
        label,
    } = request;
    let expected = model.settle(target, generation_matches);
    let generation = GENERATION + u64::from(!generation_matches);
    let actual = ledger.settle(OperationTicket::new(target, generation));
    counters.record(expected);
    assert_eq!(
        actual.map_err(model_error),
        expected,
        "{label} settle differs for ordinal {target}"
    );
}

/// Check every exposed observable against the reference model.
fn assert_model_parity(ledger: &SettlementLedger<MAX_CAP>, model: &Model) {
    assert_eq!(
        ledger.occupied_count(),
        model.out.len(),
        "occupied count drifted from the model"
    );
    assert_eq!(
        ledger.is_open(),
        model.open,
        "open flag drifted from the model"
    );
    assert_eq!(ledger.limit(), model.cap, "capacity drifted from the model");
}

/// Run one generated case and return the drained states it observed.
fn check_case(cap: usize, start_ordinal: u64, steps: &[Step], counters: &mut Counters) -> usize {
    let mut ledger = SettlementLedger::<MAX_CAP>::with_next_ordinal(GENERATION, cap, start_ordinal);
    let mut model = Model::new_from(cap, start_ordinal);
    if start_ordinal >= u64::MAX - 8 {
        for _ in 0..=9 {
            run_step(&Step::Issue, &mut ledger, &mut model, counters);
            assert_model_parity(&ledger, &model);
        }
    }
    let mut drained = 0;
    for step in steps {
        run_step(step, &mut ledger, &mut model, counters);
        assert_model_parity(&ledger, &model);
        drained += usize::from(!model.open && model.out.is_empty());
    }
    drained
}

#[test]
fn ledger_matches_reference_model() {
    let mut runner = TestRunner::new(Config {
        cases: 96,
        rng_seed: RngSeed::Fixed(0x5eed_1ed6),
        ..Config::default()
    });
    let start_next = prop_oneof![
        3 => Just(0_u64),
        1 => Just(u64::MAX),
        1 => Just(u64::MAX - 2),
    ];
    let strategy = (
        1usize..=MAX_CAP,
        start_next,
        prop::collection::vec(any::<Step>(), 0..=200),
    );
    let shared_counters = RefCell::new(Counters::default());
    let result = runner.run(&strategy, |(cap, start_ordinal, steps)| {
        let mut counters = shared_counters.borrow_mut();
        let drained = check_case(cap, start_ordinal, &steps, &mut counters);
        counters.drained += drained;
        Ok(())
    });
    assert!(result.is_ok(), "property failed: {result:?}");
    let counters = shared_counters.into_inner();
    assert!(counters.closed > 0, "closed issue was never exercised");
    assert!(counters.saturated > 0, "saturation was never exercised");
    assert!(
        counters.exhausted > 0,
        "ordinal exhaustion was never exercised"
    );
    assert!(
        counters.never_issued > 0,
        "never-issued settle was never exercised"
    );
    assert!(
        counters.already_settled > 0,
        "already-settled settle was never exercised"
    );
    assert!(counters.foreign > 0, "foreign settle was never exercised");
    assert!(counters.drained > 0, "a full drain was never exercised");
}
