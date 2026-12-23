//! Dead-letter drop accounting for the push handle.
//!
//! A non-blocking push policy that discards a frame first tries to hand it to
//! a dead-letter queue. Only when there is no dead-letter queue, or *that*
//! also fails because it is full or closed, is the frame genuinely lost. Each
//! loss increments the exported [`PUSH_DROPS`] counter. Only a refusal by a
//! configured dead-letter queue also increments the local [`DropTally`] behind
//! the throttled diagnostic: a push with no dead-letter queue is exported with
//! the `no_dlq` outcome but never reaches that tally, because there is no
//! configured refusal to report. The tally saturates at `usize::MAX` instead
//! of wrapping, and a take that observes that value is reported as a lower
//! bound: the diagnostic then means "at least this many" rather than claiming
//! an exact count whose excess it could not record. The accounting is
//! deliberately narrow: a drop the dead-letter queue accepted is not a lost
//! frame and counts nothing.
//!
//! Because producers share one handle, the count and the throttled diagnostic
//! that flushes it are touched concurrently. [`DeadLetterState::route_or_count`]
//! carries the increment-and-maybe-log sequence, and the Loom models in
//! `crates/wireframe-loom/tests/push_dlq.rs` schedule it to check that, while
//! the tally has not saturated, the reported and remaining drops always sum to
//! the drops produced. Saturation is a separate invariant, exercised by seeded
//! models because it cannot occur after only a few events.
//!
//! [`PUSH_DROPS`]: crate::metrics::PUSH_DROPS

use std::time::{Duration, Instant};

use log::warn;
use tokio::sync::mpsc;

#[cfg(loom)]
use super::dlq_tally::TakenDrops;
use super::{PushPolicy, PushPriority, dlq_tally::DropTally, sync::Mutex};
use crate::metrics::PushDropOutcome;

/// Why the dead-letter queue refused a frame.
///
/// The variant is logged in place of the frame itself: it tells an operator
/// how the queue failed without disclosing the payload.
#[derive(Clone, Copy, Debug)]
enum DlqState {
    /// The dead-letter queue exists but has no free capacity.
    Full,
    /// The dead-letter queue's receiver has been dropped.
    Closed,
}

impl DlqState {
    /// Map the refusal to the exported loss outcome.
    const fn outcome(self) -> PushDropOutcome {
        match self {
            Self::Full => PushDropOutcome::DeadLetterFull,
            Self::Closed => PushDropOutcome::DeadLetterClosed,
        }
    }
}

/// Bounded description of a refused dead-letter send, safe to log.
///
/// This is the complete input to the loss diagnostic. It deliberately carries
/// no frame payload: the diagnostic must not disclose what was dropped.
#[derive(Clone, Copy)]
struct DropReport {
    /// Count reported by the tally after the triggering refusal.
    ///
    /// Drives the cadence only. At saturation it equals `usize::MAX` and is
    /// not an exact number of drops.
    counted: usize,
    /// Priority of the queue that refused the frame.
    priority: PushPriority,
    /// Policy that requested the dead-letter hand-off.
    policy: PushPolicy,
    /// Why the dead-letter queue refused the frame.
    dlq_state: DlqState,
}

/// Shared dead-letter drop state: the pending count, the last log time, and
/// the cadence that decides when the diagnostic fires.
pub(crate) struct DeadLetterState<F> {
    /// Optional sink for frames discarded by non-blocking push policies.
    sink: Option<mpsc::Sender<F>>,
    /// Pending drops since the diagnostic last took the count.
    drops: DropTally,
    /// Timestamp used for interval-based drop logging.
    last_log: Mutex<Instant>,
    /// Reports the diagnostic has taken, recorded individually so a saturated
    /// take cannot wrap a running total. Kept only for Loom models.
    #[cfg(loom)]
    reports: Mutex<Vec<TakenDrops>>,
    /// Count interval used for drop diagnostics.
    log_every_n: usize,
    /// Time interval used for drop diagnostics.
    log_interval: Duration,
}

