# HarnessApp — iOS thin client

The iOS app is a **thin client** for the harness daemon (`harnessd`). It renders live
sessions, streams assistant/tool activity, and handles tool-approval prompts. All the
real work happens in `harnessd`; the app just speaks the wire protocol over a
WebSocket and a small REST surface.

## Where it runs

This target is developed and built **natively on the Mac** — there is no Linux or
container path for the iOS app (the Rust workspace has its own devcontainer; the app
does not use it). You need:

- **Xcode 26.x** with the **iOS 26 SDK**
- **Swift 6 language mode** (strict concurrency; `DaemonClient` is `@MainActor`)
- A Mac to run the simulator / device builds

The daemon is reached over the owner's **Tailscale** network, so the endpoint is
typically a `100.x.y.z` address or a MagicDNS name (see `HarnessApp.swift` and
`PairingView.swift`). Nothing is exposed to the public internet.

## Layout

```
ios/
├── HarnessApp/
│   ├── HarnessApp.swift            @main App entry; owns the DaemonClient
│   ├── Protocol/
│   │   └── Protocol.swift          Codable mirror of crates/harness-proto
│   ├── Client/
│   │   └── DaemonClient.swift      @MainActor ObservableObject: WebSocket + REST
│   └── Views/
│       ├── ContentView.swift       NavigationSplitView: session list + transcript
│       ├── TranscriptView.swift    streaming user/assistant/thinking/tool lines
│       ├── ApprovalCard.swift      confirmation card (design doc §7.4)
│       └── PairingView.swift       QR-scan placeholder + manual endpoint entry
├── HarnessAppTests/
│   └── FixtureTests.swift          protocol parity contract test
└── README.md
```

## The protocol parity contract

`crates/harness-proto/src/lib.rs` is the **single source of truth** for the wire
protocol. `Protocol.swift` is a hand-maintained `Codable` mirror of it. To make sure
the two never silently drift, both sides round-trip the **same golden JSON fixtures**
in `proto-fixtures/`:

- Rust: `crates/harness-proto/tests/fixtures.rs`
- Swift: `HarnessAppTests/FixtureTests.swift`

Each test decodes every fixture into the appropriate type (`client_*.json` →
`ClientMessage`, `server_*.json` → `ServerMessage`), re-encodes it, and asserts the
result is **JSON-value-equal** to the original (key order is ignored — Swift's
`JSONEncoder` doesn't preserve order, so equality is compared on normalized
`JSONSerialization` objects). There are also forward-compatibility tests proving that
an unknown event type or message type decodes to `.unknown` instead of throwing.

**Any client-visible protocol change starts in `lib.rs` and the fixtures.** Changing a
fixture fails *both* suites until Rust and Swift are both updated — that's the whole
point.

The Swift test reads `proto-fixtures/` directly from the source tree (resolved from
`#filePath`), so there is one shared golden set and nothing to copy. If you need a
self-contained bundle (e.g. running tests on a device), add `proto-fixtures/*.json`
as a *Copy Bundle Resources* phase of the test target and switch the lookup in
`FixtureTests.fixturesDirectory()` to a bundle-resource path.

## Continuous integration

CI runs on the **`macos-m4` Forgejo runner** (native Apple silicon; no simulator
farm or Linux). The test job is:

```sh
xcodebuild -scheme HarnessApp \
  -destination 'generic/platform=iOS Simulator' \
  build test
```

This builds the app and runs `FixtureTests`, which is what enforces protocol parity
with the Rust crate on every push.

## TODO — open in Xcode

There is intentionally **no `.xcodeproj` / `.xcworkspace` checked in yet** — these are
just the source files. To make them buildable, do one of:

1. **Xcode project (recommended, simplest to start):** create a new iOS App project
   named `HarnessApp`, then add the `HarnessApp/` group as the app target's sources
   and `HarnessAppTests/FixtureTests.swift` to a Unit Testing bundle target. Set the
   deployment target to iOS 26, enable the Swift 6 language mode, and add `@testable
   import HarnessApp`. Commit the generated `.xcodeproj` so the `xcodebuild` command
   above resolves the `HarnessApp` scheme.
2. **Swift Package (alternative):** wrap these sources in a `Package.swift` with an
   app target and a test target, and generate the Xcode project from SPM. The fixture
   test would then locate fixtures via `Bundle.module` (see the note above).

Until that project/package is added, treat this directory as the canonical source of
the iOS client; the files compile as-is against the iOS 26 SDK / Swift 6.
