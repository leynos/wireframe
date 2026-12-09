//! In-memory tracing capture for the client_echo_login regression tests.
//!
//! `capture_output` runs an action under a TRACE-level formatting subscriber
//! and returns the action's result with a `CapturedLog` holding the formatted
//! output. The subscriber omits ANSI styling, timestamps, levels and targets,
//! so an event whose fields carry no line breaks is written as one line that
//! begins with its message; callers must still Debug-escape untrusted fields.
//! Capture decodes the buffered bytes as lossy UTF-8. A poisoned lock while
//! writing becomes an I/O error, while the final buffer read expects the lock
//! and panics if it is poisoned.
//!
//! `examples/support/client_echo_login_tests.rs` includes this file as its
//! `capture` child module through `#[path]`.

use std::{
    fmt,
    io::Write,
    ops::Deref,
    sync::{Arc, Mutex},
};

use tracing_subscriber::fmt::MakeWriter;

/// Formatted tracing output captured from one test action.
pub(super) struct CapturedLog(String);

impl fmt::Display for CapturedLog {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Deref for CapturedLog {
    type Target = str;

    fn deref(&self) -> &str { &self.0 }
}

/// Writer that appends formatted tracing output to a shared buffer.
#[derive(Clone, Debug)]
struct CaptureWriter {
    buffer: Arc<Mutex<Vec<u8>>>,
}

impl CaptureWriter {
    /// Creates a writer that appends to `buffer`.
    fn new(buffer: Arc<Mutex<Vec<u8>>>) -> Self { Self { buffer } }
}

impl Write for CaptureWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buffer
            .lock()
            .map_err(|error| std::io::Error::other(error.to_string()))?
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

impl<'writer> MakeWriter<'writer> for CaptureWriter {
    type Writer = Self;

    fn make_writer(&'writer self) -> Self::Writer { self.clone() }
}

/// Runs `action` under a subscriber that captures formatted output.
pub(super) fn capture_output<R>(action: impl FnOnce() -> R) -> (R, CapturedLog) {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_level(false)
        .with_target(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(CaptureWriter::new(Arc::clone(&buffer)))
        .finish();
    let outcome = tracing::subscriber::with_default(subscriber, action);
    let captured = buffer.lock().expect("captured tracing buffer");
    let text = String::from_utf8_lossy(&captured).into_owned();
    (outcome, CapturedLog(text))
}
