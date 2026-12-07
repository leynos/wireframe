//! Type erasure for protocol errors at the application builder boundary.
//!
//! [`WireframeApp`](crate::app::WireframeApp) is not generic over a protocol
//! error type: adding one would thread a fifth type parameter through the
//! builder, the prepared application, the server, and the middleware chain for
//! the sake of one callback. The builder instead erases the error. A handler
//! registered with
//! [`route_fallible_response`](crate::app::WireframeApp::route_fallible_response)
//! raises a typed error, the runtime carries it as an
//! [`ErasedProtocolError`], and the installed protocol recovers the typed
//! value before [`WireframeProtocol::handle_error`] runs. See
//! [ADR 0023](https://github.com/leynos/wireframe/blob/main/docs/adrs/adr-0023-erase-the-protocol-error-at-the-application-builder.md).

use std::{
    any::{Any, TypeId},
    fmt,
};

use futures::StreamExt;

use super::{ConnectionContext, WireframeProtocol};
use crate::{
    codec::EofError,
    inactivity::{InactivityDecision, InactivityExpiry},
    push::PushHandle,
    response::{Response, WireframeError},
};

/// Formats the erased value through the `Debug` implementation of its type.
type DebugFormatter = fn(&(dyn Any + Send + Sync), &mut fmt::Formatter<'_>) -> fmt::Result;

/// A protocol error whose concrete type has been erased.
///
/// The application runtime carries every protocol error raised by a
/// [`route_fallible_response`](crate::app::WireframeApp::route_fallible_response)
/// handler in this form, so one application type serves protocols with different
/// [`WireframeProtocol::ProtocolError`] types. The value keeps its type's
/// `Debug` output and name, so a log line still identifies the error after
/// erasure.
///
/// The erased value must be `Send + Sync`: a connection task holds shared
/// references to its response state across suspension points, which is the
/// same reason `Box<dyn Error + Send + Sync>` is the conventional boxed error.
///
/// # Examples
///
/// ```rust
/// use wireframe::hooks::ErasedProtocolError;
///
/// #[derive(Debug, PartialEq)]
/// struct QuotaExceeded(u32);
///
/// let erased = ErasedProtocolError::new(QuotaExceeded(7));
/// assert!(erased.is::<QuotaExceeded>());
/// assert_eq!(format!("{erased:?}"), "QuotaExceeded(7)");
///
/// let erased = erased.downcast::<String>().expect_err("not a string");
/// assert_eq!(
///     erased.downcast::<QuotaExceeded>().ok(),
///     Some(QuotaExceeded(7))
/// );
/// ```
pub struct ErasedProtocolError {
    /// The typed error, boxed behind [`Any`] so it can be recovered.
    value: Box<dyn Any + Send + Sync>,
    /// Name of the erased type, kept for diagnostics.
    type_name: &'static str,
    /// Formatter monomorphized for the erased type.
    debug: DebugFormatter,
}

impl ErasedProtocolError {
    /// Erase the type of `error`.
    ///
    /// Erasing an `ErasedProtocolError` returns it unchanged rather than
    /// wrapping it a second time, so a value that crosses the boundary twice
    /// can still be downcast to its original type.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ErasedProtocolError;
    ///
    /// let once = ErasedProtocolError::new(42_u16);
    /// let twice = ErasedProtocolError::new(once);
    /// assert_eq!(twice.downcast::<u16>().ok(), Some(42));
    /// ```
    #[must_use]
    pub fn new<T>(error: T) -> Self
    where
        T: fmt::Debug + Send + Sync + 'static,
    {
        let boxed: Box<dyn Any + Send + Sync> = Box::new(error);
        match boxed.downcast::<Self>() {
            Ok(already_erased) => *already_erased,
            Err(value) => Self {
                value,
                type_name: std::any::type_name::<T>(),
                debug: debug_as::<T>,
            },
        }
    }

    /// Report whether the erased value has type `T`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ErasedProtocolError;
    ///
    /// let erased = ErasedProtocolError::new("timeout");
    /// assert!(erased.is::<&str>());
    /// assert!(!erased.is::<String>());
    /// ```
    #[must_use]
    pub fn is<T: 'static>(&self) -> bool { self.value.is::<T>() }

    /// Borrow the erased value as a `T`, when it has that type.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ErasedProtocolError;
    ///
    /// let erased = ErasedProtocolError::new(3_u8);
    /// assert_eq!(erased.downcast_ref::<u8>(), Some(&3));
    /// assert_eq!(erased.downcast_ref::<u16>(), None);
    /// ```
    #[must_use]
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> { self.value.downcast_ref::<T>() }

    /// Recover the typed error.
    ///
    /// # Errors
    ///
    /// Returns the erased value unchanged when it does not have type `T`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ErasedProtocolError;
    ///
    /// let erased = ErasedProtocolError::new(3_u8);
    /// let erased = erased.downcast::<u16>().expect_err("the value is a u8");
    /// assert_eq!(erased.downcast::<u8>().ok(), Some(3));
    /// ```
    pub fn downcast<T: 'static>(self) -> Result<T, Self> {
        let Self {
            value,
            type_name,
            debug,
        } = self;
        match value.downcast::<T>() {
            Ok(typed) => Ok(*typed),
            Err(unmatched) => Err(Self {
                value: unmatched,
                type_name,
                debug,
            }),
        }
    }

    /// Name of the erased type, as reported by [`std::any::type_name`].
    ///
    /// The name is diagnostic output only: its exact form is not stable across
    /// compiler versions.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ErasedProtocolError;
    ///
    /// assert_eq!(ErasedProtocolError::new(1_u8).type_name(), "u8");
    /// ```
    #[must_use]
    pub const fn type_name(&self) -> &'static str { self.type_name }
}

