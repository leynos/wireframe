//! Transport-owning driver for a multiplexed client session.
//!
//! The driver is the session's only reader, writer and correlation owner. The
//! host runs it as a single future, typically in its own task, and talks to it
//! through cloneable [`MultiplexHandle`](super::MultiplexHandle)s. Two loops
//! share that future: one decodes inbound frames and routes replies to their
//! waiters, and one encodes submitted requests and flushes them to the peer.

use std::{pin::Pin, sync::Arc, time::Duration};

use futures::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf},
    sync::{Notify, mpsc},
    time::timeout,
};
use tokio_util::codec::{FramedRead, FramedWrite};
use tracing::{debug, trace};

use super::{
    adapter::FrameCorrelation,
    pending::{PendingTable, RegistrationId},
};
use crate::{client::ClientError, codec::FrameCodec};

/// Owns the transport and pending table of a multiplexed client session.
///
/// The driver settles every outstanding waiter when it finishes: on a clean
/// end of file, an explicit [`close`](super::MultiplexHandle::close), the loss
/// of every handle, a decode or write failure, and when the host drops or
/// aborts the future. Settlement reports [`ClientError::SessionClosed`] with
/// each request's publication state.
///
/// # Deliberately outside the client pipeline
///
/// The driver reads and writes through the supplied [`FrameCodec`] only. It
/// does not run [`WireframeClient`](crate::client::WireframeClient)'s byte,
/// lifecycle, or error hooks, and it does not exchange a preamble; the host
/// must complete any preamble before handing over the stream.
///
/// # Examples
///
/// ```no_run
/// use wireframe::client::{FrameCorrelation, MultiplexConfig, multiplex};
///
/// # use wireframe::codec::LengthDelimitedFrameCodec;
/// # #[derive(Clone)]
/// # struct Adapter;
/// # impl FrameCorrelation for Adapter {
/// #     type Frame = bytes::Bytes;
/// #     type Key = u64;
/// #     fn stamp_key(&self, _frame: &mut bytes::Bytes, _key: &u64) {}
/// #     fn reply_key(&self, _frame: &bytes::Bytes) -> Option<u64> { None }
/// # }
/// # #[tokio::main]
/// # async fn main() -> Result<(), wireframe::client::ClientError> {
/// let stream = tokio::net::TcpStream::connect("127.0.0.1:7878").await?;
/// let (handle, driver) = multiplex(
///     stream,
///     LengthDelimitedFrameCodec::new(1024),
///     Adapter,
///     MultiplexConfig::default(),
/// );
/// drop(handle);
/// driver.run().await?;
/// # Ok(())
/// # }
/// ```
pub struct MultiplexDriver<T, C, A>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    /// Inbound half of the transport.
    pub(super) reader: Pin<Box<FramedRead<ReadHalf<T>, C::Decoder>>>,
    /// Outbound half of the transport.
    pub(super) writer: Pin<Box<FramedWrite<WriteHalf<T>, C::Encoder>>>,
    /// Protocol's correlation authority, shared with every handle.
    pub(super) adapter: Arc<A>,
    /// Pending replies shared with every handle.
    pub(super) table: Arc<PendingTable<A::Key, C::Frame>>,
    /// Requests awaiting a write.
    pub(super) commands: mpsc::Receiver<(A::Key, C::Frame, RegistrationId)>,
    /// Wakes both loops when a handle requests closure.
    pub(super) close: Arc<Notify>,
    /// Resolves when the last request handle is dropped, even mid-write.
    pub(super) handle_loss: mpsc::Receiver<()>,
}

impl<T, C, A> MultiplexDriver<T, C, A>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    /// Run the session until it terminates.
    ///
    /// Returns `Ok(())` for an orderly end: the peer closed, every handle went
    /// away and no retained entry remains, or a handle requested closure.
    /// Decode, encode, and transport failures are returned after every waiter
    /// has been settled.
    ///
    /// # Errors
    ///
    /// Returns the transport or codec failure that ended the session. Waiter
    /// errors are delivered through each handle's call future instead.
    pub async fn run(mut self) -> Result<(), ClientError> {
        let outcome = self.drive().await;
        self.table.settle_all();
        match timeout(WRITER_CLOSE_TIMEOUT, self.writer.close()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => debug!(%error, "multiplex writer shutdown failed"),
            Err(_) => debug!("multiplex writer shutdown timed out"),
        }
        outcome
    }

    /// Poll the reader and writer loops concurrently in this host-driven
    /// future.
    async fn drive(&mut self) -> Result<(), ClientError> {
        let reader =
            read_loop::<T, C, A>(&mut self.reader, &self.adapter, &self.table, &self.close);
        let writer = write_loop::<T, C, A>(
            &mut self.writer,
            &mut self.commands,
            &self.table,
            &self.close,
        );
        let handle_loss = await_handle_loss(&mut self.handle_loss);
        tokio::pin!(reader, writer, handle_loss);
        let mut handles_gone = false;
        let mut writer_done = false;
        loop {
            // Create the drain future before checking occupancy, so a removal
            // that races with the check still wakes this loop.
            let drained = self.table.drained();
            if handles_gone && self.table.pending_count() == 0 {
                return Ok(());
            }
            tokio::select! {
                outcome = &mut reader => return outcome,
                outcome = &mut writer, if !writer_done => {
                    writer_done = true;
                    match outcome {
                        Ok(WriterEnd::Closed) => return Ok(()),
                        Ok(WriterEnd::HandlesGone) => handles_gone = true,
                        Err(error) => return Err(error),
                    }
                }
                () = &mut handle_loss, if !handles_gone => {
                    debug!("multiplex lost its last request handle");
                    handles_gone = true;
                }
                () = drained, if handles_gone => {}
            }
        }
    }
}

