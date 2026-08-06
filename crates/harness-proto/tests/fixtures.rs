//! Golden-fixture contract tests.
//!
//! Every file in `proto-fixtures/` is parsed into the appropriate protocol type and
//! re-serialized; the result must be JSON-value-equal to the original. This is the
//! mechanism that keeps the Rust and Swift implementations from drifting: changing
//! the protocol means changing a fixture, which fails both test suites until both
//! sides are updated. See `ios/HarnessAppTests/FixtureTests.swift` for the mirror.
//!
//! Filename convention:
//!   * `client_*.json`       -> [`harness_proto::ClientMessage`]
//!   * `server_*.json`       -> [`harness_proto::ServerMessage`]
//!   * `server_event_*.json` -> also [`harness_proto::ServerMessage`] (a wrapped event)

use harness_proto::{ClientMessage, ServerMessage};
use std::fs;
use std::path::PathBuf;

fn fixtures_dir() -> PathBuf {
    // CARGO_MANIFEST_DIR = crates/harness-proto; fixtures live at the repo root.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("proto-fixtures")
}

/// Parse `raw` as `T`, re-serialize, and assert value-equality with the source JSON.
fn round_trip<T>(name: &str, raw: &str)
where
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    let original: serde_json::Value = serde_json::from_str(raw)
        .unwrap_or_else(|e| panic!("{name}: source is not valid JSON: {e}"));
    let typed: T = serde_json::from_str(raw)
        .unwrap_or_else(|e| panic!("{name}: failed to deserialize into type: {e}"));
    let reserialized = serde_json::to_value(&typed)
        .unwrap_or_else(|e| panic!("{name}: failed to re-serialize: {e}"));
    assert_eq!(
        original, reserialized,
        "{name}: round-trip changed the JSON (protocol drift). Update the fixture or the type."
    );
}

#[test]
fn every_fixture_round_trips() {
    let dir = fixtures_dir();
    let mut checked = 0;
    for entry in fs::read_dir(&dir).expect("proto-fixtures dir must exist") {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let raw = fs::read_to_string(&path).unwrap();

        if name.starts_with("client_") {
            round_trip::<ClientMessage>(&name, &raw);
        } else if name.starts_with("server_") {
            round_trip::<ServerMessage>(&name, &raw);
        } else {
            panic!("{name}: fixture must start with 'client_' or 'server_'");
        }
        checked += 1;
    }
    assert!(
        checked >= 20,
        "expected the full fixture set, only found {checked}"
    );
}

#[test]
fn unknown_event_type_is_tolerated() {
    // Forward compatibility: an older client must not choke on a newer daemon's event.
    let raw = r#"{ "type": "event", "seq": 99, "session": "s_x", "ts": "2026-08-06T00:00:00Z",
                   "event": { "type": "some.future.event", "whatever": 1 } }"#;
    let msg: ServerMessage = serde_json::from_str(raw).expect("must not error on unknown event");
    match msg {
        ServerMessage::Event(env) => {
            assert!(matches!(env.event, harness_proto::Event::Unknown));
        }
        _ => panic!("expected an Event envelope"),
    }
}

#[test]
fn unknown_server_message_is_tolerated() {
    let raw = r#"{ "type": "some_future_message", "foo": 1 }"#;
    let msg: ServerMessage = serde_json::from_str(raw).expect("must not error on unknown message");
    assert!(matches!(msg, ServerMessage::Unknown));
}
