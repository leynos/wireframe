//! Shared fixtures for the client preamble integration tests.

use std::{
    io,
    sync::{Arc, Mutex},
};

use futures::{FutureExt, future::BoxFuture};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};
use wireframe::{
    app::Envelope,
    byte_order::write_network_u32,
    client::{ClientError, PreambleExchangeError},
    preamble::read_preamble,
    serializer::{BincodeSerializer, Serializer},
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::TestResult;

/// Return an error when `condition` is false.
///
/// Test functions returning [`TestResult`] must not panic, so a failed
/// expectation is reported as data rather than as an assertion failure.
pub(crate) fn check(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        return Ok(());
    }
    let text: String = message.into();
    Err(text.into())
}

/// Return an error unless `actual` equals `expected`.
///
/// The diagnostic names both values so a failure is as readable as an
/// assertion without panicking inside a [`TestResult`] function.
pub(crate) fn check_eq<T>(actual: &T, expected: &T, message: &str) -> TestResult
where
    T: PartialEq + std::fmt::Debug,
{
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{message}: expected {expected:?}, got {actual:?}").into())
    }
}

/// A simple preamble for testing.
#[derive(Debug, Clone, PartialEq, Eq, bincode::Encode, bincode::BorrowDecode)]
pub(crate) struct TestPreamble {
    /// Magic bytes the server validates.
    pub(crate) magic: [u8; 4],
    /// Protocol version carried by the handshake.
    pub(crate) version: u16,
}

impl TestPreamble {
    const MAGIC: [u8; 4] = *b"TEST";

    /// Build a preamble with the test magic and `version`.
    pub(crate) fn new(version: u16) -> Self {
        Self {
            magic: Self::MAGIC,
            version,
        }
    }

    /// Report whether the magic bytes match the test protocol.
    pub(crate) fn is_valid(&self) -> bool { self.magic == Self::MAGIC }
}

/// Server acknowledgement preamble.
#[derive(Debug, Clone, PartialEq, Eq, bincode::Encode, bincode::BorrowDecode)]
pub(crate) struct ServerAck {
    /// Whether the server accepted the client preamble.
    pub(crate) accepted: bool,
}

/// Share a one-shot sender so an `Fn` callback can consume it once.
pub(crate) type Holder<T> = Arc<Mutex<Option<oneshot::Sender<T>>>>;

/// Build a shared one-shot sender and its receiver.
pub(crate) fn channel_holder<T>() -> (Holder<T>, oneshot::Receiver<T>) {
    let (tx, rx) = oneshot::channel();
    (Arc::new(Mutex::new(Some(tx))), rx)
}

/// Take the shared sender, leaving the holder empty for a later call.
pub(crate) fn take_sender<T>(
    holder: &Mutex<Option<oneshot::Sender<T>>>,
) -> Option<oneshot::Sender<T>> {
    holder.lock().ok().and_then(|mut guard| guard.take())
}

/// Protocol-defined refusal carried by a reply handler.
#[derive(Debug)]
pub(crate) struct RejectedGreeting(pub(crate) u8);

impl std::fmt::Display for RejectedGreeting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "server status {}", self.0)
    }
}

impl std::error::Error for RejectedGreeting {}

/// Build the oversized-greeting read error.
fn greeting_too_long() -> PreambleExchangeError {
    PreambleExchangeError::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        "greeting too long",
    ))
}

/// Accept a complete greeting line, returning it with its leftovers.
fn finish_greeting(
    mut buffer: Vec<u8>,
    delimiter: usize,
    limit: usize,
) -> Result<(Vec<u8>, Vec<u8>), PreambleExchangeError> {
    if delimiter > limit {
        return Err(greeting_too_long());
    }
    let leftover = buffer.split_off(delimiter + 1);
    Ok((buffer, leftover))
}

/// Read a newline-terminated greeting, returning it with the bytes after it.
///
/// A peer that closes before the delimiter fails with `UnexpectedEof`, and a
/// greeting longer than `limit` bytes fails with `InvalidData`. This is the
/// shape a text protocol uses in place of a bincode preamble.
pub(crate) async fn read_greeting_line<R>(
    stream: &mut R,
    limit: usize,
) -> Result<(Vec<u8>, Vec<u8>), PreambleExchangeError>
where
    R: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    loop {
        let mut chunk = [0_u8; 16];
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(PreambleExchangeError::Io)?;
        if read == 0 {
            return Err(PreambleExchangeError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "greeting ended before its delimiter",
            )));
        }
        let Some(bytes) = chunk.get(..read) else {
            return Err(PreambleExchangeError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "read buffer range invalid",
            )));
        };
        buffer.extend_from_slice(bytes);
        if let Some(delimiter) = buffer.iter().position(|byte| *byte == b'\n') {
            // The delimiter can arrive in the same read that crosses the
            // limit, so `finish_greeting` checks its position first. Bytes
            // after the delimiter are leftovers for the framing layer.
            return finish_greeting(buffer, delimiter, limit);
        }
        if buffer.len() > limit {
            return Err(greeting_too_long());
        }
    }
}

