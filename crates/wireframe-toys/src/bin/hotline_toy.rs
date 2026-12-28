//! Runnable Hotline toy server.
//!
//! The binary is the composition root: it reads `SERVER_ADDR` through an
//! injected environment reader, binds the toy server and runs until Ctrl-C.

#![forbid(unsafe_code)]

mod support;

use std::{env::VarError, io, net::SocketAddr};

use mockable::{DefaultEnv, Env};
use tokio::signal;
use wireframe_toys::hotline::server::hotline_toy;

/// Parse the listener address from an already-resolved `SERVER_ADDR` lookup.
fn parse_server_addr(raw: Result<String, VarError>) -> io::Result<SocketAddr> {
    let value = raw.map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "SERVER_ADDR must be set to a socket address",
        )
    })?;
    value.parse().map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("SERVER_ADDR must be a valid socket address: {error}"),
        )
    })
}

/// Bind and serve until shutdown is signalled.
async fn run() -> io::Result<()> {
    let addr = parse_server_addr(DefaultEnv.raw("SERVER_ADDR"))?;
    let bound = hotline_toy()
        .bind(addr)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let mut shutdown = Ok(());
    bound
        .run_with_shutdown(support::record_signal(signal::ctrl_c(), &mut shutdown))
        .await
        .map_err(|error| io::Error::other(error.to_string()))?;
    shutdown
}

fn main() -> io::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}
