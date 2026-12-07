//! Example demonstrating enumerated packet types with middleware routing.
//!
//! The application registers one route plus middleware that decodes the inner
//! frame, logs the packet variant, and rejects malformed application payloads
//! before they reach the handler. The serializer validates peer-declared
//! header and string lengths against the bytes that remain, so a small frame
//! cannot make bincode reserve a large map.

#![forbid(unsafe_code)]

#[path = "packet_enum_impl/mod.rs"]
mod packet_enum_impl;

use std::net::SocketAddr;

use mockable::{DefaultEnv, Env};
use tokio::signal;
use tracing::{info, warn};
use wireframe::server::WireframeServer;

use self::packet_enum_impl::app::build_app;

/// Fallback listener address used when `SERVER_ADDR` is not configured.
const DEFAULT_ADDR: &str = "127.0.0.1:7879";

/// Validate a listener address from an already-performed environment lookup.
///
/// The lookup result is injected rather than read here, so the fallback and
/// validation rules are testable without mutating the process environment.
fn parse_server_addr(addr: &Result<String, std::env::VarError>) -> std::io::Result<SocketAddr> {
    let addr_str = addr.as_deref().unwrap_or(DEFAULT_ADDR);
    addr_str.parse().map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("SERVER_ADDR must be a valid socket address: {error}"),
        )
    })
}

/// Initialize tracing, bind the listener, and serve until shutdown is signalled.
///
/// This is the executable's composition root and the only place that captures
/// `SERVER_ADDR` from the process environment. The capture is handed to
/// [`parse_server_addr`] as a value, keeping the parsing rules free of ambient
/// state.
async fn run() -> std::io::Result<()> {
    drop(tracing_subscriber::fmt::try_init());
    let app = build_app().map_err(|error| std::io::Error::other(error.to_string()))?;
    let server = WireframeServer::from_app(app)
        .bind(parse_server_addr(&DefaultEnv.raw("SERVER_ADDR"))?)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    server
        .run_with_shutdown(async {
            match signal::ctrl_c().await {
                Ok(()) => info!("packet_enum server received shutdown signal"),
                Err(error) => warn!("failed waiting for shutdown signal: {error}"),
            }
        })
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))
}

fn main() -> std::io::Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

#[cfg(test)]
mod tests {
    //! Verifies listener address parsing without mutating the process environment.

    use std::{env::VarError, ffi::OsString, io, net::SocketAddr};

    use rstest::rstest;

    use super::{DEFAULT_ADDR, parse_server_addr};

    #[rstest]
    #[case::missing(VarError::NotPresent)]
    #[case::non_unicode(VarError::NotUnicode(OsString::from("raw value")))]
    fn uses_default_when_lookup_fails(#[case] error: VarError) -> Result<(), io::Error> {
        let addr = parse_server_addr(&Err(error))?;
        let expected = DEFAULT_ADDR
            .parse::<SocketAddr>()
            .map_err(io::Error::other)?;
        assert_eq!(addr, expected);
        Ok(())
    }

    #[rstest]
    #[case::ipv4("127.0.0.1:9000", SocketAddr::from(([127u8, 0, 0, 1], 9000)))]
    #[case::ipv6("[::1]:9000", SocketAddr::from(([0u16, 0, 0, 0, 0, 0, 0, 1], 9000)))]
    fn accepts_configured_address(
        #[case] configured: &str,
        #[case] expected: SocketAddr,
    ) -> Result<(), io::Error> {
        let addr = parse_server_addr(&Ok(configured.to_owned()))?;
        assert_eq!(addr, expected);
        Ok(())
    }

    #[test]
    fn rejects_empty_configured_address() -> Result<(), io::Error> {
        let error = parse_server_addr(&Ok(String::new()))
            .expect_err("an empty configured address must fail rather than fall back");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn rejects_malformed_configured_address() -> Result<(), io::Error> {
        let error = parse_server_addr(&Ok("not-an-address".to_string()))
            .expect_err("malformed configured address must fail");
        assert_eq!(
            error.kind(),
            io::ErrorKind::InvalidInput,
            "error.kind() should equal io::ErrorKind::InvalidInput"
        );
        assert_eq!(
            error.to_string(),
            "SERVER_ADDR must be a valid socket address: invalid socket address syntax",
            "error.to_string() should equal \"SERVER_ADDR must be a valid socket address: invalid \
             socket address syntax\""
        );
        Ok(())
    }
}
