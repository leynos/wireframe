//! The shareable handle that re-arms or disarms one connection's deadline.
//!
//! The deadline itself is one value in a [`watch`] channel. A handle writes
//! it, and the connection's [`InactivityTimer`](super::InactivityTimer) reads
//! it, so a re-arm from another task wakes the connection without a lock and
//! without the two sides sharing anything but the channel.

use std::{sync::Arc, time::Duration};

use tokio::{sync::watch, time::Instant};

use super::{ActivityEvent, ActivityRule, InactivityConfig, InactivityTimer};

/// State one connection's handles and timer share.
#[derive(Debug)]
struct Shared {
    /// Instant at which the deadline expires, absent while it is disarmed.
    deadline: watch::Sender<Option<Instant>>,
    /// Interval a re-arm adds to the current instant.
    period: Duration,
    /// Occurrences wireframe counts as activity by itself.
    rule: ActivityRule,
}

/// Re-arms or disarms one connection's inactivity deadline.
///
/// A connection with a configured deadline exposes its handle through
/// [`ConnectionContext::inactivity`](crate::hooks::ConnectionContext::inactivity).
/// The handle is cheap to clone and may be used from any task: a protocol
/// typically clones it in `on_connection_setup` and stores it beside the
/// connection's push handle.
///
/// A handle that outlives its connection is harmless; its calls then change
/// nothing anyone observes.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use wireframe::inactivity::{InactivityConfig, InactivityHandle};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let handle = InactivityHandle::armed(InactivityConfig::new(Duration::from_secs(60)));
/// assert!(handle.is_armed());
///
/// handle.disarm();
/// assert!(!handle.is_armed());
///
/// handle.touch();
/// assert!(handle.is_armed());
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct InactivityHandle {
    /// State shared with the connection's timer and every other clone.
    shared: Arc<Shared>,
}

impl InactivityHandle {
    /// Build a handle whose deadline is armed one period from now.
    ///
    /// A connection builds its own handle; the constructor is public so
    /// protocol code that uses a handle can be unit-tested without one. It
    /// reads Tokio's clock, so it must be called within a Tokio runtime.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::{InactivityConfig, InactivityHandle};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let handle = InactivityHandle::armed(InactivityConfig::new(Duration::from_secs(60)));
    ///
    /// assert_eq!(handle.period(), Duration::from_secs(60));
    /// # }
    /// ```
    #[must_use]
    pub fn armed(config: InactivityConfig) -> Self {
        let period = config.period();
        let (deadline, _) = watch::channel(deadline_after(period));
        Self {
            shared: Arc::new(Shared {
                deadline,
                period,
                rule: config.activity_rule(),
            }),
        }
    }

    /// Record activity: expire one full period from now.
    ///
    /// This arms a disarmed deadline as well as postponing an armed one.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::{InactivityConfig, InactivityHandle};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let handle = InactivityHandle::armed(InactivityConfig::new(Duration::from_secs(60)));
    /// handle.disarm();
    ///
    /// handle.touch();
    ///
    /// assert!(handle.is_armed());
    /// # }
    /// ```
    pub fn touch(&self) {
        let period = self.shared.period;
        // The clock is read inside the update, so concurrent touches publish
        // their deadlines in the order they read it: a touch that read the
        // clock earlier cannot overwrite a later one with an older deadline.
        self.shared
            .deadline
            .send_modify(|deadline| *deadline = deadline_after(period));
    }

    /// Stop the deadline expiring until it is next armed.
    ///
    /// Activity the configured [`ActivityRule`] counts arms it again, as does
    /// [`Self::touch`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::{InactivityConfig, InactivityHandle};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let handle = InactivityHandle::armed(InactivityConfig::new(Duration::from_secs(60)));
    ///
    /// handle.disarm();
    ///
    /// assert!(!handle.is_armed());
    /// # }
    /// ```
    pub fn disarm(&self) { self.shared.deadline.send_replace(None); }

    /// Return whether the deadline is currently armed.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::{InactivityConfig, InactivityHandle};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let handle = InactivityHandle::armed(InactivityConfig::new(Duration::from_secs(60)));
    ///
    /// assert!(handle.is_armed());
    /// # }
    /// ```
    #[must_use]
    pub fn is_armed(&self) -> bool { self.shared.deadline.borrow().is_some() }

    /// Return the interval without activity after which the deadline expires.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::{InactivityConfig, InactivityHandle};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let handle = InactivityHandle::armed(InactivityConfig::new(Duration::from_secs(60)));
    ///
    /// assert_eq!(handle.period(), Duration::from_secs(60));
    /// # }
    /// ```
    #[must_use]
    pub fn period(&self) -> Duration { self.shared.period }

    /// Re-arm the deadline when the configured rule counts `event`.
    pub(crate) fn record(&self, event: ActivityEvent) {
        if self.shared.rule.counts(event) {
            self.touch();
        }
    }

    /// Build the timer the connection loop waits on.
    pub(crate) fn timer(&self) -> InactivityTimer {
        InactivityTimer::new(self.clone(), self.shared.deadline.subscribe())
    }
}

/// Return the instant one `period` from now.
///
/// A period too long for the clock to represent leaves the deadline disarmed:
/// it could never be reached, and adding it unchecked would panic.
fn deadline_after(period: Duration) -> Option<Instant> { Instant::now().checked_add(period) }
