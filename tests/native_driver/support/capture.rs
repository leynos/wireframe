//! Thread-local `tracing` capture shared by the native driver tests.
//!
//! A `#[traced_test]` scope is named after the test function, so concurrent
//! `rstest` cases of one table share it and see each other's warnings. A
//! subscriber installed for one thread through [`CaptureBuffer`] keeps each
//! case's warning output isolated.

use std::{
    io,
    sync::{Arc, Mutex},
};

use tracing_subscriber::fmt::MakeWriter;

/// Error result type shared by helpers that read captured output.
pub type CaptureError = Box<dyn std::error::Error + Send + Sync>;

/// Thread-local buffer capturing formatted warning output.
#[derive(Clone, Default)]
pub struct CaptureBuffer {
    /// Shared bytes written by the subscriber.
    buf: Arc<Mutex<Vec<u8>>>,
}

impl CaptureBuffer {
    /// Return the captured output split into lines.
    ///
    /// # Errors
    ///
    /// Returns an error when the capture mutex is poisoned.
    pub fn lines(&self) -> Result<Vec<String>, CaptureError> {
        let guard = self.buf.lock().map_err(|_| "tracing capture poisoned")?;
        Ok(String::from_utf8_lossy(&guard)
            .lines()
            .map(str::to_owned)
            .collect())
    }
}

impl io::Write for CaptureBuffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf
            .lock()
            .map_err(|_| io::Error::other("tracing capture poisoned"))?
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl<'a> MakeWriter<'a> for CaptureBuffer {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer { self.clone() }
}

/// Whether `record` names `label` for the `error_class` field.
pub fn names_error_class(record: &str, label: &str) -> bool {
    record.contains(&format!("error_class={label}"))
        || record.contains(&format!("error_class=\"{label}\""))
}
