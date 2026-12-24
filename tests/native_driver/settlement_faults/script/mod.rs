//! Scripted adapter, handler, framing and transport for fault-script tests.
//!
//! Reply contexts carry a witness identifier. The shared [`WitnessLog`]
//! records every completion, abandonment and drop so the property test can
//! assert exactly-once settlement for every accepted context.

mod io;
mod witness;

use std::sync::Arc;

pub use io::{LimitedWrite, ScriptFraming};
use tokio::sync::Notify;
use wireframe::{
    adapter::{
        AbandonCause,
        ActionSink,
        CloseMode,
        Disposition,
        NativeAdapter,
        NativeHandler,
        NativeRequestContext,
        Operation,
        OutboundSink,
    },
    app::ConnectionView,
};
pub use witness::{WitnessContext, WitnessLog};

/// Scripted adapter/framing failure.
#[derive(Debug, thiserror::Error)]
pub enum ScriptError {
    /// The frame text could not be parsed.
    #[error("malformed script frame")]
    Malformed,
    /// `classify` was asked to fail after queueing its actions.
    #[error("scripted classify failure")]
    Classify,
    /// `complete` was asked to fail.
    #[error("scripted complete failure")]
    Complete,
    /// The encoder was asked to fail.
    #[error("scripted encode failure")]
    Encode,
}

/// What the handler does for one request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispatchKind {
    /// Complete normally.
    Ok,
    /// Complete with a disposition that closes the connection.
    Close,
    /// Panic inside the handler future.
    Panic,
    /// Fail inside the adapter's `complete` call.
    FailComplete,
    /// Produce an outbound frame the encoder rejects.
    FailEncode,
    /// Notify the test and wait until the connection is cancelled.
    Block,
}

impl DispatchKind {
    fn parse(text: &str) -> Result<Self, ScriptError> {
        match text {
            "ok" => Ok(Self::Ok),
            "close" => Ok(Self::Close),
            "panic" => Ok(Self::Panic),
            "fail_complete" => Ok(Self::FailComplete),
            "fail_encode" => Ok(Self::FailEncode),
            "block" => Ok(Self::Block),
            _ => Err(ScriptError::Malformed),
        }
    }
}

/// Inbound scripted frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScriptFrame {
    bytes: Vec<u8>,
}

/// Outbound scripted frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScriptOutbound {
    bytes: Vec<u8>,
    fail: bool,
}

impl ScriptOutbound {
    fn normal(text: String) -> Self {
        Self {
            bytes: text.into_bytes(),
            fail: false,
        }
    }
}

/// Request delivered to the scripted handler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScriptRequest {
    kind: DispatchKind,
    id: u64,
}

impl ScriptRequest {
    /// Build a request with `kind` and diagnostic `id`.
    pub const fn new(kind: DispatchKind, id: u64) -> Self { Self { kind, id } }
}

/// Completion returned by the scripted handler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScriptCompletion {
    kind: DispatchKind,
    id: u64,
}

/// Per-connection adapter state (no state is needed).
#[derive(Debug)]
pub struct ScriptState;

/// Scripted adapter that turns text tokens into actions.
#[derive(Clone)]
pub struct ScriptAdapter {
    witnesses: WitnessLog,
}

impl ScriptAdapter {
    /// Build an adapter recording settlement into `witnesses`.
    pub fn new(witnesses: WitnessLog) -> Self { Self { witnesses } }
}

impl NativeAdapter for ScriptAdapter {
    type Inbound = ScriptFrame;
    type Outbound = ScriptOutbound;
    type Request = ScriptRequest;
    type Completion = ScriptCompletion;
    type ReplyContext = WitnessContext;
    type State = ScriptState;
    type Error = ScriptError;

    fn open(&self, _connection: &ConnectionView<'_>) -> ScriptState { ScriptState }

    fn classify(
        &self,
        _state: &mut ScriptState,
        frame: ScriptFrame,
        actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), ScriptError> {
        let text = std::str::from_utf8(&frame.bytes).map_err(|_| ScriptError::Malformed)?;
        for token in text.split('|').filter(|token| !token.is_empty()) {
            match token {
                "c" => actions.send_control(ScriptOutbound::normal("control-frame-".to_owned())),
                "z" => return Err(ScriptError::Classify),
                _ => {
                    let (kind_text, id_text) =
                        token.split_once(':').ok_or(ScriptError::Malformed)?;
                    let kind = DispatchKind::parse(kind_text)?;
                    let id = id_text.parse::<u64>().map_err(|_| ScriptError::Malformed)?;
                    let witness = self.witnesses.allocate();
                    actions.dispatch(
                        ScriptRequest::new(kind, id),
                        WitnessContext::new(witness, self.witnesses.clone()),
                    );
                }
            }
        }
        Ok(())
    }

    // @codescene(disable:"Excess Number of Function Arguments") `NativeAdapter::complete` takes
    // the four contract inputs plus `&self`; the signature is prescribed by the approved
    // native adapter contract. (2026-12-24)
    fn complete(
        &self,
        _state: &mut ScriptState,
        operation: Operation<WitnessContext>,
        completion: ScriptCompletion,
        out: &mut OutboundSink<'_, ScriptOutbound>,
    ) -> Result<Disposition, ScriptError> {
        let (_ticket, context) = operation.into_parts();
        self.witnesses.record_complete(context.witness);
        if completion.kind == DispatchKind::FailComplete {
            return Err(ScriptError::Complete);
        }
        if completion.kind == DispatchKind::FailEncode {
            out.send(ScriptOutbound {
                bytes: Vec::new(),
                fail: true,
            });
            return Ok(Disposition::Continue);
        }
        out.send(ScriptOutbound::normal(format!(
            "reply-{}-padding",
            completion.id
        )));
        if completion.kind == DispatchKind::Close {
            return Ok(Disposition::Close(CloseMode::Graceful));
        }
        Ok(Disposition::Continue)
    }

    fn abandon(
        &self,
        _state: &mut ScriptState,
        operation: Operation<WitnessContext>,
        cause: AbandonCause,
    ) {
        let (_ticket, context) = operation.into_parts();
        self.witnesses.record_abandon(context.witness, cause);
    }
}

/// Scripted handler sharing one `entered` notification with the test.
#[derive(Clone)]
pub struct ScriptHandler {
    entered: Arc<Notify>,
}

impl ScriptHandler {
    /// Build a handler that signals `entered` when a blocking request runs.
    pub fn new(entered: Arc<Notify>) -> Self { Self { entered } }
}

impl NativeHandler<ScriptAdapter> for ScriptHandler {
    fn handle(
        &self,
        request: ScriptRequest,
        _context: NativeRequestContext<'_>,
    ) -> impl std::future::Future<Output = ScriptCompletion> + Send {
        let entered = Arc::clone(&self.entered);
        async move {
            match request.kind {
                DispatchKind::Panic => panic!("scripted handler panic"),
                DispatchKind::Block => {
                    entered.notify_one();
                    std::future::pending::<ScriptCompletion>().await
                }
                kind => ScriptCompletion {
                    kind,
                    id: request.id,
                },
            }
        }
    }
}
