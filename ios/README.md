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
│   ├── project.yml                 XcodeGen spec — the .xcodeproj is generated from this
│   ├── HarnessApp.swift            @main App entry; owns the DaemonClient
│   ├── Assets.xcassets             app icon + accent color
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

## Building — the project is generated (XcodeGen)

The `.xcodeproj` is **not committed**; it is generated from `HarnessApp/project.yml` so
the build is reproducible and CI-runnable (CI can't hand-edit a `.xcodeproj`). One-time:

```sh
brew install xcodegen
cd ios/HarnessApp && xcodegen generate      # -> HarnessApp.xcodeproj
open HarnessApp.xcodeproj                    # or build headless below
```

Headless build + test on a simulator (no signing needed):

```sh
xcodebuild test \
  -project ios/HarnessApp/HarnessApp.xcodeproj \
  -scheme HarnessApp \
  -destination 'platform=iOS Simulator,name=iPhone 17' \
  CODE_SIGNING_ALLOWED=NO
```

When you add or rename source files, edit `project.yml` (or just re-run `xcodegen
generate` — folder-based source paths are picked up automatically) rather than editing
the project in Xcode; the generated project is disposable.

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
farm or Linux). The `ios` job in `.forgejo/workflows/ci.yml` runs `xcodegen generate`
then `xcodebuild test` against an iOS 26.5 simulator — this builds the app and runs
`FixtureTests`, which enforces protocol parity with the Rust crate on every push.

## TestFlight

`.forgejo/workflows/release-ios.yml` archives the app and uploads it to TestFlight. It
triggers on a `ios-v*` tag push or manual dispatch, and is **inert until you add the
Apple secrets** (it logs a notice and exits 0 otherwise). What only you can do:

1. Enroll in the **Apple Developer Program** ($99/yr).
2. In **App Store Connect**, register an app record for bundle id `com.bruv.HarnessApp`
   (change the id in `project.yml` + the workflow if you prefer another).
3. Create an **App Store Connect API key** (Users & Access → Integrations → App Store
   Connect API), download the `AuthKey_XXXX.p8` **once**, and note the Key ID + Issuer ID.
4. Add these repo secrets (Forgejo → Settings → Actions → Secrets):

   | Secret | Value |
   |---|---|
   | `APPLE_TEAM_ID` | 10-char Team ID (Developer → Membership) |
   | `APP_STORE_CONNECT_KEY_ID` | the API Key ID |
   | `APP_STORE_CONNECT_ISSUER_ID` | the Issuer ID |
   | `APP_STORE_CONNECT_KEY_P8_B64` | `base64 -i AuthKey_XXXX.p8` |

Then `git tag ios-v0.1.0 && git push --tags` (or run the workflow manually) ships a
build to TestFlight. Signing is fully automatic via the API key
(`-allowProvisioningUpdates`); no certificates or profiles to manage by hand.