#[cfg(loom)]
impl<F> DeadLetterState<F> {
    /// Total drops the throttled diagnostic has reported so far.
    ///
    /// Models whose counts stay below saturation use this to check
    /// conservation. Panics rather than wrapping if the reports exceed
    /// `usize::MAX`, because a wrapped total would hide the overflow the tally
    /// exists to surface. Models that seed near the limit inspect `reports`
    /// instead.
    pub(crate) fn reported_count(&self) -> usize {
        let mut total = 0usize;
        for report in self.reports() {
            total = match total.checked_add(report.count()) {
                Some(total) => total,
                None => {
                    panic!("reported drop total exceeds usize::MAX; inspect individual reports")
                }
            };
        }
        total
    }

    /// Every report the diagnostic has taken, in take order.
    pub(super) fn reports(&self) -> Vec<TakenDrops> {
        match self.reports.lock() {
            Ok(reports) => reports.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Drops counted but not yet reported by the diagnostic.
    pub(crate) fn pending_count(&self) -> usize { self.drops.pending() }

    /// Seed the pending drop count before any producer runs.
    pub(crate) fn seed_pending(&self, pending: usize) { self.drops.seed_pending(pending); }
}

impl<F> DeadLetterState<F> {
    /// Wrap the dead-letter sender with zeroed counters and the given cadence.
    pub(crate) fn new(
        sink: Option<mpsc::Sender<F>>,
        log_every_n: usize,
        log_interval: Duration,
    ) -> Self {
        Self {
            sink,
            drops: DropTally::default(),
            last_log: Mutex::new(Instant::now()),
            #[cfg(loom)]
            reports: Mutex::new(Vec::new()),
            log_every_n,
            log_interval,
        }
    }

    /// Whether a dead-letter queue is configured to receive dropped frames.
    pub(crate) const fn has_queue(&self) -> bool { self.sink.is_some() }

    /// Hand `frame` to the dead-letter queue, recording a loss if that fails.
    ///
    /// A frame the dead-letter queue accepts is not a lost frame and is not
    /// counted, whatever the caller's drop policy was. With no dead-letter
    /// queue configured the policy's refusal is itself the loss, so it is
    /// counted as [`PushDropOutcome::NoDeadLetterQueue`]. Every counted loss
    /// also increments the exported `wireframe_push_drops_total` counter.
    ///
    /// A refused frame is dropped here without being inspected. The resulting
    /// diagnostic records only bounded metadata — the dead-letter state,
    /// priority, policy and frame type — never the frame's contents, which may
    /// carry application payload or secrets.
    pub(crate) fn route_or_count(&self, frame: F, priority: PushPriority, policy: PushPolicy) {
        let Some(queue) = &self.sink else {
            PushDropOutcome::NoDeadLetterQueue.record(policy);
            return;
        };
        // The frame is lost either way, so this is where it leaves ownership:
        // neither failure variant is unwrapped and the payload is never
        // formatted.
        let dlq_state = match queue.try_send(frame) {
            Ok(()) => return,
            Err(mpsc::error::TrySendError::Full(_)) => DlqState::Full,
            Err(mpsc::error::TrySendError::Closed(_)) => DlqState::Closed,
        };
        dlq_state.outcome().record(policy);
        let counted = self.drops.record_refusal();
        self.log_if_due(DropReport {
            counted,
            priority,
            policy,
            dlq_state,
        });
    }

    /// Take the diagnostic's pending count and emit a report when due.
    ///
    /// The warning describes why the triggering frame was lost and how often
    /// drops are reported; it never includes the frame's contents. The
    /// `trigger_*` fields describe only the frame that caused this report,
    /// while `dropped` aggregates every loss since the previous report. A
    /// count below `usize::MAX` is exact; a saturated take is flagged with
    /// `dropped_lower_bound=true`, and `dropped` then means "at least".
    fn log_if_due(&self, report: DropReport) {
        let DropReport {
            counted,
            priority,
            policy,
            dlq_state,
        } = report;
        let log_every_n = self.log_every_n;
        let log_interval = self.log_interval;
        let mut last_log = match self.last_log.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("DLQ last-log mutex poisoned; continuing with stale state");
                poisoned.into_inner()
            }
        };
        let should_log = (log_every_n != 0 && counted.is_multiple_of(log_every_n))
            || last_log.elapsed() > log_interval;
        if !should_log {
            return;
        }
        // Take the count and report what was taken. Reporting `dropped` and
        // then storing zero lost every increment another producer made in
        // between and reported drops a concurrent reset had already cleared,
        // so the log over-reported under contention. The same swap is the
        // boundary for saturation: a tally at `usize::MAX` cannot record the
        // next refusal, so the take marks its count as a lower bound rather
        // than presenting it as exact.
        let taken = self.drops.take();
        *last_log = Instant::now();
        // A logger that loses the race to another producer's swap has
        // nothing left to report.
        if taken.count() == 0 {
            return;
        }
        // Record the individual take before formatting anything, so a model
        // inspects exactly what the warning would have said.
        #[cfg(loom)]
        self.reports
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(taken);
        // Name the frame's type only. The payload is deliberately absent:
        // these logs may be shipped to aggregators with broader access than
        // the application's own DLQ consumer.
        //
        // `dropped` can aggregate losses from several priorities, policies or
        // dead-letter states, so the diagnostic fields are prefixed `trigger_`
        // to mark them as properties of the frame that fired this report.
        let frame_type = std::any::type_name::<F>();
        let dropped = taken.count();
        let dropped_lower_bound = taken.is_lower_bound();
        warn!(
            "DLQ dropped frames: trigger_dlq_state={dlq_state:?}, trigger_priority={priority:?}, \
             trigger_policy={policy:?}, frame_type={frame_type}, dropped={dropped}, \
             dropped_lower_bound={dropped_lower_bound}, log_every_n={log_every_n}, \
             log_interval={log_interval:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    //! Saturated accounting at the production refusal site.

    use std::time::Duration;

    use rstest::rstest;
    use tokio::sync::mpsc;
    use wireframe_testing::{LoggerHandle, logger};

    use super::{DeadLetterState, PushPolicy, PushPriority};

    /// Long enough that interval-based reporting cannot fire in a unit test.
    const LONG_INTERVAL: Duration = Duration::from_secs(3600);

    /// Marker the frame's `Debug` output would disclose if it were formatted.
    const LEAK_MARKER: &str = "saturated-frame-payload-6c1f";

    /// Frame whose `Debug` output would reveal its payload.
    struct SecretFrame;

    impl std::fmt::Debug for SecretFrame {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str(LEAK_MARKER)
        }
    }

    /// A saturated refusal reports `usize::MAX` as a lower bound, resets the
    /// tally, and never formats the frame.
    #[rstest]
    fn a_saturated_refusal_reports_a_lower_bound_without_the_payload(mut logger: LoggerHandle) {
        logger.clear();
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        let state = DeadLetterState::new(Some(sender), 1, LONG_INTERVAL);
        state.drops.seed_pending(usize::MAX - 1);

        state.route_or_count(SecretFrame, PushPriority::High, PushPolicy::DropIfFull);

        let records: Vec<(log::Level, String)> = std::iter::from_fn(|| logger.pop())
            .map(|record| (record.level(), record.args().to_owned()))
            .collect();
        // Other library tests can emit DLQ warnings without taking the global
        // logger handle, so only this test's frame type counts as its record.
        let warnings: Vec<&str> = records
            .iter()
            .filter(|(level, text)| {
                *level == log::Level::Warn
                    && text.contains("DLQ dropped frames")
                    && text.contains("SecretFrame")
            })
            .map(|(_, text)| text.as_str())
            .collect();
        let [warning] = warnings.as_slice() else {
            panic!("one saturated refusal must produce one warning: {records:?}");
        };
        assert!(
            warning.contains(&format!("dropped={}", usize::MAX)),
            "the warning must report the saturated count: {warning}"
        );
        assert!(
            warning.contains("dropped_lower_bound=true"),
            "the warning must flag the count as a lower bound: {warning}"
        );
        assert!(
            !records.iter().any(|(_, text)| text.contains(LEAK_MARKER)),
            "no record may disclose the frame payload: {records:?}"
        );
        assert_eq!(
            state.drops.pending(),
            0,
            "the report must take the whole pending count"
        );
    }
}
