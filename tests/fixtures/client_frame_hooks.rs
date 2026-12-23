//! Contextual request-hook methods for [`ClientRequestHooksWorld`].
//!
//! Kept apart from the world definition so the shared fixture stays within the
//! repository's 400-line limit while the contextual scenarios grow.

use std::sync::{Arc, PoisonError};

use wireframe::{
    app::Envelope,
    client::{ClientHookError, FrameOrigin, SendStreamingConfig},
};

use super::client_request_hooks::{ClientRequestHooksWorld, TestResult};

impl ClientRequestHooksWorld {
    /// Connect a client whose contextual outbound hook rejects every frame.
    ///
    /// # Errors
    ///
    /// Returns an error if the server address is missing or the connection
    /// fails.
    pub async fn connect_with_rejecting_before_send(&mut self) -> TestResult {
        self.connect_with_hooks(|builder| {
            builder.try_before_send(|_ctx| Err(ClientHookError::new("outbound frame rejected")))
        })
        .await
    }

    /// Connect a client whose contextual inbound hook rejects every frame.
    ///
    /// # Errors
    ///
    /// Returns an error if the server address is missing or the connection
    /// fails.
    pub async fn connect_with_rejecting_after_receive(&mut self) -> TestResult {
        self.connect_with_hooks(|builder| {
            builder.try_after_receive(|_ctx| Err(ClientHookError::new("inbound frame rejected")))
        })
        .await
    }

    /// Connect a client that records the origin of every outbound frame.
    ///
    /// # Errors
    ///
    /// Returns an error if the server address is missing or the connection
    /// fails.
    pub async fn connect_with_stream_origin_recorder(&mut self) -> TestResult {
        let origins = Arc::clone(&self.stream_origins);
        self.connect_with_hooks(move |builder| {
            builder.try_before_send(move |ctx| {
                let mut guard = origins.lock().unwrap_or_else(PoisonError::into_inner);
                guard.push(ctx.origin());
                drop(guard);
                Ok(())
            })
        })
        .await
    }

    /// Send an envelope and store any hook rejection.
    ///
    /// # Errors
    ///
    /// Returns an error if the client is missing; a hook rejection is stored
    /// rather than returned so the scenario can assert on it.
    pub async fn send_envelope_expecting_rejection(&mut self) -> TestResult {
        let client = self.client.as_mut().ok_or("client missing")?;
        let envelope = Envelope::new(1, None, vec![1, 2, 3]);
        self.hook_rejection = client.send_envelope(envelope).await.err();
        Ok(())
    }

    /// Send and receive an envelope, storing any hook rejection.
    ///
    /// # Errors
    ///
    /// Returns an error if the client is missing or the send fails. A
    /// rejection from either hook is stored for the assertion step.
    pub async fn send_and_receive_expecting_rejection(&mut self) -> TestResult {
        let client = self.client.as_mut().ok_or("client missing")?;
        let envelope = Envelope::new(1, None, vec![1, 2, 3]);
        match client.send_envelope(envelope).await {
            Ok(_correlation_id) => {
                self.hook_rejection = client.receive_envelope::<Envelope>().await.err();
                Ok(())
            }
            Err(error) => {
                self.hook_rejection = Some(error);
                Ok(())
            }
        }
    }

    /// Stream a five-byte body in two-byte chunks through the outbound hook.
    ///
    /// # Errors
    ///
    /// Returns an error if the client is missing or the streaming send fails.
    pub async fn stream_five_bytes_in_two_byte_chunks(&mut self) -> TestResult {
        let client = self.client.as_mut().ok_or("client missing")?;
        client
            .send_streaming(
                b"h",
                &b"abcde"[..],
                SendStreamingConfig::default().with_chunk_size(2),
            )
            .await?;
        Ok(())
    }

    /// Return the origin of the stored hook rejection, if any.
    #[must_use]
    pub fn hook_rejection_origin(&self) -> Option<FrameOrigin> {
        self.hook_rejection.as_ref().and_then(|error| match error {
            wireframe::client::ClientError::HookRejected { origin, .. } => Some(*origin),
            _ => None,
        })
    }

    /// Return the origins recorded by the contextual outbound hook.
    #[must_use]
    pub fn stream_origins(&self) -> Vec<FrameOrigin> {
        let guard = self
            .stream_origins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    }
}
