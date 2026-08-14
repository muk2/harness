# Distribution — how the harness ships

Two release channels, one rule: **tags release, pushes/PRs only build & test.**

Nothing is published by opening a PR or pushing to a branch. Those events run **CI**
(`.forgejo/workflows/ci.yml`): fmt, clippy, `cargo test`, the proto fixture contract, the
e2e smoke, and the iOS build+test on the `macos-m4` runner. A release happens **only when
a version tag is pushed** — and the tag *prefix* selects the channel.

## Trigger model

| You do… | What runs | Result |
|---|---|---|
| Open a PR / push to `develop` or `main` | `ci.yml` (lint · test · ios) | Green check. **No publish.** |
| `git tag vX.Y.Z && git push origin vX.Y.Z` | `release.yml` + `release-crates.yml` | Rust **binaries** + **crates** published |
| `git tag ios-vX.Y.Z && git push origin ios-vX.Y.Z` | `release-ios.yml` | iOS build uploaded to **TestFlight** |

Tags are the single source of a release. Branch protection / merge state does **not**
trigger anything — only the `push: tags:` event does.

---

## Channel 1 — Rust (`v*` tags)

Two artifacts come from one `vX.Y.Z` tag:

### a) Prebuilt binaries — `release.yml` ✅ implemented
Cross-compiles **`harnessd`** and **`harness-tui`** and attaches them to the release:

- **Linux** (`ubuntu-latest` container): `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`
- **macOS** (`macos-m4`): `aarch64-apple-darwin`, `x86_64-apple-darwin`

Each target is packaged as `harness-<target>.tar.gz` (both binaries inside). macOS
code-signing/notarization of these CLI binaries is a later milestone (design doc §9).

### b) Published crates — `release-crates.yml` ✅ implemented (#40)
Publishes the 5 workspace crates to the **Forgejo Cargo package registry** (private;
crates.io is the public alternative), in dependency order so the index resolves:

1. `harness-proto` (lib — the wire protocol; no internal deps)
2. `harness-core`  (lib — provider/runtime/store; deps proto)
3. `harnessd` · `harness-tui` · `harness-relay` (bins; dep core + proto)

Prereqs tracked in #40: publishable `[package]` metadata (`version`, `description`,
`license`, `repository`) on every crate, and internal path-deps carrying a `version`.

### Cut a Rust release
```bash
# ensure workspace version == the tag, land it on develop/main, then:
git tag v0.3.0
git push origin v0.3.0
```
→ `release.yml` builds/attaches binaries; `release-crates.yml` (once landed) publishes
the crates. Consumers then `cargo install harnessd` or depend on `harness-proto = "0.3"`.

---

## Channel 2 — iOS TestFlight (`ios-v*` tags) — `release-ios.yml` ✅ implemented

The iOS `.xcodeproj` is **generated** from `ios/HarnessApp/project.yml` by XcodeGen (it is
not committed), then archived and uploaded. Runs on `macos-m4`. Pipeline:

```
xcodegen generate
→ xcodebuild archive     (automatic signing via App Store Connect API key, -allowProvisioningUpdates)
→ xcodebuild -exportArchive   (method app-store-connect, destination=export → .ipa)
→ xcrun altool --upload-app   (upload the .ipa to TestFlight)
```

**What's distributed:** one signed build of **HarnessApp** (bundle id `com.bruv.HarnessApp`),
version = `MARKETING_VERSION`, build number = a unique per-run value (`date +%s`) so
TestFlight never rejects a duplicate. Export options disable symbol upload / build-number
munging (what makes `exportArchive` reliable) and the app declares export-compliance
(`ITSAppUsesNonExemptEncryption=NO`) so the build doesn't stall on "Missing Compliance".

The job is **inert until the Apple secrets exist** (it logs a notice and exits 0).

### Cut an iOS release
```bash
git tag ios-v0.3.0
git push origin ios-v0.3.0
```
→ TestFlight build appears in App Store Connect after ~5–15 min of processing. Add
internal testers / install via the TestFlight app.

---

## Secrets (Forgejo → Settings → Actions → Secrets)

| Secret | Channel | Purpose |
|---|---|---|
| `APPLE_TEAM_ID` | iOS | 10-char Team ID |
| `APP_STORE_CONNECT_KEY_ID` | iOS | App Store Connect API key ID |
| `APP_STORE_CONNECT_ISSUER_ID` | iOS | API key issuer ID |
| `APP_STORE_CONNECT_KEY_P8_B64` | iOS | base64 of the `AuthKey_XXXX.p8` |
| `CARGO_REGISTRIES_HARNESS_TOKEN` | crates (#40) | publish token for the Forgejo Cargo registry |
| `MINIO_*` | CI cache | optional cargo cache warm/save (no-op if unset) |

## Runners

- **Linux jobs** (lint, test, linux binaries): `ubuntu-latest` container on the Forgejo host.
- **Apple jobs** (iOS build/test, TestFlight, macOS binaries): the **`macos-m4`** runner —
  a native `act_runner` on the Mac mini with label `macos-m4:host` (host execution, since
  Xcode can't run in a container). It needs `xcodegen` + Rust + an iOS 26.5 simulator
  installed on the host.

## Versioning

Conventional Commits drive change history; **tags** drive releases. Keep the workspace
`version` and the `v*` tag in sync (a mismatch should fail `release-crates.yml`, per #40).
The iOS `MARKETING_VERSION` is bumped in `project.yml`; the build number is generated per
run, so re-running a tag is always accepted by TestFlight.
