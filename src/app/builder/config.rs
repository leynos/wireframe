//! General configuration methods for `WireframeApp`.

use std::num::NonZeroUsize;

use super::WireframeApp;
use crate::{
    app::{
        MemoryBudgets,
        MessageAssemblyConfig,
        Packet,
        builder_defaults::{MAX_READ_TIMEOUT_MS, MIN_READ_TIMEOUT_MS, default_fragmentation},
    },
    codec::FrameCodec,
    fragment::FragmentationConfig,
    inactivity::InactivityConfig,
    serializer::Serializer,
};

impl<S, C, E, F> WireframeApp<S, C, E, F>
where
    S: Serializer + Send + Sync,
    C: Send + 'static,
    E: Packet,
    F: FrameCodec,
{
    /// Configure the inbound read wake-up interval in milliseconds.
    ///
    /// Clamped between 1 and 86,400,000 milliseconds (24 h). When the interval
    /// elapses without a frame, the connection purges expired partial messages
    /// and keeps waiting: this does not close an idle connection. Use
    /// [`Self::inactivity`] to bound idle time.
    #[must_use]
    pub fn read_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.read_timeout_ms = timeout_ms.clamp(MIN_READ_TIMEOUT_MS, MAX_READ_TIMEOUT_MS);
        self
    }

    /// Arm an inactivity deadline on every connection.
    ///
    /// Each connection expires its own deadline after the configured period
    /// without activity. What counts as activity is the configuration's
    /// [`ActivityRule`](crate::inactivity::ActivityRule): by default a
    /// completed logical message, so the bytes of an unfinished frame or
    /// message never postpone the expiry.
    ///
    /// The expiry is delivered on the connection's own task to
    /// [`WireframeProtocol::on_inactivity_expired`](crate::hooks::WireframeProtocol::on_inactivity_expired),
    /// which may queue frames and chooses whether to close, wait another
    /// period, or disarm the deadline. Without a protocol the connection is
    /// closed. This is independent of [`Self::read_timeout_ms`], which never
    /// closes a connection.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::{app::WireframeApp, inactivity::InactivityConfig};
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// // Close any connection that completes no message for two minutes.
    /// let app: WireframeApp =
    ///     WireframeApp::new()?.inactivity(InactivityConfig::new(Duration::from_secs(120)));
    /// # let _ = app;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub const fn inactivity(mut self, config: InactivityConfig) -> Self {
        self.inactivity = Some(config);
        self
    }

    /// Override the fragmentation configuration.
    ///
    /// Provide `None` to disable fragmentation entirely.
    #[must_use]
    pub const fn fragmentation(mut self, config: Option<FragmentationConfig>) -> Self {
        self.fragmentation = config;
        self
    }

    /// Configure per-connection memory budgets for inbound buffering.
    ///
    /// These budgets apply across the inbound assembly pipeline. Message
    /// assembly uses them for per-frame rejection, and retained fragment and
    /// assembly bytes together drive soft-pressure read pacing and hard-cap
    /// connection aborts.
    #[must_use]
    pub const fn memory_budgets(mut self, budgets: MemoryBudgets) -> Self {
        self.memory_budgets = Some(budgets);
        self
    }

    /// Cap the number of message assemblies that may be in flight at once.
    ///
    /// Each connection enforces the cap when a first frame would start a new
    /// assembly. The default is 64, matching the fragment reassembler's
    /// concurrency cap. A first frame that would exceed the cap is rejected
    /// through the existing deserialization-failure policy.
    ///
    /// `NonZeroUsize::MAX` is effectively unbounded. Directly constructed
    /// [`MessageAssemblyState`](crate::message_assembler::MessageAssemblyState)
    /// values remain uncapped unless configured explicitly.
    #[must_use]
    pub const fn max_concurrent_assemblies(mut self, limit: NonZeroUsize) -> Self {
        self.message_assembly = self.message_assembly.with_max_concurrent_assemblies(limit);
        self
    }

    /// Configure message assembly independently of transport fragmentation.
    ///
    /// The configuration sets the largest assembled message and the expiry of
    /// an incomplete one for an installed
    /// [`MessageAssembler`](crate::message_assembler::MessageAssembler),
    /// whether or not fragmentation is enabled. A setting left unset keeps the
    /// value derived from the fragmentation configuration or, when
    /// fragmentation is disabled, from the codec's `max_frame_length`. The
    /// codec's `max_frame_length` and the read buffer it sizes are unaffected.
    ///
    /// When [`memory_budgets`](Self::memory_budgets) is not called, the derived
    /// budgets grow with an explicit size cap so they never contradict it. An
    /// explicit budget is honoured as written, and the stricter of it and the
    /// size cap applies.
    ///
    /// This replaces the whole assembly configuration, including a cap set
    /// earlier through
    /// [`max_concurrent_assemblies`](Self::max_concurrent_assemblies).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::{num::NonZeroUsize, time::Duration};
    ///
    /// use wireframe::app::{MessageAssemblyConfig, WireframeApp};
    ///
    /// let config = MessageAssemblyConfig::new()
    ///     .with_max_message_size(NonZeroUsize::new(1024 * 1024).expect("non-zero"))
    ///     .with_expiry(Duration::from_secs(5));
    /// let app: WireframeApp = WireframeApp::new()
    ///     .expect("builder")
    ///     .message_assembly(config);
    /// let _ = app;
    /// ```
    #[must_use]
    pub const fn message_assembly(mut self, config: MessageAssemblyConfig) -> Self {
        self.message_assembly = config;
        self
    }

    /// Enable transport fragmentation using codec-derived defaults.
    ///
    /// The derived settings are bounded by the current frame codec budget.
    /// Call this after `with_codec` or `buffer_capacity` so defaults align with
    /// the final frame length.
    #[must_use]
    pub fn enable_fragmentation(mut self) -> Self {
        self.fragmentation = default_fragmentation(self.codec.max_frame_length());
        self
    }
}
