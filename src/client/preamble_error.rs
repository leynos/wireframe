//! Errors a client preamble reply handler may report.
//!
//! A reply handler can fail because it could not read the server's response,
//! or because the protocol response refused the preamble. Keeping those cases
//! separate lets a caller match a protocol-defined rejection without wrapping
//! it in an [`io::Error`] and downcasting that.

use std::{error::Error, io};

/// Error returned by a client preamble reply handler.
///
/// [`Io`](Self::Io) covers a reply the handler could not read or decode; the
/// client maps it to
/// [`ClientError::PreambleRead`](crate::client::ClientError::PreambleRead).
/// [`Rejected`](Self::Rejected) carries a protocol-defined refusal; the client
/// maps it to
/// [`ClientError::PreambleRejected`](crate::client::ClientError::PreambleRejected),
/// keeping the original error available through [`Error::source`].
///
/// # Examples
///
/// ```
/// use std::io;
///
/// use wireframe::client::PreambleExchangeError;
///
/// let unreadable = PreambleExchangeError::from(io::Error::other("short reply"));
/// assert!(matches!(unreadable, PreambleExchangeError::Io(_)));
///
/// let refused = PreambleExchangeError::rejected("status 3");
/// assert!(refused.to_string().contains("status 3"));
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PreambleExchangeError {
    /// The handler could not read or decode the server's reply.
    #[error("failed to read preamble response: {0}")]
    Io(#[from] io::Error),
    /// The handler rejected the server's reply with protocol-defined data.
    ///
    /// The client surfaces this as
    /// [`ClientError::PreambleRejected`](crate::client::ClientError::PreambleRejected),
    /// preserving the error through [`Error::source`].
    #[error("preamble rejected: {0}")]
    Rejected(#[source] Box<dyn Error + Send + Sync>),
}

impl PreambleExchangeError {
    /// Build a rejection carrying protocol-defined data.
    ///
    /// The value is boxed into the rejection and remains reachable through
    /// [`Error::source`] on the resulting
    /// [`ClientError::PreambleRejected`](crate::client::ClientError::PreambleRejected).
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::PreambleExchangeError;
    ///
    /// let error = PreambleExchangeError::rejected("status 3");
    /// assert_eq!(error.to_string(), "preamble rejected: status 3");
    /// ```
    #[must_use]
    pub fn rejected(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::Rejected(error.into())
    }
}
