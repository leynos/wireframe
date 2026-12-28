//! Generated fault-script property test for `INV-driver-once`.
//!
//! Each script sends one or more frames of adapter actions and injects one
//! fault. Every accepted reply context must settle exactly once through
//! `complete` or `abandon`, and every context must drop exactly once.

use std::{cell::RefCell, collections::BTreeSet};

use proptest::{
    prelude::*,
    test_runner::{Config, TestCaseError, TestRunner},
};

use super::{
    runner::{ScriptReport, run_script},
    script::DispatchKind,
};

const CASES: u32 = 64;

/// The fault injected into one generated script.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum FaultKind {
    HandlerPanic,
    ClassifyError,
    CompleteError,
    EncoderError,
    WriteFailure,
    Shutdown,
    EndOfStream,
}

impl FaultKind {
    fn label(self) -> &'static str {
        match self {
            Self::HandlerPanic => "handler panic",
            Self::ClassifyError => "classify error",
            Self::CompleteError => "complete error",
            Self::EncoderError => "encoder error",
            Self::WriteFailure => "write failure",
            Self::Shutdown => "shutdown",
            Self::EndOfStream => "end of stream",
        }
    }
}

/// One frame's planned action list.
#[derive(Clone, Debug)]
pub(super) struct FramePlan {
    /// Number of dispatches queued by the frame.
    dispatches: u8,
    /// Dispatch index whose completion returns `Disposition::Close`, if any.
    closer: Option<u8>,
    /// Whether a control frame precedes the dispatches.
    control_first: bool,
}

/// One generated fault script.
#[derive(Clone, Debug)]
pub(super) struct FaultScript {
    pub(super) kind: FaultKind,
    pub(super) prefix: Vec<FramePlan>,
    pub(super) terminal: FramePlan,
    pub(super) write_limit: usize,
}

/// Outcome classification accumulated across scripts.
#[derive(Default)]
struct Coverage {
    faults: BTreeSet<FaultKind>,
    multi_dispatch_frames: usize,
    witnesses: usize,
}

impl Coverage {
    fn record(&mut self, report: &ScriptReport) {
        self.faults.insert(report.kind);
        self.multi_dispatch_frames += report.multi_dispatch_frames;
        self.witnesses += report.witnesses;
    }

    fn require_complete(&self) -> Result<(), String> {
        if self.faults.len() != 7 {
            return Err(format!(
                "classification missed fault kinds: {:?}",
                self.faults
            ));
        }
        if self.multi_dispatch_frames == 0 {
            return Err("classification saw no multi-dispatch frame".to_owned());
        }
        if self.witnesses == 0 {
            return Err("classification saw no accept context".to_owned());
        }
        Ok(())
    }
}

/// Map a dispatch kind to the token text accepted by the scripted adapter.
fn kind_token(kind: DispatchKind) -> &'static str {
    match kind {
        DispatchKind::Ok => "ok",
        DispatchKind::Close => "close",
        DispatchKind::Panic => "panic",
        DispatchKind::FailComplete => "fail_complete",
        DispatchKind::FailEncode => "fail_encode",
        DispatchKind::Block => "block",
    }
}

/// Build one frame line from `plan`, using `first_kind` for dispatch zero.
fn frame_line(plan: &FramePlan, first_kind: Option<DispatchKind>, next_id: &mut u64) -> String {
    let mut tokens = Vec::new();
    if plan.control_first {
        tokens.push("c".to_owned());
    }
    for index in 0..plan.dispatches {
        let kind = match (index, first_kind) {
            (0, Some(fault)) => fault,
            _ if plan.closer == Some(index) => DispatchKind::Close,
            _ => DispatchKind::Ok,
        };
        tokens.push(format!("{}:{}", kind_token(kind), *next_id));
        *next_id += 1;
    }
    tokens.join("|")
}

pub(super) fn count_multi_dispatch(script: &FaultScript) -> usize {
    script
        .prefix
        .iter()
        .chain(std::iter::once(&script.terminal))
        .filter(|plan| plan.dispatches >= 2)
        .count()
}

fn first_kind_for(kind: FaultKind) -> Option<DispatchKind> {
    match kind {
        FaultKind::HandlerPanic => Some(DispatchKind::Panic),
        FaultKind::CompleteError => Some(DispatchKind::FailComplete),
        FaultKind::EncoderError => Some(DispatchKind::FailEncode),
        FaultKind::Shutdown => Some(DispatchKind::Block),
        FaultKind::ClassifyError | FaultKind::WriteFailure | FaultKind::EndOfStream => None,
    }
}