impl fmt::Debug for ErasedProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (self.debug)(self.value.as_ref(), f)
    }
}

/// Format `value` with `T`'s `Debug` implementation.
///
/// [`ErasedProtocolError::new`] pairs this function with a value of type `T`,
/// so the fallback only guards against that pairing being broken.
fn debug_as<T>(value: &(dyn Any + Send + Sync), f: &mut fmt::Formatter<'_>) -> fmt::Result
where
    T: fmt::Debug + 'static,
{
    match value.downcast_ref::<T>() {
        Some(typed) => typed.fmt(f),
        None => f.write_str("<erased protocol error>"),
    }
}

/// Erase the protocol error type a handler's response may raise.
///
/// Only a [`Response::Stream`] can carry an error, so every other variant
/// passes through untouched. A [`Response::WithFollowUps`] composition erases
/// the error type of the reply it wraps, because that reply may stream. Stream
/// items are converted lazily, as the connection polls them.
pub(crate) fn erase_response_error<F, E>(
    response: Response<F, E>,
) -> Response<F, ErasedProtocolError>
where
    F: 'static,
    E: fmt::Debug + Send + Sync + 'static,
{
    match response {
        Response::Single(frame) => Response::Single(frame),
        Response::Vec(frames) => Response::Vec(frames),
        Response::Stream(stream) => {
            Response::Stream(stream.map(|item| item.map_err(erase_stream_error)).boxed())
        }
        Response::MultiPacket(receiver) => Response::MultiPacket(receiver),
        Response::Empty => Response::Empty,
        // The close request carries no error type of its own; only the reply
        // it wraps can raise a protocol error, so erase inside it.
        Response::CloseAfter { reply, mode } => Response::CloseAfter {
            reply: Box::new(erase_response_error(*reply)),
            mode,
        },
        Response::WithFollowUps { reply, follow_ups } => Response::WithFollowUps {
            reply: Box::new(erase_response_error(*reply)),
            follow_ups,
        },
    }
}

/// Erase the protocol variant of a stream error, keeping the others intact.
fn erase_stream_error<E>(error: WireframeError<E>) -> WireframeError<ErasedProtocolError>
where
    E: fmt::Debug + Send + Sync + 'static,
{
    match error {
        WireframeError::DuplicateRoute(id) => WireframeError::DuplicateRoute(id),
        WireframeError::Io(io_error) => WireframeError::Io(io_error),
        WireframeError::Protocol(protocol_error) => {
            WireframeError::Protocol(ErasedProtocolError::new(protocol_error))
        }
        WireframeError::Codec(codec_error) => WireframeError::Codec(codec_error),
    }
}

/// Adapter that presents a protocol through the erased error type.
///
/// [`WireframeApp::with_protocol`](crate::app::WireframeApp::with_protocol)
/// wraps the installed protocol in this adapter so the builder can store
/// protocols with different error types behind one trait object. Every
/// callback forwards to the wrapped protocol; `handle_error` first recovers
/// the protocol's own error type.
pub(crate) struct ErasedProtocol<P> {
    /// The protocol installed by the application.
    protocol: P,
}

impl<P> ErasedProtocol<P> {
    /// Wrap `protocol` so it accepts erased errors.
    pub(crate) const fn new(protocol: P) -> Self { Self { protocol } }
}

impl<P> ErasedProtocol<P>
where
    P: WireframeProtocol,
    P::ProtocolError: 'static,
{
    /// Forward `error` to a protocol whose error type is the erased type.
    ///
    /// The caller has established that `P::ProtocolError` is
    /// [`ErasedProtocolError`], but the compiler cannot see that the two
    /// names are one type. Viewing the value through [`Any`] moves it across
    /// without unwrapping it, so the protocol can downcast it itself.
    fn forward_erased(&self, error: ErasedProtocolError, ctx: &mut ConnectionContext) {
        let mut pending = Some(error);
        let declared = (&mut pending as &mut dyn Any)
            .downcast_mut::<Option<P::ProtocolError>>()
            .and_then(Option::take);
        if let Some(as_declared) = declared {
            self.protocol.handle_error(as_declared, ctx);
        }
    }
}

// Every `WireframeProtocol` method must be forwarded here: a method left to
// its default would silently disable that callback for every application.
impl<P> WireframeProtocol for ErasedProtocol<P>
where
    P: WireframeProtocol,
    P::ProtocolError: 'static,
{
    type Frame = P::Frame;
    type ProtocolError = ErasedProtocolError;

    fn on_connection_setup(&self, handle: PushHandle<Self::Frame>, ctx: &mut ConnectionContext) {
        self.protocol.on_connection_setup(handle, ctx);
    }

    fn before_send(&self, frame: &mut Self::Frame, ctx: &mut ConnectionContext) {
        self.protocol.before_send(frame, ctx);
    }

    fn on_command_end(&self, ctx: &mut ConnectionContext) { self.protocol.on_command_end(ctx); }

    /// Recover the protocol's error type and forward the typed value.
    ///
    /// A handler may raise an error of a type the installed protocol does not
    /// declare, because routes and the protocol are registered independently.
    /// Such an error cannot be passed to the protocol, so the mismatch is
    /// logged and the callback is skipped. The log names both types but not
    /// the value, whose `Debug` output may carry data that does not belong
    /// in a diagnostic. A protocol that declares the erased type itself
    /// accepts every error and receives it untouched.
    fn handle_error(&self, error: Self::ProtocolError, ctx: &mut ConnectionContext) {
        if TypeId::of::<P::ProtocolError>() == TypeId::of::<ErasedProtocolError>() {
            self.forward_erased(error, ctx);
            return;
        }
        match error.downcast::<P::ProtocolError>() {
            Ok(typed) => self.protocol.handle_error(typed, ctx),
            Err(unexpected) => tracing::warn!(
                connection_id = ?ctx.connection_id(),
                raised_type = unexpected.type_name(),
                expected_type = std::any::type_name::<P::ProtocolError>(),
                concat!(
                    "handler raised a protocol error the installed protocol does not ",
                    "declare; handle_error skipped"
                )
            ),
        }
    }

    fn stream_end_frame(&self, ctx: &mut ConnectionContext) -> Option<Self::Frame> {
        self.protocol.stream_end_frame(ctx)
    }

    fn on_eof(&self, error: &EofError, partial_data: &[u8], ctx: &mut ConnectionContext) {
        self.protocol.on_eof(error, partial_data, ctx);
    }

    fn on_inactivity_expired(
        &self,
        expiry: &mut InactivityExpiry<Self::Frame>,
        ctx: &mut ConnectionContext,
    ) -> InactivityDecision {
        self.protocol.on_inactivity_expired(expiry, ctx)
    }
}

#[cfg(test)]
#[path = "erased_tests.rs"]
mod tests;
