//! Verifies public application configuration and packet constructors in const contexts.

use std::{num::NonZeroUsize, time::Duration};

use wireframe::{
    app::{Envelope, MemoryBudgets, MessageAssemblyConfig, PacketParts, WireframeApp},
    fragment::FragmentationConfig,
};

const ENVELOPE: Envelope = Envelope::new(7, Some(3), Vec::new());
const PACKET_PARTS: PacketParts = PacketParts::new(7, Some(3), Vec::new());

/// The builder settings [`configure_app`] applies, grouped so the fixture
/// exercises one configuration value rather than a parameter list.
struct AppSettings {
    fragmentation: Option<FragmentationConfig>,
    budgets: MemoryBudgets,
    assembly_cap: NonZeroUsize,
    assembly: MessageAssemblyConfig,
}

const fn configure_app(app: WireframeApp, settings: AppSettings) -> WireframeApp {
    let _ = app.codec();
    app.fragmentation(settings.fragmentation)
        .memory_budgets(settings.budgets)
        .message_assembly(settings.assembly)
        .max_concurrent_assemblies(settings.assembly_cap)
}

const ASSEMBLY: MessageAssemblyConfig = MessageAssemblyConfig::new()
    .with_max_message_size(NonZeroUsize::MIN)
    .with_expiry(Duration::from_secs(5))
    .with_max_concurrent_assemblies(NonZeroUsize::MIN);

fn main() {
    let _ = (ENVELOPE, PACKET_PARTS, ASSEMBLY, configure_app);
}
