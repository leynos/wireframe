//! Builder for configuring and connecting a wireframe client.

/// Reconstructs `WireframeClientBuilder` with one field updated to a new value.
///
/// This macro reduces duplication in type-changing builder methods that need to
/// create a new builder instance with different generic parameters. When a type
/// parameter changes, struct update syntax (`..self`) cannot be used, so fields
/// must be copied explicitly.
///
/// Use this macro for small builders with a limited number of fields (ten in
/// this case) and single-field updates per method. For larger builders with
/// many coordinated updates, prefer a dedicated helper method to keep the
/// reconstruction logic centralized and easier to audit (see
/// `WireframeApp::rebuild_with_params` and
/// `docs/builder-pattern-conventions.md`).
///
/// The hook fields need care because both `LifecycleHooks<C>` and
/// `RequestHooks<C>` are parameterized by the connection state type. When
/// changing `S` or `P`, the hooks can be moved directly since `C` is
/// unchanged. When changing `C` via `on_connection_setup`, the lifecycle
/// hooks and the request hooks are rebuilt for the new state type.
macro_rules! builder_field_update {
    // Serializer change: preserves P and C, moves hooks unchanged. Assembly
    // state is serializer-bound, so a replacement serializer clears the layers
    // and their envelope operations; reinstall them on the new builder.
    ($self:expr,serializer = $value:expr) => {
        WireframeClientBuilder {
            serializer: $value,
            codec: $self.codec,
            socket_options: $self.socket_options,
            preamble_config: $self.preamble_config,
            preamble_timeout: $self.preamble_timeout,
            lifecycle_hooks: $self.lifecycle_hooks,
            request_hooks: $self.request_hooks,
            tracing_config: $self.tracing_config,
            fragmentation: None,
            message_assembler: None,
            envelope_ops: None,
        }
    };
    // Preamble change: preserves S and C, moves hooks unchanged
    ($self:expr,preamble_config = $value:expr) => {
        WireframeClientBuilder {
            serializer: $self.serializer,
            codec: $self.codec,
            socket_options: $self.socket_options,
            preamble_config: $value,
            preamble_timeout: $self.preamble_timeout,
            lifecycle_hooks: $self.lifecycle_hooks,
            request_hooks: $self.request_hooks,
            tracing_config: $self.tracing_config,
            fragmentation: $self.fragmentation,
            message_assembler: $self.message_assembler,
            envelope_ops: $self.envelope_ops,
        }
    };
}

mod codec;
mod connect;
mod core;
mod fragmentation;
mod lifecycle;
#[cfg(feature = "pool")]
mod pool;
mod preamble;
mod request_hooks;
mod serializer;
mod tracing;

pub use core::WireframeClientBuilder;
