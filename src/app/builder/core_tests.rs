//! Coverage for core builder parameter propagation and defaults.

use std::{
    error::Error,
    io,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use rstest::{fixture, rstest};

use super::WireframeApp;
use crate::{
    app::{BudgetBytes, Envelope, MemoryBudgets, MessageAssemblyConfig},
    codec::LengthDelimitedFrameCodec,
    hooks::{ConnectionContext, WireframeProtocol},
    message::{DecodeWith, EncodeWith},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::TestAssembler,
};

type TestApp = WireframeApp<BincodeSerializer, (), Envelope, LengthDelimitedFrameCodec>;

/// Fail the test unless `condition` holds, naming what was expected.
///
/// These cases return `Result` so fixture errors propagate with `?`; this helper
/// keeps that style without repeating the error conversion in every case.
fn check(condition: bool, message: &str) -> Result<(), Box<dyn Error>> {
    if condition {
        return Ok(());
    }
    Err(io::Error::other(message).into())
}

#[fixture]
fn app_builder() -> Result<TestApp, Box<dyn Error>> {
    let app = TestApp::new()
        .map_err(|error| io::Error::other(format!("failed to construct test app: {error}")))?;
    if app.fragmentation.is_some() {
        return Err(io::Error::other("fixture expects default fragmentation disabled").into());
    }
    if app.memory_budgets.is_some() {
        return Err(io::Error::other("fixture expects default memory budgets disabled").into());
    }
    if app.message_assembly != MessageAssemblyConfig::new() {
        return Err(
            io::Error::other("fixture expects the derived assembly cap, not an override").into(),
        );
    }
    Ok(app)
}

#[fixture]
fn memory_budgets() -> Result<MemoryBudgets, Box<dyn Error>> {
    let per_message = NonZeroUsize::new(1024).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "message budget must be non-zero",
        )
    })?;
    let per_connection = NonZeroUsize::new(4096).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "connection budget must be non-zero",
        )
    })?;
    let in_flight = NonZeroUsize::new(2048).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "in-flight budget must be non-zero",
        )
    })?;
    Ok(MemoryBudgets::new(
        BudgetBytes::new(per_message),
        BudgetBytes::new(per_connection),
        BudgetBytes::new(in_flight),
    ))
}

#[rstest]
fn builder_defaults_fragmentation_to_disabled(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    check(
        app_builder?.fragmentation.is_none(),
        "fragmentation should be disabled by default",
    )
}

#[rstest]
fn builder_defaults_memory_budgets_to_disabled(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    check(
        app_builder?.memory_budgets.is_none(),
        "memory budgets should be disabled by default",
    )
}

#[rstest]
fn fragmentation_survives_only_until_the_builder_is_reconfigured(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let fragmented = app_builder?.enable_fragmentation();
    check(
        fragmented.fragmentation.is_some(),
        "enable_fragmentation should configure fragmentation",
    )?;

    let recoded = fragmented.with_codec(LengthDelimitedFrameCodec::new(2048));
    check(
        recoded.fragmentation.is_none(),
        "with_codec should clear fragmentation configuration",
    )?;

    let resized = recoded.enable_fragmentation().buffer_capacity(2048);
    check(
        resized.fragmentation.is_none(),
        "buffer_capacity should clear fragmentation configuration",
    )
}

#[rstest]
fn memory_budgets_survive_every_reconfiguration(
    app_builder: Result<TestApp, Box<dyn Error>>,
    memory_budgets: Result<MemoryBudgets, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let configured = memory_budgets?;
    let stored = app_builder?.memory_budgets(configured);
    check(
        stored.memory_budgets == Some(configured),
        "memory_budgets should store the configured value",
    )?;

    let recoded = stored.with_codec(LengthDelimitedFrameCodec::new(4096));
    check(
        recoded.memory_budgets == Some(configured),
        "with_codec should preserve configured memory budgets",
    )?;

    let reserialized = recoded.serializer(BincodeSerializer);
    check(
        reserialized.memory_budgets == Some(configured),
        "serializer should preserve configured memory budgets",
    )
}

#[rstest]
fn max_concurrent_assemblies_survives_every_reconfiguration(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let limit = NonZeroUsize::new(32).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "assembly cap must be non-zero")
    })?;
    let stored = app_builder?.max_concurrent_assemblies(limit);
    check(
        stored.message_assembly.max_concurrent_assemblies() == Some(limit),
        "max_concurrent_assemblies should store the configured cap",
    )?;

    let recoded = stored.with_codec(LengthDelimitedFrameCodec::new(4096));
    check(
        recoded.message_assembly.max_concurrent_assemblies() == Some(limit),
        "with_codec should preserve the configured cap",
    )?;

    let reserialized = recoded.serializer(BincodeSerializer);
    check(
        reserialized.message_assembly.max_concurrent_assemblies() == Some(limit),
        "serializer should preserve the configured cap",
    )?;

    let resized = reserialized.buffer_capacity(2048);
    check(
        resized.message_assembly.max_concurrent_assemblies() == Some(limit),
        "buffer_capacity should preserve the configured cap",
    )
}

