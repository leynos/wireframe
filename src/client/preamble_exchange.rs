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
    ClientPreambleReplyHandler,
    ClientStream,
    PreambleExchangeError,
};
use crate::preamble::{PreambleWriteError, encode_and_write_preamble};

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
    pub(crate) on_reply: Option<ClientPreambleReplyHandler<P, T>>,
    /// Best-effort callback invoked after a failed handshake.
    pub(crate) on_failure: Option<ClientPreambleFailureHandler<T>>,
}

impl<P, T> Clone for PreambleConfig<P, T>
where
    P: Clone,
{
    fn clone(&self) -> Self {
        Self {
            preamble: self.preamble.clone(),
            on_reply: self.on_reply.clone(),
            on_failure: self.on_failure.clone(),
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
            on_reply: None,
            on_failure: None,
        }
    }

    /// Set the legacy success handler, adapting its I/O errors.
    ///
    /// The adapter never reinterprets an [`io::Error`] as a protocol
    /// rejection, so a legacy handler cannot silently gain the new meaning.
    pub(crate) fn set_success_handler<H>(&mut self, handler: H)
    where
        H: for<'a> Fn(&'a P, &'a mut T) -> BoxFuture<'a, io::Result<Vec<u8>>>
            + Send
            + Sync
            + 'static,
    {
        self.on_reply = Some(adapt_success_handler(handler));
    }

    /// Set the reply handler that can report typed protocol rejections.
    pub(crate) fn set_reply_handler<H>(&mut self, handler: H)
    where
        H: for<'a> Fn(&'a P, &'a mut T) -> BoxFuture<'a, Result<Vec<u8>, PreambleExchangeError>>
            + Send
            + Sync
            + 'static,
    {
        self.on_reply = Some(Arc::new(handler));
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
            self.on_reply.is_none() && self.on_failure.is_none(),
            "for_stream must be called before registering preamble callbacks",
        );
        PreambleConfig {
            preamble: self.preamble,
            on_reply: None,
            on_failure: None,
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

/// Adapt a legacy `io::Result` success handler to the reply-handler form.
fn adapt_success_handler<P, T, H>(handler: H) -> ClientPreambleReplyHandler<P, T>
where
    P: Send + Sync + 'static,
    H: for<'a> Fn(&'a P, &'a mut T) -> BoxFuture<'a, io::Result<Vec<u8>>> + Send + Sync + 'static,
{
    Arc::new(move |preamble, stream| {
        let response = handler(preamble, stream);
        Box::pin(async move { response.await.map_err(PreambleExchangeError::Io) })
    })
}

/// Map a staged write failure onto the public client error.
pub(crate) fn client_error_for_write_error(error: PreambleWriteError) -> ClientError {
    match error {
        PreambleWriteError::Encode(source) => ClientError::PreambleEncode(source),
        PreambleWriteError::Io { inner, .. } => ClientError::PreambleWrite(inner),
    }
}

/// Map a reply-handler failure onto the public client error.
pub(crate) fn client_error_for_exchange_error(error: PreambleExchangeError) -> ClientError {
    match error {
        PreambleExchangeError::Io(source) => ClientError::PreambleRead(source),
        PreambleExchangeError::Rejected(source) => ClientError::PreambleRejected(source),
    }
}

/// Perform the preamble exchange: write preamble, invoke the reply callback.
pub(crate) async fn perform_preamble_exchange<P, T>(
    stream: &mut T,
    config: PreambleConfig<P, T>,
    preamble_timeout: Option<Duration>,
) -> Result<Vec<u8>, ClientError>
where
    P: Encode + Send + Sync + 'static,
    T: ClientStream,
{
    let PreambleConfig {
        preamble,
        on_reply,
        on_failure,
    } = config;

    let result = run_preamble_exchange(stream, &preamble, on_reply, preamble_timeout).await;

    // On failure, invoke the failure callback if registered.
    if let Err(ref err) = result {
        invoke_failure_handler(stream, err, on_failure.as_ref()).await;
    }

    result
}

/// Execute the preamble write and reply callback, with optional timeout.
async fn run_preamble_exchange<P, T>(
    stream: &mut T,
    preamble: &P,
    on_reply: Option<ClientPreambleReplyHandler<P, T>>,
    preamble_timeout: Option<Duration>,
) -> Result<Vec<u8>, ClientError>
where
    P: Encode + Send + Sync + 'static,
    T: ClientStream,
{
    let exchange = async {
        // Write the preamble. Encoding and transport failures are distinct.
        encode_and_write_preamble(stream, preamble)
            .await
            .map_err(client_error_for_write_error)?;

        // Invoke the reply callback if registered, collecting leftover bytes.
        match on_reply.as_ref() {
            Some(handler) => handler(preamble, stream)
                .await
                .map_err(client_error_for_exchange_error),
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
