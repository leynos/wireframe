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

/// Check the directory walk against a fixture tree with known offenders.
#[cfg(test)]
pub(super) fn assert_fixture_walk_reports_unledgered_fences() -> Result<(), String> {
    let temp = tempfile::tempdir().map_err(|error| format!("temporary directory: {error}"))?;
    let root = camino::Utf8Path::from_path(temp.path())
        .ok_or_else(|| String::from("temporary directory path is not UTF-8"))?;
    let dir =
        cap_std::fs_utf8::Dir::open_ambient_dir(root.to_path_buf(), cap_std::ambient_authority())
            .map_err(|error| format!("temporary directory should open: {error}"))?;
    write_fixture_files(&dir)?;

    let mut unledgered = Vec::new();
    for directory in ["docs", "examples"] {
        collect_ignored_documents(&dir, camino::Utf8Path::new(directory), &mut unledgered)
            .map_err(|error| format!("{directory} fixture walk should succeed: {error}"))?;
    }
    unledgered.sort();
    let mut expected = vec![
        String::from("docs/new-guide.md"),
        String::from("docs/nested/new.md"),
        String::from("examples/new-example.rs"),
    ];
    expected.sort();
    if unledgered == expected {
        return Ok(());
    }
    Err(format!(
        "fixture walk reported {unledgered:?}, expected {expected:?}"
    ))
}

/// Write fixture Markdown and Rust files with ignored and hidden fences.
#[cfg(test)]
fn write_fixture_files(dir: &cap_std::fs_utf8::Dir) -> Result<(), String> {
    let ignored_markdown = "```rust,ignore\nlet value = 1;\n```\n";
    dir.create_dir_all("docs/nested")
        .map_err(|error| format!("docs fixture directory: {error}"))?;
    dir.write("docs/new-guide.md", ignored_markdown)
        .map_err(|error| format!("docs/new-guide.md: {error}"))?;
    dir.write("docs/nested/new.md", ignored_markdown)
        .map_err(|error| format!("docs/nested/new.md: {error}"))?;
    dir.write("docs/notes.txt", ignored_markdown)
        .map_err(|error| format!("docs/notes.txt: {error}"))?;
    dir.write("docs/clean.md", "```rust\nlet value = 1;\n```\n")
        .map_err(|error| format!("docs/clean.md: {error}"))?;
    dir.create_dir_all("examples")
        .map_err(|error| format!("examples fixture directory: {error}"))?;
    dir.write(
        "examples/new-example.rs",
        "/// ```rust,ignore\n/// let value = 1;\n/// ```\n",
    )
    .map_err(|error| format!("examples/new-example.rs: {error}"))?;
    dir.write(
        "examples/clean.rs",
        "/// ```rust\n/// let value = 1;\n/// ```\n",
    )
    .map_err(|error| format!("examples/clean.rs: {error}"))?;
    Ok(())
}
