# Distribution — how the harness ships

Two release channels, one rule: **tags release, pushes/PRs only build & test.**

Nothing is published by opening a PR or pushing to a branch. Those events run **CI**
(`.forgejo/workflows/ci.yml`): fmt, clippy, `cargo test`, the proto fixture contract, the
e2e smoke, and the iOS build+test on the `macos-m4` runner. A release happens **only when
a version tag is pushed** — and the tag *prefix* selects the channel.

## Trigger model

| You do… | What runs | Result |
|---|---|---|
| Open a PR | `ci.yml` (lint · test · ios) | Green check. **No publish.** |
| Merge / push to `develop` | `ci.yml` + `release-crates-internal.yml` | build/test + **crates → your Forgejo registry** |
| `git tag vX.Y.Z && git push origin vX.Y.Z` | `release.yml` + `release-crates-io.yml` | Rust **binaries** + **crates → crates.io** |
| `git tag ios-vX.Y.Z && git push origin ios-vX.Y.Z` | `release-ios.yml` | iOS build uploaded to **TestFlight** |

Two crate registries by design: the **internal** Forgejo registry gets every merge to
`develop` (continuous), and **crates.io** gets the curated public release on a `v*` tag.
Binaries + TestFlight are tag-only.

---

## Channel 1 — Rust (`v*` tags)

Two artifacts come from one `vX.Y.Z` tag:

### a) Prebuilt binaries — `release.yml` ✅ implemented
Cross-compiles **`harnessd`** and **`harness-tui`** and attaches them to the release:

- **Linux** (`ubuntu-latest` container): `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`
- **macOS** (`macos-m4`): `aarch64-apple-darwin`, `x86_64-apple-darwin`

Each target is packaged as `harness-<target>.tar.gz` (both binaries inside). macOS
code-signing/notarization of these CLI binaries is a later milestone (design doc §9).

### b) Published crates — two registries (#40)
The 5 workspace crates publish to **both** your private Forgejo registry and public
crates.io, on different triggers. They are published as **`harnessd-*`** (crates.io names
are a global namespace and `harness-core` was taken); the *libraries* keep their
`harness_proto` / `harness_core` import names (via `[lib] name` + a `package` alias), and
the *binaries* keep their `harnessd` / `harness-tui` / `harness-relay` command names.

| Crate (published name) | kind | import / command |
|---|---|---|
| `harnessd-proto` | lib | `use harness_proto` |
| `harnessd-core` | lib | `use harness_core` |
| `harnessd` | bin | `harnessd` |
| `harnessd-tui` | bin | `harness-tui` |
| `harnessd-relay` | bin | `harness-relay` |

- **`release-crates-internal.yml`** — on **merge to `develop`** → publishes to the Forgejo
  registry (`--registry harness`). Idempotent (a new version lands only when the workspace
  `[package] version` is bumped). The inter-crate deps are pinned to the `harness` registry
  at publish time so the Forgejo crates are self-contained. Secret: `CARGO_REGISTRIES_HARNESS_TOKEN`.
- **`release-crates-io.yml`** — on a **`v*` tag** → publishes to crates.io in dependency
  order (`proto → core → daemon/tui/relay`), waiting for each library to index before the
  crate that needs it. Verifies the tag matches the workspace version. Secret: `CRATES_IO_TOKEN`.

Both are inert until their token secret exists (they log a notice and exit 0).

**How consumers get it** (they never fetch crates one by one — cargo resolves the graph):
- Run the tools: `cargo install harnessd` (or `harnessd-tui`) → cargo pulls every dep and
  builds the binary. From the private registry: add `--registry harness`.
- Use the libraries: `cargo add harnessd-core` → pulls `harnessd-proto` transitively.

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
| `CARGO_REGISTRIES_HARNESS_TOKEN` | internal crates | Forgejo token, `write:package` scope |
| `CRATES_IO_TOKEN` | crates.io | crates.io API token (Account → API Tokens) |
| `MINIO_*` | CI cache | optional cargo cache warm/save (no-op if unset) |

## Runners

- **Linux jobs** (lint, test, linux binaries): `ubuntu-latest` container on the Forgejo host.
- **Apple jobs** (iOS build/test, TestFlight, macOS binaries): the **`macos-m4`** runner —
  a native `act_runner` on the Mac mini with label `macos-m4:host` (host execution, since
  Xcode can't run in a container). It needs `xcodegen` + Rust + an iOS 26.5 simulator
  installed on the host.

## Release runbook — do this every time

The **workspace version drives everything**. To ship version `X.Y.Z`:

```bash
# 1. Bump the version (one place — all crates inherit it)
#    root Cargo.toml  →  [workspace.package]  version = "X.Y.Z"
#    (iOS too, if releasing the app: ios/HarnessApp/project.yml  MARKETING_VERSION)

# 2. PR → merge to develop
#    → release-crates-internal.yml publishes all 5 crates to the Forgejo registry @ X.Y.Z
#    → promote.yml auto-opens a "develop → main" PR (or reuses the open one)

# 3. Merge the auto-opened "develop → main" PR (main = the released state)
#    (just click Merge in the UI — no local git needed)

# 4. Tag → crates.io + binaries
git tag vX.Y.Z && git push origin vX.Y.Z
#    → release-crates-io.yml   publishes the 5 crates to crates.io @ X.Y.Z
#    → release.yml             attaches Linux + macOS binaries to the release

# 5. (iOS) Tag → TestFlight
git tag ios-vX.Y.Z && git push origin ios-vX.Y.Z
#    → release-ios.yml uploads a build to TestFlight
```

Rules that keep it consistent:

- **The `v*` tag must equal the workspace `version`** — `release-crates-io.yml` checks this
  and fails loudly on a mismatch. So bump-then-tag, never tag a stale version.
- **Internal registry is idempotent** — re-merging the same version is a no-op; a new
  version only lands when you bump. Publish order (`proto → core → daemon/tui/relay`) and
  index waits are handled for you (both registries).
- **crates.io is permanent** — versions can only be *yanked*, never deleted. All 5 crates
  publish at the *same* version, so never partially bump.
- **iOS build number** is generated per run (`date +%s`), so re-running an `ios-v*` tag is
  always accepted by TestFlight; only `MARKETING_VERSION` is human-set.

### Consuming a release
- Binaries: `cargo install harnessd` (or `harnessd-tui`). From the private registry add
  `--registry harness`.
- Library: `cargo add harnessd-core` (pulls `harnessd-proto` transitively).

### Secrets that gate publishing (already set)
`CARGO_REGISTRIES_HARNESS_TOKEN` (Forgejo, internal) · `CRATES_IO_TOKEN` (crates.io) ·
the four `APP_STORE_CONNECT_*` / `APPLE_TEAM_ID` (TestFlight). Any missing → that workflow
logs a notice and exits 0 (never blocks).