/// Why the write loop stopped without a transport failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WriterEnd {
    /// Every handle is gone; no further commands can arrive.
    HandlesGone,
    /// A handle requested closure.
    Closed,
}

/// Resolve when every request handle has been dropped.
async fn await_handle_loss(handle_loss: &mut mpsc::Receiver<()>) {
    // Nothing is ever sent on this channel, so only the last sender dropping
    // completes the receive.
    let _closed = handle_loss.recv().await;
}

/// Bound the final flush so a peer that stops reading cannot stall the driver.
const WRITER_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

impl<T, C, A> Drop for MultiplexDriver<T, C, A>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    /// Settle every waiter when the driver is dropped, polled or not.
    ///
    /// Settlement is idempotent, so the explicit call in [`run`](Self::run) and
    /// this drop path cannot double-settle an entry.
    fn drop(&mut self) { self.table.settle_all(); }
}

/// Decode inbound frames until the session ends.
async fn read_loop<T, C, A>(
    reader: &mut Pin<Box<FramedRead<ReadHalf<T>, C::Decoder>>>,
    adapter: &A,
    table: &PendingTable<A::Key, C::Frame>,
    close: &Notify,
) -> Result<(), ClientError>
where
    T: AsyncRead + Unpin + Send + 'static,
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    loop {
        let notified = close.notified();
        if table.is_closed() {
            trace!("multiplex read loop observed a closed session");
            return Ok(());
        }
        tokio::select! {
            biased;
            () = notified => {
                trace!("multiplex read loop observed a close request");
                return Ok(());
            }
            incoming = reader.next() => match incoming {
                Some(Ok(frame)) => deliver::<C, A>(adapter, table, frame),
                Some(Err(error)) => return Err(ClientError::from(error)),
                None => {
                    debug!("multiplex peer closed its write half");
                    return Ok(());
                }
            },
        }
    }
}

/// Route one decoded frame to its waiter, or count it as unmatched.
fn deliver<C, A>(adapter: &A, table: &PendingTable<A::Key, C::Frame>, frame: C::Frame)
where
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    let Some(key) = adapter.reply_key(&frame) else {
        table.record_unmatched();
        trace!("multiplex discarded an inbound frame with no reply key");
        return;
    };
    if table.complete(&key, frame) {
        trace!(?key, "multiplex delivered a reply");
    } else {
        table.record_unmatched();
        trace!(?key, "multiplex discarded an unmatched reply");
    }
}

/// Receive submitted requests and write them in order.
///
/// Each request is marked published under the table lock immediately before
/// its write. A request whose waiter vanished while queued is skipped without
/// touching the transport. A write failure ends the loop; the frame is never
/// replayed.
async fn write_loop<T, C, A>(
    writer: &mut Pin<Box<FramedWrite<WriteHalf<T>, C::Encoder>>>,
    commands: &mut mpsc::Receiver<(A::Key, C::Frame, RegistrationId)>,
    table: &PendingTable<A::Key, C::Frame>,
    close: &Notify,
) -> Result<WriterEnd, ClientError>
where
    T: AsyncWrite + Unpin + Send + 'static,
    C: FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
    loop {
        let notified = close.notified();
        if table.is_closed() {
            trace!("multiplex write loop observed a closed session");
            return Ok(WriterEnd::Closed);
        }
        tokio::select! {
            biased;
            () = notified => {
                trace!("multiplex write loop observed a close request");
                return Ok(WriterEnd::Closed);
            }
            command = commands.recv() => {
                let Some((key, frame, registration)) = command else {
                    debug!("multiplex lost its last request handle");
                    return Ok(WriterEnd::HandlesGone);
                };
                if !table.mark_published(&key, registration) {
                    trace!(?key, "multiplex skipped a stale or abandoned request");
                    continue;
                }
                writer.send(frame).await?;
                trace!(?key, "multiplex wrote a request");
            },
        }
    }
}
