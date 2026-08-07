# Operating the harness — what *you* need to do

Most of the roadmap is code I can write and test on this machine. A handful of steps
need **you**, because they involve a GUI (Xcode), a paid account (Apple), physical
hosts (Tailscale, a relay VPS), or a live credential I should never hold. This is the
consolidated list, ordered roughly by when you'll hit it. Each item is cross-linked to
its Forgejo issue.

Legend: 🟢 optional / nice-to-have · 🟡 needed for that milestone · 🔴 hard blocker.

---

## 1. Run the daemon today (M1/M2 — works now)

Zero credentials needed — the default config uses the deterministic **mock** provider.

```bash
git clone http://100.113.110.34:3001/Muk/harness.git && cd harness
cargo run -p harnessd -- serve                 # boots on 127.0.0.1:8787 with the mock provider
# in another terminal:
cargo run -p harness-tui                        # connect, create a session, chat
# drive a gated tool call end-to-end (approve with `y`):
cargo run -p harness-tui -- --script '/tool fs.write {"path":"hello.txt","content":"hi"}'
```

### 🟡 Use a real model (Anthropic)
Set an API key in the environment the daemon runs in, and point a provider at it.
```bash
export ANTHROPIC_API_KEY=sk-ant-...
```
Then in `harnessd.toml` (see `harnessd --help` for its path, or pass `--config`):
```toml
[[providers]]
id = "anthropic"
kind = "anthropic"
model = "claude-opus-4-8"
api_key_env = "ANTHROPIC_API_KEY"

[roles]
main = "anthropic"
fast = "anthropic"
```
> The `api_key_env` indirection is the M1 stopgap. The real secret store (Keychain /
> age) lands in **[#7](http://100.113.110.34:3001/Muk/harness/issues/7)** so keys never
> sit in your shell profile.

---

## 2. Networking for remote clients (M4)

- 🟡 **Tailscale** on the daemon host *and* each client (phone/laptop). Install from
  tailscale.com, sign in on each device, confirm they share a tailnet
  (`tailscale status`). The daemon will bind the Tailscale interface (or loopback);
  never a public bind. Relevant to
  **[#7](http://100.113.110.34:3001/Muk/harness/issues/7)**.
- 🟢 Tailscale ACLs to restrict which devices can reach the daemon port (recommended,
  not required).
- 🟡 On Linux hosts without a system keyring, you'll set an **age passphrase** the
  daemon prompts for at startup (part of #7).

---

## 3. Subscription-backed model, optional (M3)

- 🟢 To use the **delegated Claude Code backend**
  ([#4](http://100.113.110.34:3001/Muk/harness/issues/4)): install the official `claude`
  CLI on the daemon host and log in as yourself. The daemon subprocess-drives it; it is
  disabled by default behind a kill-switch flag. Re-check Anthropic's ToS before relying
  on it (see the policy note in `docs/DESIGN.md` §3.2).
- 🟢 For local models ([#3](http://100.113.110.34:3001/Muk/harness/issues/3)): run
  Ollama somewhere on the tailnet and point an `openai_compatible` provider at its
  `base_url`. Free `fast`-role summaries/titles.

---

## 4. iOS app (M5) — the biggest set of human-only steps

The Swift sources and the protocol-parity test already exist under `ios/`, but there is
**no Xcode project yet**, and iOS cannot be built from Linux/containers.

- 🔴 **Create the Xcode project**
  ([#9](http://100.113.110.34:3001/Muk/harness/issues/9)). On your Mac, Xcode 26:
  1. New Project → App, name **HarnessApp**, SwiftUI, Swift 6 language mode.
  2. Add the existing `ios/HarnessApp/**` files; add a test target **HarnessAppTests**
     with `FixtureTests.swift`; add `proto-fixtures/` as a folder reference so the
     parity test can read the goldens.
  3. Verify locally:
     `xcodebuild -scheme HarnessApp -destination 'generic/platform=iOS Simulator' build test`.
  4. Tell me it builds and I'll enable the `ios` job (already written) in
     `.forgejo/workflows/ci.yml` so `macos-m4` runs it on every push.

  *I can edit the Swift sources and the CI job for you, but generating a valid
  `.xcodeproj` is GUI/macOS-only.*

- 🔴 **Apple Developer Program** membership (~$99/yr)
  ([#10](http://100.113.110.34:3001/Muk/harness/issues/10)). Required for **both** push
  notifications and TestFlight distribution.

- 🔴 **APNs Auth Key** for push
  ([#10](http://100.113.110.34:3001/Muk/harness/issues/10)): in the Apple Developer
  portal create a **Key (.p8)** with APNs enabled; note the **Key ID** and **Team ID**.
  These go into the `harness-relay` secrets — I wire the ES256 signing, you provide the
  key material (never paste it into a chat; put it directly in the relay host's secret
  store).

- 🟡 **Relay host**: a small always-on box (Fly.io / VPS / spare Mac Mini) to run the
  content-free `harness-relay`. Stateless, tiny.

- 🟡 **TestFlight**: register a bundle id and create an external test group for your
  friends.

---

## 5. Packaging & distribution (M4)

- 🟡 **macOS binary signing/notarization**
  ([#8](http://100.113.110.34:3001/Muk/harness/issues/8)) needs an Apple **Developer ID**
  certificate. Until then, `install.sh` works but macOS users must right-click → Open the
  first time. (This is the same Apple account as the iOS steps.)
- 🟢 The release workflow already cross-compiles Linux/macOS binaries; signing is the
  only human piece.

---

## 6. CI secrets (already done, for reference)

Your Minio cache secrets (`MINIO_ENDPOINT` / `MINIO_ACCESS_KEY` / `MINIO_SECRET_KEY`)
are inherited at the user/org level, so this repo's CI already uses the warm cache. If
you ever rotate them, set them again per the `cache-action` README. No action needed
now.

---

## Quick "who does what" summary

| Step | Milestone | Who | Blocker? |
|---|---|---|---|
| Run daemon + TUI (mock) | M1/M2 | anyone | — works now |
| Anthropic/OpenAI API key | M1/M3 | you (paste a key) | 🟡 |
| Tailscale on all devices | M4 | you | 🟡 |
| `claude` CLI / Ollama host | M3 | you | 🟢 |
| **Xcode project for iOS** | M5 | **you (Mac, GUI)** | 🔴 |
| **Apple Developer account** | M5 | **you ($99/yr)** | 🔴 |
| **APNs .p8 key** | M5 | **you** | 🔴 |
| Relay host | M5 | you | 🟡 |
| macOS code-signing cert | M4 | you (Apple ID) | 🟡 |

Everything not in **bold 🔴** I can build and verify from here. The bold items are the
true external dependencies — mostly Apple's walled garden and physical hosts.
