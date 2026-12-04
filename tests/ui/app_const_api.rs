//! Verifies public application configuration and packet constructors in const contexts.

use std::{num::NonZeroUsize, time::Duration};

use wireframe::{
    app::{Envelope, MemoryBudgets, MessageAssemblyConfig, PacketParts, WireframeApp},
    fragment::FragmentationConfig,
};

const ENVELOPE: Envelope = Envelope::new(7, Some(3), Vec::new());
const PACKET_PARTS: PacketParts = PacketParts::new(7, Some(3), Vec::new());

const fn configure_app(
    app: WireframeApp,
    fragmentation: Option<FragmentationConfig>,
    budgets: MemoryBudgets,
    assembly_cap: NonZeroUsize,
    assembly: MessageAssemblyConfig,
) -> WireframeApp {
    let _ = app.codec();
    app.fragmentation(fragmentation)
        .memory_budgets(budgets)
        .message_assembly(assembly)
        .max_concurrent_assemblies(assembly_cap)
}

const ASSEMBLY: MessageAssemblyConfig = MessageAssemblyConfig::new()
    .with_max_message_size(NonZeroUsize::MIN)
    .with_expiry(Duration::from_secs(5))
    .with_max_concurrent_assemblies(NonZeroUsize::MIN);

fn main() {
    let _ = (ENVELOPE, PACKET_PARTS, ASSEMBLY, configure_app);
}
