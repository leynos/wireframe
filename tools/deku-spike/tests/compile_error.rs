//! Pin the registration diagnostics of the disposable declaration macro.
#![forbid(unsafe_code)]

#[test]
fn handler_registration() {
    let tests = trybuild::TestCases::new();
    tests.pass("tests/ui/valid_handler.rs");
    tests.compile_fail("tests/ui/wrong_request.rs");
    tests.compile_fail("tests/ui/wrong_completion.rs");
}
