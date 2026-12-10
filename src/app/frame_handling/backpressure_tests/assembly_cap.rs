//! Coverage for how an explicit assembly size cap meets the memory budgets
//! (issue #1019).

use std::{io, num::NonZeroUsize};

use rstest::rstest;

use super::{TestResult, custom_budgets, resolve_effective_budgets};

/// Explicit budgets are the operator's stated limits, so an assembly cap
/// never widens them.
#[rstest]
fn resolve_keeps_explicit_budgets_despite_a_larger_assembly_cap() -> TestResult {
    let explicit = custom_budgets(512, 2048, 4096)?;
    let cap = NonZeroUsize::new(1024 * 1024);
    let resolved = resolve_effective_budgets(Some(explicit), 1024, cap);
    if resolved != explicit {
        return Err(io::Error::other(format!(
            "expected explicit budgets {explicit:?}, got {resolved:?}"
        ))
        .into());
    }
    Ok(())
}

/// Derived budgets must admit an explicit assembly cap, with the aggregate
/// headroom the frame-derived budgets have.
#[rstest]
fn resolve_raises_derived_budgets_to_an_explicit_assembly_cap() -> TestResult {
    let cap = NonZeroUsize::new(1024 * 1024);
    let resolved = resolve_effective_budgets(None, 1024, cap);
    let observed = (
        resolved.bytes_per_message().as_usize(),
        resolved.bytes_per_connection().as_usize(),
        resolved.bytes_in_flight().as_usize(),
    );
    let expected = (1024 * 1024, 4 * 1024 * 1024, 4 * 1024 * 1024);
    if observed != expected {
        return Err(io::Error::other(format!(
            "expected derived budgets {expected:?}, got {observed:?}"
        ))
        .into());
    }
    Ok(())
}
