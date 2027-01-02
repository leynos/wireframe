//! `AdapterContractError` requires a wildcard arm downstream.
//!
//! `AdapterContractError` is `#[non_exhaustive]` so a later violation can be
//! added without a breaking change. A downstream match over today's variants
//! must therefore be rejected.
use wireframe::adapter::AdapterContractError;

fn describe_contract(error: AdapterContractError) -> &'static str {
    match error {
        AdapterContractError::ActionAfterClose => "action after close",
        AdapterContractError::DuplicateCompletion => "duplicate completion",
        AdapterContractError::UnknownOperation => "unknown operation",
        AdapterContractError::ForeignSession => "foreign session",
    }
}

fn main() {
    let _ = describe_contract;
}
