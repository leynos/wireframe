//! Per-connection inactivity deadlines.
//!
//! A protocol often has to act when a connection has done nothing useful for a
//! protocol-defined period: MQTT closes after one and a half keep-alive
//! intervals, IEC 60870-5-104 sends a test frame, and other protocols only
//! mark the session idle. This module provides the connection-scoped deadline
//! those rules are built on.
//!
//! The split of responsibilities is deliberate:
//!
//! - wireframe owns the clock, the timer, and cancellation. The deadline runs on Tokio's clock, the
//!   same one every other timer in the connection loop uses, so a test drives it with a paused
//!   runtime.
//! - The application decides what counts as activity. [`InactivityConfig`] selects an
//!   [`ActivityRule`] for automatic re-arming, and an [`InactivityHandle`] re-arms or disarms the
//!   deadline from any task.
//! - The expiry is delivered on the connection's own task, through
//!   [`WireframeProtocol::on_inactivity_expired`](crate::hooks::WireframeProtocol::on_inactivity_expired).
//!   The callback may queue frames through [`InactivityExpiry`] and answers with an
//!   [`InactivityDecision`].
//!
//! Bytes of a frame that has not finished arriving never count as activity:
//! the deadline observes decoded frames at the earliest, and by default only
//! completed logical messages.

mod expiry;
mod handle;
mod timer;

use std::time::Duration;

pub use expiry::{InactivityDecision, InactivityExpiry};
pub use handle::InactivityHandle;
pub(crate) use timer::{InactivityTimer, expired};

/// Smallest permitted inactivity period.
///
/// A zero period would expire on every pass of the connection loop, so a
/// callback that re-arms would spin the task.
const MIN_PERIOD: Duration = Duration::from_millis(1);

/// What wireframe treats as activity when it re-arms the deadline itself.
///
/// The rule covers only automatic re-arming. Whatever the rule, the
/// application can re-arm the deadline itself through an
/// [`InactivityHandle`].
///
/// # Examples
///
/// ```
/// use wireframe::inactivity::ActivityRule;
///
/// assert_eq!(ActivityRule::default(), ActivityRule::CompletedMessage);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum ActivityRule {
    /// A completed logical message, and the end of the reply to one.
    ///
    /// A fragment, or a frame that only continues a multi-frame message, does
    /// not re-arm the deadline: a peer cannot hold a connection open by
    /// trickling a message it never finishes. Nor does a reply a streaming
    /// handler sends before its request body has finished arriving.
    #[default]
    CompletedMessage,
    /// Every decoded inbound frame, as well as everything
    /// [`Self::CompletedMessage`] counts.
    ///
    /// Choose this when the protocol treats a complete physical frame as
    /// activity even if the logical message it belongs to is unfinished.
    InboundFrame,
    /// Nothing: only an [`InactivityHandle`] re-arms the deadline.
    Manual,
}

/// An occurrence on the connection that a rule may count as activity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ActivityEvent {
    /// The codec decoded one inbound frame.
    FrameDecoded,
    /// An inbound frame completed a logical message.
    MessageCompleted,
    /// A reply cycle ended, whether or not it answered a completed message.
    CommandEnded,
}

impl ActivityRule {
    /// Return whether `event` re-arms a deadline governed by this rule.
    pub(crate) const fn counts(self, event: ActivityEvent) -> bool {
        match self {
            Self::CompletedMessage => !matches!(event, ActivityEvent::FrameDecoded),
            Self::InboundFrame => true,
            Self::Manual => false,
        }
    }
}

/// What the reply a connection is about to write answers.
///
/// The end of a reply is activity only as the close of a completed message's
/// cycle. A streaming handler may answer before its request body has finished
/// arriving, and that reply must not re-arm the deadline: the peer has still
/// completed nothing. The path that forwards a reply therefore names its
/// subject, so the reply is attributed to its own request rather than to
/// whichever message completed most recently.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ReplySubject {
    /// A message that arrived in full, which is the ordinary case.
    #[default]
    CompletedMessage,
    /// A streaming request whose body had not finished arriving.
    UnfinishedMessage,
}

impl ReplySubject {
    /// Return whether `event` is activity when the reply answers this subject.
    ///
    /// Inbound events always are; the end of a reply is only when the reply
    /// answers a completed message.
    pub(crate) const fn admits(self, event: ActivityEvent) -> bool {
        !matches!(
            (self, event),
            (Self::UnfinishedMessage, ActivityEvent::CommandEnded)
        )
    }
}

/// Configuration for a connection's inactivity deadline.
///
/// Install one with
/// [`WireframeApp::inactivity`](crate::app::WireframeApp::inactivity). Each
/// connection then arms its own deadline when it starts, and re-arms it
/// according to the [`ActivityRule`].
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use wireframe::inactivity::{ActivityRule, InactivityConfig};
///
/// let config = InactivityConfig::new(Duration::from_secs(90)).rearm_on(ActivityRule::Manual);
///
/// assert_eq!(config.period(), Duration::from_secs(90));
/// assert_eq!(config.activity_rule(), ActivityRule::Manual);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InactivityConfig {
    /// Interval without activity after which the deadline expires.
    period: Duration,
    /// Occurrences wireframe counts as activity by itself.
    rule: ActivityRule,
}

impl InactivityConfig {
    /// Expire a connection's deadline after `period` without activity.
    ///
    /// The period is raised to one millisecond when it is shorter, so a
    /// callback that re-arms cannot spin the connection task. Activity is a
    /// completed logical message until [`Self::rearm_on`] says otherwise.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::InactivityConfig;
    ///
    /// let config = InactivityConfig::new(Duration::ZERO);
    ///
    /// assert_eq!(config.period(), Duration::from_millis(1));
    /// ```
    #[must_use]
    pub fn new(period: Duration) -> Self {
        Self {
            period: period.max(MIN_PERIOD),
            rule: ActivityRule::default(),
        }
    }

    /// Choose what wireframe counts as activity by itself.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::{ActivityRule, InactivityConfig};
    ///
    /// let config =
    ///     InactivityConfig::new(Duration::from_secs(30)).rearm_on(ActivityRule::InboundFrame);
    ///
    /// assert_eq!(config.activity_rule(), ActivityRule::InboundFrame);
    /// ```
    #[must_use]
    pub const fn rearm_on(mut self, rule: ActivityRule) -> Self {
        self.rule = rule;
        self
    }

    /// Return the interval without activity after which the deadline expires.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::InactivityConfig;
    ///
    /// assert_eq!(
    ///     InactivityConfig::new(Duration::from_secs(5)).period(),
    ///     Duration::from_secs(5)
    /// );
    /// ```
    #[must_use]
    pub const fn period(&self) -> Duration { self.period }

    /// Return the occurrences wireframe counts as activity by itself.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::inactivity::{ActivityRule, InactivityConfig};
    ///
    /// assert_eq!(
    ///     InactivityConfig::new(Duration::from_secs(5)).activity_rule(),
    ///     ActivityRule::CompletedMessage
    /// );
    /// ```
    #[must_use]
    pub const fn activity_rule(&self) -> ActivityRule { self.rule }
}

#[cfg(test)]
mod tests;
