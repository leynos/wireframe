//! Preamble exchange logic for wireframe client connections.
//!
//! This module handles writing the client preamble to the server and invoking
//! success/failure callbacks during the connection handshake phase.

use std::{io, sync::Arc, time::Duration};

use bincode::Encode;
use futures::future::BoxFuture;
use log::error;
use tokio::{net::TcpStream, time::timeout};

use super::{
    ClientError,
    ClientPreambleFailureHandler,
    ClientPreambleSuccessHandler,
    ClientStream,
};
use crate::preamble::write_preamble;

/// Holds optional preamble configuration for the client builder.
///
/// The stream parameter is the concrete type the callbacks read from. It
/// defaults to [`TcpStream`] and is retyped by
/// [`WireframeClientBuilder::for_stream`](super::WireframeClientBuilder::for_stream)
/// before supplied-stream callbacks are registered.
pub(crate) struct PreambleConfig<P, T = TcpStream> {
    /// Encoded handshake value sent before length-delimited frames.
    pub(crate) preamble: P,
    /// Callback that may read handshake response bytes for the codec.
    pub(crate) on_success: Option<ClientPreambleSuccessHandler<P, T>>,
    /// Best-effort callback invoked after a failed handshake.
    pub(crate) on_failure: Option<ClientPreambleFailureHandler<T>>,
    /// Optional bound for the complete write-and-success-callback exchange.
    pub(crate) timeout: Option<Duration>,
}

impl<P, T> Clone for PreambleConfig<P, T>
where
    P: Clone,
{
    fn clone(&self) -> Self {
        Self {
            preamble: self.preamble.clone(),
            on_success: self.on_success.clone(),
            on_failure: self.on_failure.clone(),
            timeout: self.timeout,
        }
    }
}

impl<P, T> PreambleConfig<P, T>
where
    P: Encode + Send + Sync + 'static,
{
    /// Create a new preamble configuration with just the preamble value.
    pub(crate) fn new(preamble: P) -> Self {
        Self {
            preamble,
            on_success: None,
            on_failure: None,
            timeout: None,
        }
    }

    /// Set the timeout for the preamble exchange.
    pub(crate) const fn set_timeout(&mut self, timeout: Duration) { self.timeout = Some(timeout); }

    /// Set the success handler.
    pub(crate) fn set_success_handler<H>(&mut self, handler: H)
    where
        H: for<'a> Fn(&'a P, &'a mut T) -> BoxFuture<'a, io::Result<Vec<u8>>>
            + Send
            + Sync
            + 'static,
    {
        self.on_success = Some(Arc::new(handler));
    }

    /// Set the failure handler.
    pub(crate) fn set_failure_handler<H>(&mut self, handler: H)
    where
        H: for<'a> Fn(&'a ClientError, &'a mut T) -> BoxFuture<'a, io::Result<()>>
            + Send
            + Sync
            + 'static,
    {
        self.on_failure = Some(Arc::new(handler));
    }
}

impl<P, T> PreambleConfig<P, T> {
    /// Re-type a configuration that has no stream-typed callbacks.
    ///
    /// [`for_stream`](super::WireframeClientBuilder::for_stream) must be called
    /// before a preamble callback is registered, because a callback's type
    /// cannot be moved to another stream type. Misordering is a programming
    /// error, so it is rejected in every build profile rather than silently
    /// discarding the callbacks in release builds.
    pub(crate) fn retype_stream<W>(self) -> PreambleConfig<P, W> {
        assert!(
            self.on_success.is_none() && self.on_failure.is_none(),
            "for_stream must be called before registering preamble callbacks",
        );
        PreambleConfig {
            preamble: self.preamble,
            on_success: None,
            on_failure: None,
            timeout: self.timeout,
        }
    }
}

/// Re-type an optional preamble configuration that has no stream callbacks.
///
/// This names the target stream type for `.map` without a closure, which keeps
/// inference on the generic [`PreambleConfig::retype_stream`] call.
pub(crate) fn retype_preamble<P, T, W>(config: PreambleConfig<P, T>) -> PreambleConfig<P, W> {
    config.retype_stream()
}

/// Perform the preamble exchange: write preamble, invoke success callback.
pub(crate) async fn perform_preamble_exchange<P, T>(
    stream: &mut T,
    config: PreambleConfig<P, T>,
) -> Result<Vec<u8>, ClientError>
where
    P: Encode + Send + Sync + 'static,
    T: ClientStream,
{
    let PreambleConfig {
        preamble,
        on_success,
        on_failure,
        timeout: preamble_timeout,
    } = config;

    let result = run_preamble_exchange(stream, &preamble, on_success, preamble_timeout).await;

    // On failure, invoke the failure callback if registered.
    if let Err(ref err) = result {
        invoke_failure_handler(stream, err, on_failure.as_ref()).await;
    }

    result
}

/// Execute the preamble write and success callback, with optional timeout.
async fn run_preamble_exchange<P, T>(
    stream: &mut T,
    preamble: &P,
    on_success: Option<ClientPreambleSuccessHandler<P, T>>,
    preamble_timeout: Option<Duration>,
) -> Result<Vec<u8>, ClientError>
where
    P: Encode + Send + Sync + 'static,
    T: ClientStream,
{
    let exchange = async {
        // Write the preamble.
        write_preamble(stream, preamble)
            .await
            .map_err(ClientError::PreambleEncode)?;

        // Invoke success callback if registered, collecting leftover bytes.
        match on_success.as_ref() {
            Some(handler) => handler(preamble, stream)
                .await
                .map_err(ClientError::PreambleRead),
            None => Ok(Vec::new()),
        }
    };

    // Apply timeout if configured.
    match preamble_timeout {
        Some(limit) => timeout(limit, exchange)
            .await
            .unwrap_or(Err(ClientError::PreambleTimeout)),
        None => exchange.await,
    }
}

/// Invoke the failure handler if one is registered.
async fn invoke_failure_handler<T>(
    stream: &mut T,
    err: &ClientError,
    on_failure: Option<&ClientPreambleFailureHandler<T>>,
) where
    T: ClientStream,
{
    if let Some(handler) = on_failure
        && let Err(e) = handler(err, stream).await
    {
        error!("preamble failure handler error: {e}");
    }
}
