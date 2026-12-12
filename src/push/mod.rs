//! Prioritized queues used for asynchronously pushing frames to a connection.
//!
//! # Overview
//! Expose prioritized push queues and their handle. Construct via a fluent
//! builder.
//!
//! # Example
//! ```rust,no_run
//! use wireframe::push::PushQueues;
//!
//! let (queues, handle) = PushQueues::<u8>::builder()
//!     .high_capacity(8)
//!     .low_capacity(8)
//!     .unlimited() // disables rate limiting
//!     .build()
//!     .expect("failed to build PushQueues");
//! # drop((queues, handle));
//! ```

pub(crate) mod queues;

pub(crate) use self::queues::{FrameLike, PushHandleInner};
pub use self::queues::{
    MAX_PUSH_RATE,
    PushConfigError,
    PushError,
    PushHandle,
    PushPolicy,
    PushPriority,
    PushQueues,
    PushQueuesBuilder,
    PushWaitCounters,
};
