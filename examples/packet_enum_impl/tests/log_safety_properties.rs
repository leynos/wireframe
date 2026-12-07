//! Property coverage for peer-controlled chat text in the log output.
//!
//! The named cases in [`super::log_safety`] pin exact hostile inputs. This
//! property generalizes the same invariant over arbitrary peer text: however a
//! peer shapes `user` or `msg`, the rendered record stays one line and carries
//! no raw control characters (CWE-117).

use proptest::prelude::*;

use super::log_safety::{CapturedField, Observation, RecordedAs, decode_chat};

/// Strategy for peer text, weighted towards record-breaking control characters.
fn peer_text() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => any::<String>(),
        2 => prop::collection::vec(any::<char>(), 0..16)
            .prop_map(|chars| chars.into_iter().collect()),
        1 => prop::collection::vec(record_breaker(), 0..16)
            .prop_map(|chars| chars.into_iter().collect()),
    ]
}

/// Strategy for a character that can break a line-oriented record.
fn record_breaker() -> impl Strategy<Value = char> {
    prop_oneof![
        Just('\r'),
        Just('\n'),
        Just('\u{1b}'),
        Just('\u{0}'),
        Just('\u{7f}'),
        Just('\u{85}'),
        any::<char>(),
    ]
}

/// Assert one observation keeps peer text within a single log record.
fn assert_log_safety(observed: &Observation, user: &str, msg: &str) -> Result<(), TestCaseError> {
    assert_structured_fields(&observed.events, user, msg)?;
    assert_single_record(&observed.output)
}

/// Assert exactly one event carries the static message and Debug peer fields.
fn assert_structured_fields(
    events: &[Vec<CapturedField>],
    user: &str,
    msg: &str,
) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        events.len(),
        1,
        "one chat frame must produce exactly one event"
    );
    let Some(event) = events.first() else {
        return Err(TestCaseError::fail("no captured event"));
    };
    let expected_user = format!("{user:?}");
    let expected_msg = format!("{msg:?}");
    assert_debug_field(event, "message", "chat message")?;
    assert_debug_field(event, "user", &expected_user)?;
    assert_debug_field(event, "msg", &expected_msg)
}

/// Assert one captured field is Debug-formatted with the expected rendering.
fn assert_debug_field(
    event: &[CapturedField],
    name: &str,
    expected: &str,
) -> Result<(), TestCaseError> {
    let field = event.iter().find(|field| field.name == name);
    let Some(field) = field else {
        return Err(TestCaseError::fail(format!("no `{name}` field")));
    };
    prop_assert_eq!(
        field.recorded_as,
        RecordedAs::Debug,
        "`{}` must arrive through record_debug",
        name
    );
    prop_assert_eq!(
        field.value.as_str(),
        expected,
        "`{}` must be recorded in Debug form",
        name
    );
    Ok(())
}

/// Assert the rendered output is exactly one control-free record.
fn assert_single_record(output: &[u8]) -> Result<(), TestCaseError> {
    let text = String::from_utf8_lossy(output);
    let controls: Vec<char> = text.chars().filter(|ch| ch.is_control()).collect();
    prop_assert_eq!(
        controls,
        ['\n'],
        "only the record terminator may be a control character: {:?}",
        text
    );
    prop_assert_eq!(
        output.iter().filter(|byte| **byte == b'\n').count(),
        1,
        "output must hold exactly one record: {:?}",
        text
    );
    prop_assert_eq!(
        output.last(),
        Some(&b'\n'),
        "the record must be newline-terminated: {:?}",
        text
    );
    prop_assert!(
        text.contains("chat message"),
        "the rendered record must carry the static message: {:?}",
        text
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Arbitrary peer text stays data within one log record.
    #[test]
    fn chat_text_stays_data_in_one_log_record(user in peer_text(), msg in peer_text()) {
        let observed = decode_chat(&user, &msg)
            .map_err(|error| TestCaseError::fail(format!("decode failed: {error}")))?;
        assert_log_safety(&observed, &user, &msg)?;
    }
}
