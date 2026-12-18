//! Accepted-closure bounds for the preamble callback setters.
//!
//! Each setter wraps a plain closure in an `Arc` and stores it in the success
//! or failure slot. These named bounds keep the public signatures readable and
//! let the setters share one shape without repeating an inline closure type.

use std::io;

use bincode::error::DecodeError;
use futures::future::BoxFuture;

use crate::server::{PreambleOutcome, PreambleWriteView};

/// Callback that selects what follows a successfully decoded preamble.
///
/// This is the accepted-closure form of
/// [`PreambleOutcomeHandler`](crate::server::PreambleOutcomeHandler): the
/// setter wraps it in an `Arc`, so the bound names only the callable shape.
pub trait OutcomeCallback<T>:
    for<'a> Fn(&'a T, &'a mut PreambleWriteView<'a>) -> BoxFuture<'a, io::Result<PreambleOutcome>>
    + Send
    + Sync
    + 'static
{
}

impl<T, F> OutcomeCallback<T> for F where
    F: for<'a> Fn(
            &'a T,
            &'a mut PreambleWriteView<'a>,
        ) -> BoxFuture<'a, io::Result<PreambleOutcome>>
        + Send
        + Sync
        + 'static
{
}

/// Callback invoked when a legacy bincode preamble fails to decode.
///
/// This is the accepted-closure form of
/// [`PreambleFailure`](crate::server::PreambleFailure), which the setter wraps
/// in an `Arc`.
pub trait FailureCallback:
    for<'a> Fn(&'a DecodeError, &'a mut tokio::net::TcpStream) -> BoxFuture<'a, io::Result<()>>
    + Send
    + Sync
    + 'static
{
}

impl<F> FailureCallback for F where
    F: for<'a> Fn(&'a DecodeError, &'a mut tokio::net::TcpStream) -> BoxFuture<'a, io::Result<()>>
        + Send
        + Sync
        + 'static
{
}
