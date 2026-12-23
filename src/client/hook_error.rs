//! Errors returned by fallible client request hooks.

use std::error::Error;

/// Failure returned by a contextual request hook.
///
/// The error is intentionally opaque: the client does not interpret a hook's
/// own failure, it only records it as the source of
/// [`ClientError::HookRejected`](super::ClientError::HookRejected).
///
/// # Examples
///
/// ```
/// use std::io;
///
/// use wireframe::client::ClientHookError;
///
/// let error = ClientHookError::new(io::Error::other("checksum mismatch"));
/// assert_eq!(error.to_string(), "checksum mismatch");
/// ```
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ClientHookError(#[from] Box<dyn Error + Send + Sync>);

impl ClientHookError {
    /// Wrap an error returned by a request hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::ClientHookError;
    ///
    /// let error = ClientHookError::new("frame rejected");
    /// assert_eq!(error.to_string(), "frame rejected");
    /// ```
    #[must_use]
    pub fn new(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self { Self(source.into()) }
}
