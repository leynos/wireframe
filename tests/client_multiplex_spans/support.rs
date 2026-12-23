//! Subscriber support for the multiplex span tests.
//!
//! A layer records every span and event field with its level and current span,
//! so tests can distinguish a warning emitted inside `multiplex_session` from
//! an unrelated event.

use std::sync::{Arc, Mutex, PoisonError};

use tracing::{
    Event,
    Level,
    Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use tracing_subscriber::{
    Layer,
    layer::Context,
    prelude::*,
    registry::{LookupSpan, Registry},
};

/// One recorded span or event field.
#[derive(Clone, Debug)]
pub struct FieldRecord {
    /// Span or event name.
    pub name: String,
    /// Field name.
    pub field: String,
    /// Rendered field value.
    pub value: String,
    /// Event level, or `None` for a span field.
    pub level: Option<Level>,
    /// Span the record belongs to, or the current span for an event.
    pub span: Option<String>,
}

/// Shared log of recorded fields.
pub type Log = Arc<Mutex<Vec<FieldRecord>>>;

/// Build a log for one test.
pub fn log() -> Log { Arc::new(Mutex::new(Vec::new())) }

/// Install a thread-local subscriber that writes into `log`.
///
/// The returned guard restores the previous subscriber when dropped.
pub fn install(log: &Log) -> tracing::dispatcher::DefaultGuard {
    let subscriber = Registry::default().with(FieldLog {
        log: Arc::clone(log),
    });
    tracing::subscriber::set_default(subscriber)
}

/// Layer that records every span and event field.
struct FieldLog {
    /// Shared field log.
    log: Log,
}

impl<S> Layer<S> for FieldLog
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, _id: &Id, _cx: Context<'_, S>) {
        let name = attrs.metadata().name();
        attrs.record(&mut Recorder::span(name, &self.log));
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, cx: Context<'_, S>) {
        let name = cx
            .span(id)
            .map_or_else(String::new, |span| span.metadata().name().to_owned());
        values.record(&mut Recorder::span(&name, &self.log));
    }

    fn on_event(&self, event: &Event<'_>, cx: Context<'_, S>) {
        let span = cx
            .lookup_current()
            .map(|span| span.metadata().name().to_owned());
        event.record(&mut Recorder::event(
            event.metadata().name(),
            &self.log,
            *event.metadata().level(),
            span,
        ));
    }
}

/// Visitor that pushes each field into the shared log.
struct Recorder<'a> {
    /// Name of the span or event.
    name: &'a str,
    /// Shared field log.
    log: &'a Log,
    /// Event level, or `None` for a span field.
    level: Option<Level>,
    /// Span the field belongs to.
    span: Option<String>,
}

impl<'a> Recorder<'a> {
    /// Record a span field.
    const fn span(name: &'a str, log: &'a Log) -> Self {
        Self {
            name,
            log,
            level: None,
            span: None,
        }
    }

    /// Record an event field with its level and current span.
    fn event(name: &'a str, log: &'a Log, level: Level, span: Option<String>) -> Self {
        Self {
            name,
            log,
            level: Some(level),
            span,
        }
    }

    /// Store one field value.
    fn push(&self, field: &Field, value: String) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(FieldRecord {
                name: self.name.to_owned(),
                field: field.name().to_owned(),
                value,
                level: self.level,
                span: self.span.clone(),
            });
    }
}

impl Visit for Recorder<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) { self.push(field, value.to_owned()); }

    fn record_u64(&mut self, field: &Field, value: u64) { self.push(field, value.to_string()); }
}

/// Return whether `log` holds a field on span `name` equal to `value`.
pub fn has_field(log: &Log, name: &str, field: &str, value: &str) -> bool {
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|record| record.name == name && record.field == field && record.value == value)
}

/// Return whether `log` holds a warning containing `message` inside `span`.
pub fn has_warning_in_span(log: &Log, span: &str, message: &str) -> bool {
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|record| {
            record.level == Some(Level::WARN)
                && record.field == "message"
                && record.value.contains(message)
                && record.span.as_deref() == Some(span)
        })
}
