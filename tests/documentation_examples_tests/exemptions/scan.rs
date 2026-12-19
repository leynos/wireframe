//! Walk `docs/` and `examples/` for ignored fences missing from the ledger.
//!
//! Markdown code fences and Rustdoc fences inside `.rs` files both count, so
//! a new exemption in either file kind fails until the ledger records it.

use super::{EXEMPTION_LEDGER, Source, ignored_fence_count, ignored_rustdoc_fence_count};

/// Walk `directory`, collecting files that hold an ignored fence but are
/// absent from [`EXEMPTION_LEDGER`].
///
/// Each entry's work is delegated, so the walk carries one fallible step at a
/// time and the loop keeps a single responsibility.
pub(super) fn collect_ignored_documents(
    dir: &cap_std::fs_utf8::Dir,
    directory: &camino::Utf8Path,
    unledgered: &mut Vec<String>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    for result in dir.read_dir(directory)? {
        record_entry(dir, &result?, directory, unledgered)?;
    }
    Ok(())
}

/// Record one entry below `directory`, descending when it names a directory.
fn record_entry(
    dir: &cap_std::fs_utf8::Dir,
    entry: &cap_std::fs_utf8::DirEntry,
    directory: &camino::Utf8Path,
    unledgered: &mut Vec<String>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let path = directory.join(entry.file_name()?);
    if entry.file_type()?.is_dir() {
        return collect_ignored_documents(dir, &path, unledgered);
    }
    record_ignored_source(dir, &path, unledgered)
}

/// Count the ignored fences in `source`, following the rules for `path`.
pub(super) fn count_ignored_fences(path: &str, source: &str) -> usize {
    match camino::Utf8Path::new(path).extension() {
        Some("md") => ignored_fence_count(Source(source)),
        Some("rs") => ignored_rustdoc_fence_count(Source(source)),
        _ => 0,
    }
}

/// Report whether `path` and its `source` need a ledger entry.
pub(super) fn needs_ledger_entry(path: &camino::Utf8Path, source: &str) -> bool {
    count_ignored_fences(path.as_str(), source) > 0
        && !EXEMPTION_LEDGER
            .iter()
            .any(|(document, _)| *document == path.as_str())
}

/// Record `path` when it is Markdown or Rust source that keeps an unledgered
/// ignored fence.
fn record_ignored_source(
    dir: &cap_std::fs_utf8::Dir,
    path: &camino::Utf8Path,
    unledgered: &mut Vec<String>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if !matches!(path.extension(), Some("md" | "rs")) {
        return Ok(());
    }
    let source = dir.read_to_string(path)?;
    if needs_ledger_entry(path, &source) {
        unledgered.push(path.to_string());
    }
    Ok(())
}
