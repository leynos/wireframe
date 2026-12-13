//! Couples the shared-payload witness's switch to the roadmap checkbox.
//!
//! `docs/roadmap.md` item `11.1.2` is what flips the witness from
//! `Materialized` to `Shared`. Ticking the box while the switch still says
//! `Materialized` would leave the witness claiming a contract the roadmap says
//! has landed, so this module fails `make test` in that state.

use super::witness::{SERIALIZER_OUTPUT, SerializerOutput};

/// The roadmap item that flips the shared-payload witness.
const ROADMAP_ITEM: RoadmapItem = RoadmapItem("11.1.2.");

/// A roadmap item identifier, such as `11.1.2.`.
#[derive(Clone, Copy)]
struct RoadmapItem(&'static str);

impl RoadmapItem {
    /// Returns the item's text.
    const fn as_str(&self) -> &'static str { self.0 }
}

/// The two documents the coupling check reads.
#[derive(Clone, Copy)]
struct Roadmap<'a>(&'a str);

impl<'a> Roadmap<'a> {
    /// Returns the roadmap's text.
    const fn text(self) -> &'a str { self.0 }
}

/// `docs/roadmap.md`, read at compile time so the coupling cannot be skipped.
const ROADMAP_DOC: &str = include_str!("../../../docs/roadmap.md");

/// Returns whether a roadmap item is ticked.
fn roadmap_item_is_ticked(roadmap: Roadmap<'_>, item: RoadmapItem) -> Result<bool, String> {
    let needle = format!("] {}", item.as_str());
    let matching: Vec<&str> = roadmap
        .text()
        .lines()
        .filter(|line| line.starts_with("- [") && line.contains(needle.as_str()))
        .collect();
    match matching.as_slice() {
        [line] => Ok(line.starts_with("- [x]")),
        [] => Err(format!("docs/roadmap.md has no item `{}`", item.as_str())),
        _ => Err(format!(
            "docs/roadmap.md has more than one item `{}`",
            item.as_str()
        )),
    }
}

/// Checks the witness switch against the roadmap checkbox.
fn switch_matches_roadmap(roadmap: Roadmap<'_>, switch: SerializerOutput) -> Result<(), String> {
    let is_ticked = roadmap_item_is_ticked(roadmap, ROADMAP_ITEM)?;
    if is_ticked && switch != SerializerOutput::Shared {
        return Err(format!(
            "roadmap item `{}` is ticked but SERIALIZER_OUTPUT is `{switch:?}`; set it to \
             `Shared` in the witness",
            ROADMAP_ITEM.as_str()
        ));
    }
    Ok(())
}

#[test]
fn switch_tracks_roadmap_item_11_1_2() {
    switch_matches_roadmap(Roadmap(ROADMAP_DOC), SERIALIZER_OUTPUT)
        .expect("the witness switch must track roadmap item 11.1.2");
}

#[test]
fn a_ticked_item_with_a_materialized_switch_is_rejected() {
    let roadmap = "- [x] 11.1.2. Deliver shared serializer output\n";

    assert!(
        switch_matches_roadmap(Roadmap(roadmap), SerializerOutput::Materialized).is_err(),
        "a ticked 11.1.2 must reject a materialized switch"
    );
}

#[test]
fn a_missing_roadmap_item_is_rejected() {
    let roadmap = "- [ ] 11.1.1. Convert internal packet payload storage\n";

    assert!(
        switch_matches_roadmap(Roadmap(roadmap), SerializerOutput::Materialized).is_err(),
        "a roadmap without 11.1.2 must fail rather than pass silently"
    );
}