pub(super) fn build_payload(script: &FaultScript) -> String {
    let mut next_id = 0_u64;
    let mut lines: Vec<String> = script
        .prefix
        .iter()
        .map(|plan| frame_line(plan, None, &mut next_id))
        .collect();
    let mut terminal = frame_line(&script.terminal, first_kind_for(script.kind), &mut next_id);
    if script.kind == FaultKind::ClassifyError {
        terminal.push_str("|z");
    }
    lines.push(terminal);
    format!("{}\n", lines.join("\n"))
}

fn prefix_frame_strategy() -> impl Strategy<Value = FramePlan> {
    (1_u8..=3, any::<bool>()).prop_map(|(dispatches, control_first)| FramePlan {
        dispatches,
        closer: None,
        control_first,
    })
}

fn terminal_frame_strategy() -> impl Strategy<Value = FramePlan> {
    (1_u8..=3, any::<bool>()).prop_flat_map(|(dispatches, control_first)| {
        let closer = prop_oneof![Just(None), (0_u8..dispatches).prop_map(Some)];
        (Just(dispatches), closer).prop_map(move |(planned_dispatches, planned_closer)| FramePlan {
            dispatches: planned_dispatches,
            closer: planned_closer,
            control_first,
        })
    })
}

fn fault_strategy() -> impl Strategy<Value = FaultKind> {
    prop_oneof![
        Just(FaultKind::HandlerPanic),
        Just(FaultKind::ClassifyError),
        Just(FaultKind::CompleteError),
        Just(FaultKind::EncoderError),
        Just(FaultKind::WriteFailure),
        Just(FaultKind::Shutdown),
        Just(FaultKind::EndOfStream),
    ]
}

fn script_strategy() -> impl Strategy<Value = FaultScript> {
    (
        fault_strategy(),
        prop::collection::vec(prefix_frame_strategy(), 0..=2),
        terminal_frame_strategy(),
        0_usize..=8,
    )
        .prop_map(|(kind, prefix, terminal, write_limit)| FaultScript {
            kind,
            prefix,
            terminal,
            write_limit,
        })
}

fn plan(dispatches: u8, closer: Option<u8>, control_first: bool) -> FramePlan {
    FramePlan {
        dispatches,
        closer,
        control_first,
    }
}

#[rstest::rstest]
#[case(FaultKind::EndOfStream, "close:0|ok:1")]
#[case(FaultKind::HandlerPanic, "panic:0|ok:1")]
fn first_dispatch_respects_fault_precedence(#[case] fault: FaultKind, #[case] expected: &str) {
    let mut next_id = 0;
    let frame = frame_line(
        &plan(2, Some(0), false),
        first_kind_for(fault),
        &mut next_id,
    );
    assert_eq!(frame, expected);
}

fn classification_scripts() -> Vec<FaultScript> {
    let multi = plan(2, None, false);
    let closing = plan(3, Some(0), false);
    vec![
        FaultScript {
            kind: FaultKind::HandlerPanic,
            prefix: Vec::new(),
            terminal: multi.clone(),
            write_limit: 0,
        },
        FaultScript {
            kind: FaultKind::ClassifyError,
            prefix: Vec::new(),
            terminal: plan(2, None, true),
            write_limit: 0,
        },
        FaultScript {
            kind: FaultKind::CompleteError,
            prefix: Vec::new(),
            terminal: multi.clone(),
            write_limit: 0,
        },
        FaultScript {
            kind: FaultKind::EncoderError,
            prefix: Vec::new(),
            terminal: multi.clone(),
            write_limit: 0,
        },
        FaultScript {
            kind: FaultKind::WriteFailure,
            prefix: Vec::new(),
            terminal: plan(2, None, true),
            write_limit: 4,
        },
        FaultScript {
            kind: FaultKind::Shutdown,
            prefix: vec![multi.clone()],
            terminal: multi,
            write_limit: 0,
        },
        FaultScript {
            kind: FaultKind::EndOfStream,
            prefix: Vec::new(),
            terminal: closing,
            write_limit: 0,
        },
    ]
}

#[test]
fn generated_fault_scripts_settle_every_witness_once() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("runtime build failed: {error}"))?;
    let mut coverage = Coverage::default();
    for script in classification_scripts() {
        let report = runtime
            .block_on(run_script(script))
            .map_err(|message| format!("classification script failed: {message}"))?;
        coverage.record(&report);
    }
    let shared_coverage = RefCell::new(coverage);
    let mut runner = TestRunner::new(Config::with_cases(CASES));
    runner
        .run(&script_strategy(), |script| {
            let report = runtime
                .block_on(run_script(script.clone()))
                .map_err(|message| {
                    TestCaseError::fail(format!("{}: {message}", script.kind.label()))
                })?;
            shared_coverage.borrow_mut().record(&report);
            Ok(())
        })
        .map_err(|error| format!("fault-script property failed: {error}"))?;
    shared_coverage.into_inner().require_complete()?;
    Ok(())
}
