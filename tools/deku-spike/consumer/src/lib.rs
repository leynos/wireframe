//! Check macro hygiene and typed handler registration in a separate package.
//!
//! A handler for a different request cannot be registered.
//!
//! ```compile_fail,E0308
//! fn unrelated(_: String) -> u16 { 1 }
//! peer_probe::Read { start: 5, count: 1 }.dispatch(unrelated);
//! ```
//!
//! Neither can a handler with the wrong completion type.
//!
//! ```compile_fail,E0308
//! peer_probe::Read { start: 5, count: 1 }.dispatch(|_| false);
//! ```

layouts::register_request!(Read);

#[test]
fn external_request_uses_only_body_bytes() {
    let body = [0, 107, 0, 3];
    let request = Read::decode(&body).expect("two register words");
    assert_eq!(request.encode().as_deref(), Some(body.as_slice()));
    assert_eq!(request.dispatch(|r| r.start + r.count), 110);
    assert_eq!(Read::decode(&[3, 0, 107, 0, 3]), None);
    assert_eq!(Read::decode(&body[..3]), None);
}
