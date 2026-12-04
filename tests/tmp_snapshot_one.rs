//! Temporary harness for one trybuild snapshot; deleted after use.

#[test]
fn snapshot() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/prepared_app_rejects_borrowed_serializer.rs");
}
