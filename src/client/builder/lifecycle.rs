//! Lifecycle hook methods for `WireframeClientBuilder`.

use std::{future::Future, sync::Arc};

use super::WireframeClientBuilder;
use crate::{
    client::{ClientError, hooks::LifecycleHooks},
    serializer::Serializer,
};

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
{
    /// Register a callback invoked when the connection is established.
    ///
    /// The callback can perform authentication or other setup tasks and returns
    /// connection-specific state stored for the connection's lifetime. This
    /// hook is invoked after the preamble exchange (if configured) succeeds.
    ///
    /// # Type Parameters
    ///
    /// This method changes the connection state type parameter from `C` to
    /// `C2`. Subsequent builder methods will operate on the new connection
    /// state type. Any previously configured `on_connection_teardown` hook is
    /// cleared because its type signature depends on the old state type, and
    /// contextual request hooks registered for the old state type are dropped.
    /// Legacy request hooks and the `on_error` hook are preserved because they
    /// do not depend on the connection state type.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// struct Session {
    ///     id: u64,
    /// }
    ///
    /// let builder =
    ///     WireframeClientBuilder::new().on_connection_setup(|| async { Session { id: 42 } });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn on_connection_setup<H, Fut, C2>(self, f: H) -> WireframeClientBuilder<S, P, C2, F, T>
    where
        H: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = C2> + Send + 'static,
        C2: Send + 'static,
    {
        // Preserve the error hook since it is not parameterized by C. The
        // disconnect hook and contextual request hooks must be cleared because
        // their signatures depend on C; legacy request hooks survive.
        let error = self.lifecycle_hooks.error;
        let request_hooks = self.request_hooks.retype::<C2>();
        WireframeClientBuilder {
            serializer: self.serializer,
            codec: self.codec,
            socket_options: self.socket_options,
            preamble_config: self.preamble_config,
            preamble_timeout: self.preamble_timeout,
            lifecycle_hooks: LifecycleHooks {
                connect: Some(Arc::new(move || Box::pin(f()))),
                disconnect: None,
                error,
            },
            request_hooks,
            tracing_config: self.tracing_config,
            fragmentation: self.fragmentation,
            message_assembler: self.message_assembler,
            envelope_ops: self.envelope_ops,
        }
    }
}

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
    C: Send + 'static,
{
    /// Register a callback invoked when the connection is closed.
    ///
    /// The callback receives the connection state produced by
    /// [`on_connection_setup`](Self::on_connection_setup). The teardown hook
    /// is invoked when [`WireframeClient::close`](crate::client::WireframeClient::close)
    /// is called.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// struct Session {
    ///     id: u64,
    /// }
    ///
    /// let builder = WireframeClientBuilder::new()
    ///     .on_connection_setup(|| async { Session { id: 42 } })
    ///     .on_connection_teardown(|session| async move {
    ///         println!("Session {} closed", session.id);
    ///     });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn on_connection_teardown<H, Fut>(mut self, f: H) -> Self
    where
        H: Fn(C) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.lifecycle_hooks.disconnect = Some(Arc::new(move |c| Box::pin(f(c))));
        self
    }

    /// Register a callback invoked when an error occurs.
    ///
    /// The callback receives a reference to the error and can perform logging
    /// or recovery actions. The handler is invoked before the error is returned
    /// to the caller.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// let builder = WireframeClientBuilder::new().on_error(|err| {
    ///     let message = err.to_string();
    ///     async move {
    ///         eprintln!("Client error: {message}");
    ///     }
    /// });
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn on_error<H, Fut>(mut self, f: H) -> Self
    where
        H: for<'a> Fn(&'a ClientError) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.lifecycle_hooks.error = Some(Arc::new(move |e| Box::pin(f(e))));
        self
    }
}