/// Build the client's default length-delimited frame around an envelope.
pub(crate) fn frame_envelope(envelope: &Envelope) -> TestResult<Vec<u8>> {
    let payload = BincodeSerializer.serialize(envelope)?;
    let length = u32::try_from(payload.len())?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&write_network_u32(length));
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Address, preamble-read signal and guarded task from
/// [`spawn_preamble_reader`].
pub(crate) type PreambleServer = (
    std::net::SocketAddr,
    oneshot::Receiver<()>,
    ServerTaskGuard<io::Result<()>>,
);

/// Spawn a server that reads one preamble, signals `seen`, then runs `after`.
///
/// The signal proves the client has written its preamble and entered the reply
/// handler, so a caller may pause the test clock knowing the exchange's own
/// deadline timer is already registered.
pub(crate) async fn spawn_preamble_reader<F, Fut>(after: F) -> TestResult<PreambleServer>
where
    F: FnOnce(TcpStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = io::Result<()>> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (seen_tx, seen_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let _ = read_preamble::<_, TestPreamble>(&mut stream)
            .await
            .map_err(io::Error::other)?;
        let _signal_sent = seen_tx.send(());
        after(stream).await
    });
    Ok((addr, seen_rx, ServerTaskGuard::new(server)))
}

/// A reply handler that waits for one byte and reports end-of-stream as I/O.
pub(crate) fn read_reply_byte<'a>(
    _preamble: &'a TestPreamble,
    stream: &'a mut TcpStream,
) -> BoxFuture<'a, io::Result<Vec<u8>>> {
    async move {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte).await?;
        Ok(Vec::new())
    }
    .boxed()
}

/// A reply handler that decodes the server acknowledgement.
pub(crate) fn read_acknowledgement<'a>(
    _preamble: &'a TestPreamble,
    stream: &'a mut TcpStream,
) -> BoxFuture<'a, io::Result<Vec<u8>>> {
    async move {
        let (ack, leftover) = read_preamble::<_, ServerAck>(stream)
            .await
            .map_err(io::Error::other)?;
        if !ack.accepted {
            return Err(io::Error::other("the server should accept the preamble"));
        }
        Ok(leftover)
    }
    .boxed()
}

/// Build a failure handler that signals `holder` without judging the error.
pub(crate) fn signalling_failure_handler(
    holder: Holder<()>,
) -> impl for<'a> Fn(&'a ClientError, &'a mut TcpStream) -> BoxFuture<'a, io::Result<()>> {
    move |_error, _stream| {
        let signal_holder = holder.clone();
        async move {
            if let Some(tx) = take_sender(&signal_holder) {
                let _signal_sent = tx.send(());
            }
            Ok(())
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    //! Deterministic read-boundary coverage for the greeting helper.

    use std::io::Cursor;

    use wireframe::client::PreambleExchangeError;

    use super::read_greeting_line;

    #[tokio::test]
    async fn delimiter_crossing_the_limit_is_rejected() {
        let mut data = vec![b'A'; 65];
        data.push(b'\n');
        let mut cursor = Cursor::new(data);
        let error = read_greeting_line(&mut cursor, 64)
            .await
            .expect_err("the delimiter beyond the limit must be rejected");
        match error {
            PreambleExchangeError::Io(source) => {
                assert_eq!(
                    source.kind(),
                    std::io::ErrorKind::InvalidData,
                    "an over-limit delimiter must be invalid data"
                );
            }
            other => panic!("expected an I/O rejection, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn greeting_at_the_limit_returns_its_leftover() {
        let mut data = vec![b'A'; 64];
        data.push(b'\n');
        data.extend_from_slice(&[9, 8, 7]);
        let mut cursor = Cursor::new(data);
        let (greeting, leftover) = read_greeting_line(&mut cursor, 64)
            .await
            .expect("a greeting at the limit must be accepted");

        let mut expected = vec![b'A'; 64];
        expected.push(b'\n');
        assert_eq!(greeting, expected, "the greeting must be returned intact");
        assert_eq!(leftover, [9, 8, 7], "the frame bytes must be leftover");
    }
}
