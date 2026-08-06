//
//  FixtureTests.swift
//  HarnessAppTests
//
//  The Swift half of the protocol parity contract. This mirrors the Rust test in
//  `crates/harness-proto/tests/fixtures.rs`: every file in `proto-fixtures/` is
//  decoded into the appropriate protocol type, re-encoded, and asserted to be
//  JSON-value-equal to the original. Because Swift `JSONEncoder` does not preserve
//  key order, equality is compared on normalized `JSONSerialization` objects rather
//  than raw bytes.
//
//  Filename convention (identical to the Rust side):
//    * `client_*.json`       -> `ClientMessage`
//    * `server_*.json`       -> `ServerMessage`
//    * `server_event_*.json` -> also `ServerMessage` (a wrapped event)
//
//  Locating the fixtures
//  ---------------------
//  These tests read `proto-fixtures/` directly from the source tree, resolved
//  relative to this file via `#filePath` (…/ios/HarnessAppTests/ -> repo root). That
//  keeps the single golden set shared with the Rust crate — no copying, no drift.
//  If you'd rather run the tests from a fully self-contained bundle (e.g. on a
//  device), add `proto-fixtures/*.json` as a "Copy Bundle Resources" build phase of
//  the test target and switch `fixturesDirectory()` to `Bundle.module`/test bundle
//  resource lookup instead.
//

import XCTest
@testable import HarnessApp

final class FixtureTests: XCTestCase {

    // MARK: Fixture location

    /// Absolute path to the repo's `proto-fixtures/` directory, derived from this
    /// source file's location at compile time.
    private func fixturesDirectory() -> URL {
        // #filePath = <repo>/ios/HarnessAppTests/FixtureTests.swift
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // HarnessAppTests
            .deletingLastPathComponent()   // ios
            .deletingLastPathComponent()   // <repo>
            .appendingPathComponent("proto-fixtures", isDirectory: true)
    }

    private func fixtureURLs() throws -> [URL] {
        let dir = fixturesDirectory()
        let all = try FileManager.default.contentsOfDirectory(
            at: dir, includingPropertiesForKeys: nil)
        return all.filter { $0.pathExtension == "json" }.sorted { $0.lastPathComponent < $1.lastPathComponent }
    }

    // MARK: The contract

    /// Decode every fixture into its type, re-encode, and assert value-equality.
    func testEveryFixtureRoundTrips() throws {
        let urls = try fixtureURLs()
        XCTAssertGreaterThanOrEqual(urls.count, 20,
            "expected the full fixture set, only found \(urls.count)")

        let encoder = JSONEncoder()
        let decoder = JSONDecoder()

        for url in urls {
            let name = url.lastPathComponent
            let raw = try Data(contentsOf: url)

            let reencoded: Data
            if name.hasPrefix("client_") {
                let value = try decoder.decode(ClientMessage.self, from: raw)
                reencoded = try encoder.encode(value)
            } else if name.hasPrefix("server_") {
                let value = try decoder.decode(ServerMessage.self, from: raw)
                reencoded = try encoder.encode(value)
            } else {
                XCTFail("\(name): fixture must start with 'client_' or 'server_'")
                continue
            }

            let original = try JSONSerialization.jsonObject(with: raw)
            let round = try JSONSerialization.jsonObject(with: reencoded)
            XCTAssertTrue(jsonEqual(original, round),
                "\(name): round-trip changed the JSON (protocol drift).\n" +
                "  original:  \(prettyString(from: raw))\n" +
                "  reencoded: \(prettyString(from: reencoded))")
        }
    }

    /// Forward compatibility: an unknown event type must decode to `.unknown` and not
    /// throw. Mirrors `unknown_event_type_is_tolerated` in the Rust suite.
    func testUnknownEventTypeIsTolerated() throws {
        let raw = Data("""
        { "type": "event", "seq": 99, "session": "s_x", "ts": "2026-08-06T00:00:00Z",
          "event": { "type": "some.future.event", "whatever": 1 } }
        """.utf8)
        let message = try JSONDecoder().decode(ServerMessage.self, from: raw)
        guard case .event(let envelope) = message else {
            return XCTFail("expected an .event envelope")
        }
        XCTAssertEqual(envelope.event, .unknown)
    }

    /// Forward compatibility: an unknown top-level server message must decode to
    /// `.unknown`. Mirrors `unknown_server_message_is_tolerated`.
    func testUnknownServerMessageIsTolerated() throws {
        let raw = Data(#"{ "type": "some_future_message", "foo": 1 }"#.utf8)
        let message = try JSONDecoder().decode(ServerMessage.self, from: raw)
        XCTAssertEqual(message, .unknown)
    }

    // MARK: JSON value equality

    /// Deep structural equality over `JSONSerialization` output (dictionaries, arrays,
    /// strings, numbers, bools, null), ignoring dictionary key order. Uses
    /// `NSObject.isEqual`, which deep-compares `NSDictionary`/`NSArray` and treats
    /// numerically-equal `NSNumber`s (including bool-vs-number) as equal.
    private func jsonEqual(_ lhs: Any, _ rhs: Any) -> Bool {
        (lhs as? NSObject)?.isEqual(rhs as? NSObject) ?? false
    }

    private func prettyString(from data: Data) -> String {
        String(decoding: data, as: UTF8.self)
    }
}
