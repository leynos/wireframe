//! Connection and server orchestration helpers for `ClientPreambleWorld`.

use wireframe::client::PreambleExchangeError;

use super::*;

impl ClientPreambleWorld {
    async fn apply_connect_result<T, F>(
        &mut self,
        result: Result<
            WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>>,
            ClientError,
        >,
        success_rx: oneshot::Receiver<T>,
        on_success: F,
    ) where
        F: FnOnce(&mut Self, T),
    {
        match result {
            Ok(client) => {
                self.client = Some(client);
                if let Ok(Ok(value)) =
                    tokio::time::timeout(Duration::from_secs(1), success_rx).await
                {
                    on_success(self, value);
                }
            }
            Err(error) => {
                self.last_error = Some(error);
            }
        }
    }

    async fn connect_with_failure_signal<F>(
        &mut self,
        timeout: Option<Duration>,
        success_callback: F,
    ) -> TestResult
    where
        F: for<'a> Fn(
                &'a TestPreamble,
                &'a mut tokio::net::TcpStream,
            ) -> futures::future::BoxFuture<'a, std::io::Result<Vec<u8>>>
            + Send
            + Sync
            + 'static,
    {
        let addr = self.addr.ok_or("server address missing")?;
        let (failure_holder, failure_rx) = create_signal_channel::<()>();

        let builder = WireframeClient::builder().with_preamble(TestPreamble::new(1));
        let configured_builder = if let Some(duration) = timeout {
            builder.preamble_timeout(duration)
        } else {
            builder
        };

        let result = configured_builder
            .on_preamble_success(success_callback)
            .on_preamble_failure(make_failure_signal_callback(failure_holder))
            .connect(addr)
            .await;

        self.store_connect_result_with_failure_signal(result, failure_rx)
            .await;
        Ok(())
    }

    /// Start a preamble-aware echo server.
    ///
    /// # Errors
    /// Returns an error if binding fails.
    pub async fn start_preamble_server(&mut self) -> TestResult {
        let (tx, rx) = oneshot::channel::<TestPreamble>();
        self.server_preamble_rx = Some(rx);
        self.spawn_server(|mut stream| async move {
            let (preamble, _) = read_preamble::<_, TestPreamble>(&mut stream)
                .await
                .map_err(preamble_decode_error)?;
            drop(tx.send(preamble));
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(())
        })
        .await
    }

    /// Start a preamble-aware server that sends acknowledgement.
    ///
    /// # Errors
    /// Returns an error if binding fails.
    pub async fn start_ack_server(&mut self) -> TestResult {
        self.spawn_server_after_preamble(|mut stream| async move {
            write_preamble(&mut stream, &ServerAck { accepted: true })
                .await
                .map_err(preamble_encode_error)?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(())
        })
        .await
    }

    /// Start a preamble-aware server that replies with invalid acknowledgement
    /// bytes.
    ///
    /// # Errors
    /// Returns an error if binding fails.
    pub async fn start_invalid_ack_server(&mut self) -> TestResult {
        self.spawn_server_after_preamble(|mut stream| async move {
            stream.write_all(&INVALID_ACK_BYTES).await?;
            Ok(())
        })
        .await
    }

    /// Start a preamble-aware server that refuses the client preamble.
    ///
    /// # Errors
    /// Returns an error if binding fails.
    pub async fn start_rejection_server(&mut self) -> TestResult {
        self.spawn_server_after_preamble(|mut stream| async move {
            stream.write_all(&REJECTION_BYTES).await?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(())
        })
        .await
    }

    /// Connect with a reply handler that reports the server's rejection.
    ///
    /// # Errors
    /// Returns an error if the server address is missing.
    pub async fn connect_with_rejection(&mut self) -> TestResult {
        let addr = self.addr.ok_or("server address missing")?;
        let (failure_holder, failure_rx) = create_signal_channel::<()>();

        let result = WireframeClient::builder()
            .with_preamble(TestPreamble::new(1))
            .on_preamble_reply(|_preamble, stream| {
                async move {
                    let mut reply = [0_u8; REJECTION_BYTES.len()];
                    stream
                        .read_exact(&mut reply)
                        .await
                        .map_err(PreambleExchangeError::Io)?;
                    Err::<Vec<u8>, PreambleExchangeError>(PreambleExchangeError::rejected(
                        "server status 3",
                    ))
                }
                .boxed()
            })
            .on_preamble_failure(make_failure_signal_callback(failure_holder))
            .connect(addr)
            .await;

        self.store_connect_result_with_failure_signal(result, failure_rx)
            .await;
        Ok(())
    }

    /// Start a server that never responds (for timeout testing).
    ///
    /// # Errors
    /// Returns an error if binding fails.
    pub async fn start_slow_server(&mut self) -> TestResult {
        self.spawn_server(|stream| async move {
            // Keep the socket open so the client waits for its preamble
            // timeout instead of receiving EOF from a dropped stream.
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(stream);
            Ok(())
        })
        .await
    }

    /// Start a standard echo server without preamble support.
    ///
    /// # Errors
    /// Returns an error if binding fails.
    pub async fn start_standard_server(&mut self) -> TestResult {
        self.spawn_server(|_stream| async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(())
        })
        .await
    }

    /// Connect with preamble and success callback.
    ///
    /// # Errors
    /// Returns an error if server address is missing.
    pub async fn connect_with_preamble(&mut self, version: u16) -> TestResult {
        let addr = self.addr.ok_or("server address missing")?;
        let (holder, rx) = create_signal_channel::<()>();

        let result = WireframeClient::builder()
            .with_preamble(TestPreamble::new(version))
            .on_preamble_success(move |_preamble, _stream| {
                let signal_holder = holder.clone();
                async move {
                    send_signal(&signal_holder, ());
                    Ok(Vec::new())
                }
                .boxed()
            })
            .connect(addr)
            .await;

        self.apply_connect_result(result, rx, |world, ()| {
            world.success_callback_invoked = true;
        })
        .await;

        if let Some(preamble_rx) = self.server_preamble_rx.take()
            && let Ok(Ok(preamble)) =
                tokio::time::timeout(Duration::from_secs(1), preamble_rx).await
        {
            self.server_received_preamble = Some(preamble);
        }

        Ok(())
    }

    /// Connect with preamble and read acknowledgement.
    ///
    /// # Errors
    /// Returns an error if server address is missing.
    pub async fn connect_with_ack(&mut self) -> TestResult {
        let addr = self.addr.ok_or("server address missing")?;
        let (holder, rx) = create_signal_channel::<ServerAck>();

        let result = WireframeClient::builder()
            .with_preamble(TestPreamble::new(1))
            .on_preamble_success(move |_preamble, stream| {
                let ack_holder = holder.clone();
                async move {
                    let (ack, leftover) = read_preamble::<_, ServerAck>(stream)
                        .await
                        .map_err(preamble_decode_error)?;
                    send_signal(&ack_holder, ack);
                    Ok(leftover)
                }
                .boxed()
            })
            .connect(addr)
            .await;

        self.apply_connect_result(result, rx, |world, ack| {
            world.client_received_ack = Some(ack);
            world.success_callback_invoked = true;
        })
        .await;
        Ok(())
    }

    /// Connect with a preamble timeout.
    ///
    /// # Errors
    /// Returns an error if server address is missing.
    pub async fn connect_with_timeout(&mut self, timeout: Duration) -> TestResult {
        self.connect_with_failure_signal(Some(timeout), |_preamble, stream| {
            async move {
                use tokio::io::AsyncReadExt;

                let mut buf = [0u8; 1];
                stream.read_exact(&mut buf).await?;
                Ok(Vec::new())
            }
            .boxed()
        })
        .await
    }

    /// Connect with a preamble and capture invalid acknowledgement read
    /// failures.
    ///
    /// # Errors
    /// Returns an error if server address is missing.
    pub async fn connect_with_invalid_ack(&mut self) -> TestResult {
        self.connect_with_failure_signal(None, |_preamble, stream| {
            async move {
                let (_ack, leftover) = read_preamble::<_, ServerAck>(stream)
                    .await
                    .map_err(preamble_decode_error)?;
                Ok(leftover)
            }
            .boxed()
        })
        .await
    }

    /// Connect without a preamble.
    ///
    /// # Errors
    /// Returns an error if server address is missing.
    pub async fn connect_without_preamble(&mut self) -> TestResult {
        let addr = self.addr.ok_or("server address missing")?;
        let result = WireframeClient::builder().connect(addr).await;
        self.store_connect_result(result);
        Ok(())
    }
}