#[rstest]
fn message_assembly_survives_every_reconfiguration(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let size = NonZeroUsize::new(1024 * 1024)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "size cap must be non-zero"))?;
    let config = MessageAssemblyConfig::new()
        .with_max_message_size(size)
        .with_expiry(Duration::from_secs(5));
    let stored = app_builder?.message_assembly(config);
    check(
        stored.message_assembly == config,
        "message_assembly should store the configuration",
    )?;

    let recoded = stored.with_codec(LengthDelimitedFrameCodec::new(4096));
    check(
        recoded.message_assembly == config,
        "with_codec should preserve the assembly configuration",
    )?;

    let reserialized = recoded.serializer(BincodeSerializer);
    check(
        reserialized.message_assembly == config,
        "serializer should preserve the assembly configuration",
    )?;

    let resized = reserialized.buffer_capacity(2048);
    check(
        resized.message_assembly == config,
        "buffer_capacity should preserve the assembly configuration",
    )
}

/// The concurrent cap has its own builder method, which must update the
/// stored configuration without discarding the size cap and expiry.
#[rstest]
fn max_concurrent_assemblies_keeps_the_other_assembly_settings(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let size = NonZeroUsize::new(4096)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "size cap must be non-zero"))?;
    let limit = NonZeroUsize::new(8)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cap must be non-zero"))?;
    let config = MessageAssemblyConfig::new()
        .with_max_message_size(size)
        .with_expiry(Duration::from_secs(5));
    let app = app_builder?
        .message_assembly(config)
        .max_concurrent_assemblies(limit);
    let stored = app.message_assembly;
    check(
        stored.max_concurrent_assemblies() == Some(limit),
        "max_concurrent_assemblies should store the concurrent cap",
    )?;
    check(
        stored.max_message_size() == Some(size),
        "max_concurrent_assemblies should keep the size cap",
    )?;
    check(
        stored.expiry() == Some(Duration::from_secs(5)),
        "max_concurrent_assemblies should keep the expiry",
    )
}

/// Raising the assembly cap must leave the codec frame length alone: that
/// length alone sizes the per-connection read buffer.
#[rstest]
fn message_assembly_leaves_the_codec_frame_length_unchanged(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let size = NonZeroUsize::new(64 * 1024 * 1024)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "size cap must be non-zero"))?;
    let app = app_builder?.buffer_capacity(2048);
    let before = app.codec.max_frame_length();
    let configured = app.message_assembly(MessageAssemblyConfig::new().with_max_message_size(size));
    check(
        configured.codec.max_frame_length() == before,
        "message_assembly must not change the codec frame length",
    )
}

/// Serializer that carries a marker so `with_serializer` can be observed.
///
/// `Default` resets the marker to zero, which is exactly the value a mutant
/// that drops the initializer installs.
#[derive(Debug, Default)]
struct MarkerSerializer(u8);

impl Serializer for MarkerSerializer {
    fn serialize<M>(&self, _value: &M) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        Err(io::Error::other("the marker serializer never encodes").into())
    }

    fn deserialize<M>(&self, _bytes: &[u8]) -> Result<(M, usize), Box<dyn Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        Err(io::Error::other("the marker serializer never decodes").into())
    }
}

/// Protocol double that records each command-end hook it receives.
#[derive(Clone, Default)]
struct RecordingProtocol {
    command_ends: Arc<AtomicUsize>,
}

impl WireframeProtocol for RecordingProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_command_end(&self, _ctx: &mut ConnectionContext) {
        self.command_ends.fetch_add(1, Ordering::SeqCst);
    }
}

type MarkerApp = WireframeApp<MarkerSerializer, (), Envelope, LengthDelimitedFrameCodec>;

#[rstest]
fn protocol_accessor_reports_absent_and_installed_protocol(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let bare = app_builder?;
    check(
        bare.protocol().is_none(),
        "a bare builder should expose no protocol",
    )?;

    let recorder = RecordingProtocol::default();
    let installed = bare.with_protocol(recorder.clone());
    let handle = installed
        .protocol()
        .ok_or_else(|| io::Error::other("with_protocol should install the protocol"))?;
    handle.on_command_end(&mut ConnectionContext::default());
    check(
        recorder.command_ends.load(Ordering::SeqCst) == 1,
        "a hook called through the returned handle should reach the installed protocol",
    )
}

#[rstest]
fn message_assembler_accessor_reports_absent_and_installed_assembler(
    app_builder: Result<TestApp, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let bare = app_builder?;
    check(
        bare.message_assembler().is_none(),
        "a bare builder should expose no message assembler",
    )?;

    let installed = bare.with_message_assembler(TestAssembler);
    check(
        installed.message_assembler().is_some(),
        "with_message_assembler should install the assembler",
    )
}

#[rstest]
fn with_serializer_installs_the_supplied_serializer() -> Result<(), Box<dyn Error>> {
    let app = MarkerApp::with_serializer(MarkerSerializer(7))
        .map_err(|error| io::Error::other(format!("with_serializer failed: {error}")))?;
    check(
        app.serializer.0 == 7,
        "with_serializer should store the supplied serializer, not the default",
    )
}
