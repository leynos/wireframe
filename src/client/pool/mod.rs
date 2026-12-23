//! Pooled client support built on per-socket `bb8` pools.
//!
//! Each pool slot owns one physical socket managed by `bb8`. Wireframe layers
//! admission permits across those slots so multiple callers can target the
//! same warm socket while transport access remains serialized per socket.

mod churn;
mod client_pool;
mod config;
mod core;
mod handle;
mod lease;
pub(super) mod managed;
mod manager;
mod policy;
mod scheduler;
mod slot;
#[cfg(any(test, feature = "test-support"))]
mod strategy;
mod sync;
#[cfg(test)]
mod test_support;

pub use churn::{PoolTaskChurn, PoolTaskChurnObserver};
pub use client_pool::WireframeClientPool;
pub use config::ClientPoolConfig;
pub use handle::PoolHandle;
pub use lease::PooledClientLease;
pub use policy::PoolFairnessPolicy;
#[cfg(any(test, feature = "test-support"))]
pub use strategy::PoolAcquisitionStrategy;
