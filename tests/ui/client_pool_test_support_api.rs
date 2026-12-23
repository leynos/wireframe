//! Check the `test-support` pool accessors stay exported and callable.
//!
//! Both accessors are compile-time gated, so a broken `cfg` would only show
//! up for downstream test crates. This fixture is the compile check for the
//! pool-size, strategy, and churn-observer surfaces added by #945.

use std::net::SocketAddr;

use wireframe::client::{
    ClientError,
    ClientPoolConfig,
    PoolAcquisitionStrategy,
    WireframeClient,
};

async fn inspect_pool(addr: SocketAddr) -> Result<usize, ClientError> {
    let config = ClientPoolConfig::default()
        .pool_size(2)
        .acquisition_strategy(PoolAcquisitionStrategy::ActorOnly);
    let pool = WireframeClient::builder().connect_pool(addr, config).await?;
    let lease = pool.acquire().await?;
    let observer = pool.task_churn_observer();
    let counters = observer
        .immediate_grants()
        .saturating_add(observer.handle_deregistrations());
    let _ = PoolAcquisitionStrategy::CallerFastPath.label();

    Ok(pool.pool_size()
        + lease.slot_id()
        + usize::try_from(counters).unwrap_or(usize::MAX))
}

fn main() { let _ = inspect_pool; }