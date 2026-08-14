# harness

A self-hosted, per-user **agentic harness**. You run one daemon (`harnessd`) on an
always-on machine you own; two thin clients — a Rust **TUI** and a Swift **iOS app** —
connect to it over Tailscale to drive agents, watch them work, and approve the actions
that touch the outside world. Think Home Assistant, but the "home" is your agents:
**one daemon = one user, zero credential custody by anyone else.**

> Status: **M0 + M1 complete and tested** — the daemon streams a real agent loop over a
> versioned protocol; the TUI is a working client; the iOS app and the tool/approval
> and preset machinery are scaffolded against the same contract. See
> [Milestones](#milestones) and [docs/DESIGN.md](docs/DESIGN.md).

---

## Why

- **You hold your own keys.** Every API key, OAuth grant, and session lives only on
  your machine. The one thing anyone hosts centrally is a *content-free* push relay.
- **Provider-pluggable.** API keys, local models, and (later) official vendor CLIs all
  sit behind one trait, each independently disable-able.
- **Human-in-the-loop by design.** Side-effectful tool calls gate on approval,
  deliverable to your phone. Safety is *structural* — an agent without a "send" tool
  cannot send, no matter what a prompt-injected email tells it to do.
- **A friend can install it in 15 minutes** given Tailscale.

---

## Architecture at a glance

```
 Rust TUI  ─┐                          ┌─ LLM backends (API / local / CLI)
 iOS app   ─┼─ WS + REST over Tailscale ─┤
 (future)  ─┘        (device token)     ├─ MCP servers (Gmail, GitHub, shell…)  [M2]
                        │               └─ APNs push relay (the only hosted piece)
             ┌──────────┴───────────┐
             │      harnessd        │  API server (axum WS+REST) · agent runtime
             │  (this repo, Rust)   │  · provider layer · SQLite event log
             └──────────────────────┘
```

The **session event log** is the core abstraction: every session is an append-only,
sequenced list of events in SQLite, and the WebSocket stream *is* that log. That single
decision gives multi-client attach, resume-after-disconnect, an audit trail, and a
debugging story for free. Full rationale in [docs/DESIGN.md](docs/DESIGN.md) §5.2 and
[ADR-0001](docs/adr/0001-event-log-as-protocol.md).

---

## Repository layout

```
harness/
├── crates/
│   ├── harness-proto/   # wire protocol types (serde) + golden-fixture contract tests
│   ├── harness-core/    # provider layer, SQLite event log, agent runtime
│   ├── harnessd/        # the daemon: axum WS+REST server + CLI (serve/init/doctor/pair)
│   ├── harness-tui/     # ratatui client (+ headless --script integration mode)
│   └── harness-relay/   # stateless, content-free APNs push relay (the only hosted bit)
├── ios/HarnessApp/      # SwiftUI thin client (developed natively on the Mac)
├── proto-fixtures/      # golden JSON for every protocol type, both directions
├── presets/             # the four launch preset manifests (TOML)
├── docs/                # DESIGN.md + ADRs
├── scripts/             # install.sh, e2e-smoke.sh
├── .devcontainer/       # Rust dev container (iOS is not containerizable)
└── .forgejo/workflows/  # CI (Linux Rust + macOS iOS) and release
```

Each crate has its own README; start with [crates/harness-proto](crates/harness-proto/README.md)
if you want to understand the protocol first (recommended).

---

## Quick start (zero credentials)

The daemon ships a deterministic **`mock`** provider so you can drive the entire stack
with no API key and no network.

```bash
# 1. Build
cargo build

# 2. Run the daemon (writes a starter config on first run)
cargo run --bin harnessd -- init
cargo run --bin harnessd -- serve      # listens on 127.0.0.1:8787

# 3a. In another terminal — the interactive TUI
cargo run --bin harness-tui

# 3b. …or drive one turn headlessly (this is also the CI integration test)
cargo run --bin harness-tui -- --script "hello there"
```

`--script` connects, creates a session, sends one message, and prints the event stream
until the turn goes idle — a full end-to-end exercise of daemon + protocol + runtime.

## Using the TUI

Launch it with the daemon running: `cargo run --bin harness-tui` (add
`--url http://<host>:8787` for a remote daemon, `--token <device-token>` if pairing is
enabled). On first launch against an empty daemon it **auto-creates a session** and puts
your cursor in the message box, so you can just start typing.

Layout: a session list (left), the live transcript (center), an approval card overlay
when the agent wants to run a side-effectful tool, and a status/usage bar.

| Key | Action |
|---|---|
| type + **Enter** | send your message to the active session |
| **Ctrl-N** | create a new session (and open it) |
| **Ctrl-P** | open the **Providers / settings** screen (add a provider, enter an API key, switch model) |
| **↑ / ↓** | move the session selection |
| **Tab** | toggle focus between the session list and the message box |
| **Enter** (on the list / no active session) | open the selected session |
| **y** / **n** | approve / deny a pending tool call |
| **a** | approve **and** "always allow" this tool on this scope (progressive trust) |
| **p** / **x** | approve / deny a proposed **plan** (batch approval) |
| **Ctrl-C** or **Esc** | quit |

The status bar always shows the active session's **provider/model** and an `^P providers`
hint.

### Connecting a model from the TUI (no config editing)

Press **Ctrl-P** for the providers screen — this is the easy path to auth in:

1. **`n`** → pick a provider from the list:
   - *Claude subscription (Claude Code CLI)* / *ChatGPT subscription (Codex CLI)* — uses
     your existing CLI login; **no key stored**. (Install + `claude` / `codex` login first.)
   - *Anthropic / OpenAI / OpenRouter (API key)* — you'll be prompted to paste a key.
   - *Ollama (local, no key)*.
2. If it needs a key, paste it (input is masked) and press **Enter**.
3. The provider is saved and a **new session opens using it** immediately — start typing.

Keys are stored server-side in a `0600` `auth.json` (never echoed back, never in the
event log); added providers persist across restarts. `↑/↓` + **Enter** in the list also
switches an existing provider. This is equivalent to the config edit below, just in-app.

**Try the agent loop end-to-end (no API key needed).** With the `mock` provider, type a
message to see a streamed reply. To exercise the **tool approval gate**, send the
deterministic hook:

```
/tool fs.write {"path":"hello.txt","content":"hi"}
```

You'll see a tool card → press **y** (or **a** to always-allow) → the file is written to
the daemon's workspace dir. `/plan hello.txt` demonstrates plan (batch) approval — press
**p** to approve. With a real model (below), just ask in plain language
("write a file called notes.md with today's date") and the same gate applies.

> Nothing happening on launch? Make sure `harnessd serve` is running and reachable at
> `--url` (default `http://127.0.0.1:8787`); check `harnessd doctor` and
> `curl http://127.0.0.1:8787/v1/health`.

### Use a real model (Anthropic)

Edit the config `harnessd init` wrote (path from `harnessd doctor`), set
`enabled = true` on the `anthropic` provider and `roles.main = "anthropic"`, then:

```bash
export ANTHROPIC_API_KEY=sk-ant-...
cargo run --bin harnessd -- serve
```

Secrets are read from the named env var and never written to the config or the event
log. (Keyring / age-file storage is a later milestone; see [docs/DESIGN.md](docs/DESIGN.md) §8.)

### Connecting services (MCP)

External services become gated tools via [MCP](https://modelcontextprotocol.io). Add a
stdio server under `[[services]]`; its tools appear namespaced (`<id>.<tool>`) and are
subject to the same allowlist-first policy + approval gate as the built-ins:

```toml
[[services]]
id = "github"                       # tools show up as github.*
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
# enabled = true
```

On `harnessd serve` the daemon connects each server, lists its tools, and (using the
server's `readOnlyHint`/`destructiveHint` annotations) seeds a conservative approval
class — reads auto, writes/destructive gated. A server that fails to connect is logged
and skipped, never blocking startup. Preset requirements (e.g. repo-assistant's
`github`) light up automatically once the matching server is connected.

### Which providers / subscriptions work?

**Today (API keys — pay-per-token):**

| Provider | `kind` | Notes |
|---|---|---|
| Anthropic | `anthropic` | native Messages API, streaming + tools |
| OpenAI / OpenRouter / Groq / **Ollama** | `openai_compatible` | one adapter, selected by `base_url`; Ollama is free & local (no key) |
| Mock | `mock` | zero-key, deterministic — for trying the stack |

Point a provider at OpenRouter (`base_url = "https://openrouter.ai/api/v1"`) to reach
most models with one key, or at a local Ollama (`base_url = "http://localhost:11434/v1"`)
for a free `fast` role.

**Consumer subscriptions via the official CLI (Claude Pro/Max, ChatGPT Plus):**

| Backend | `kind` | Uses |
|---|---|---|
| Claude Code CLI | `claude_cli` | your **Claude Pro/Max** login |
| OpenAI Codex CLI | `codex_cli` | your **ChatGPT** login |

These are the sanctioned subscription path (design doc §3.2, family B): the daemon
**subprocesses the vendor's official CLI on your own machine**. Auth is inherited from
that CLI — **the harness never sees or stores your subscription token**; you log in once
with the vendor's own tool and the daemon orchestrates it.

```toml
[roles]
main = "claude-sub"

[[providers]]
id = "claude-sub"
kind = "claude_cli"        # or "codex_cli"
model = "claude-opus-4-8"  # passed to the CLI as --model
# command = "claude"       # optional: override the binary / full path
```

Setup:
```bash
npm i -g @anthropic-ai/claude-code   # or install Codex
claude                                # log in once (uses your subscription)
harnessd doctor                       # confirms the CLI is on PATH
harnessd serve
```

> **Making the subscription actually run tools:** toggle **auto-approve** (Ctrl-A in the
> TUI) on a `claude_cli`/`codex_cli` session — the daemon then invokes the CLI with
> `--dangerously-skip-permissions` (Codex: `--dangerously-bypass-approvals-and-sandbox`)
> so it runs its own tools without an interactive prompt (which our non-interactive call
> can't answer). With auto-approve off, the CLI uses its default safe permissions and
> will decline tools it can't get approval for. (`extra_args` still lets you tune this.)
>
> **Delegated-mode caveat (important):** in `claude_cli` / `codex_cli` mode the CLI runs
> **its own** tools under its own permission system — the harness's approval cards do
> **not** gate them, and because the harness invokes the CLI non-interactively the CLI
> can't surface its own permission prompt, so a command may just not run. To let it
> execute autonomously add e.g.
> `extra_args = ["--permission-mode", "acceptEdits"]` (or, at your own risk,
> `["--dangerously-skip-permissions"]`) to the provider. **To see the harness's own
> approval cards + the tool/command debugging view, use a native provider** (Anthropic
> API key, an OpenAI-compatible endpoint, or the `mock` provider's `/tool` hook) — those
> route tool calls through the harness gate. Bridging the CLI's permission prompts into
> the gate is [issue #4](http://100.113.110.34:3001/Muk/harness/issues/4).
>
> Policy notes: vendor terms prohibit third-party apps from using consumer OAuth tokens
> directly or offering their login — which is exactly why this route only ever spawns the
> *official* CLI you already run. Each CLI backend has a config kill-switch
> (`enabled = false`); re-check vendor terms before relying on it. In this delegated mode
> the CLI brings **its own** tools and runs under your account; bridging its permission
> prompts into the harness's approval gate is the deeper follow-up tracked in
> [issue #4](http://100.113.110.34:3001/Muk/harness/issues/4).
>
> **Cursor** exposes no API/CLI for its subscription, so it can't be a backend.

---

## Development

```bash
cargo fmt --all                                   # format
cargo clippy --workspace --all-targets -- -D warnings   # lint (CI gate)
cargo test --workspace                            # unit + protocol contract tests
bash scripts/e2e-smoke.sh                         # daemon + TUI end-to-end
```

The **protocol-first rule**: any client-visible change starts in `harness-proto` and its
fixtures. Changing the protocol means changing a fixture, which fails both the Rust and
the Swift test suites until both sides are updated — that's what lets independent work
on the daemon and the iOS app proceed without drift. See [CLAUDE.md](CLAUDE.md).

The Rust crates build in the dev container (`.devcontainer/`). The iOS app **cannot** be
containerized (no iOS SDK on Linux) — develop it natively on the Mac; see
[ios/README.md](ios/README.md).

---

## CI/CD

CI runs on the self-hosted Forgejo Actions runners and warms builds from the Tailnet
Minio cache (see [`.forgejo/workflows/ci.yml`](.forgejo/workflows/ci.yml)):

- **`ubuntu-latest`** (Rust container): `fmt --check`, `clippy -D warnings`,
  `cargo test --workspace`, the protocol fixture contract test, and the e2e smoke
  script. Cargo registry/git and `sccache` are shared across runs via named volumes.
- **`macos-m4`**: builds the macOS daemon and (once an Xcode project exists) runs
  `xcodebuild … build test` for the iOS app; cargo registry is warmed inline from Minio.

The Minio cache secrets (`MINIO_ENDPOINT` / `MINIO_ACCESS_KEY` / `MINIO_SECRET_KEY`) are
forwarded per-job; missing secrets degrade every cache step to a no-op, never a failure.
Tag a `v*` release to trigger cross-compiled daemon/TUI artifacts
([`release.yml`](.forgejo/workflows/release.yml)).

> The `Muk/cache-action` composite action can't be `uses:`-referenced on this Forgejo's
> `act_runner` build, so the macOS job **vendors** the `mc` cache steps inline (the
> documented workaround). The Linux jobs use container registry volumes instead, which
> is faster still.

---

## Milestones

| | Milestone | State |
|---|---|---|
| **M0** | Workspace, CI, `harnessd` health + WS, proto + fixtures | ✅ done |
| **M1** | One provider, native chat loop, SQLite event log + replay, TUI chat | ✅ done |
| **M2** | Tool loop + allowlist-first policy + approval gates + rehearsal mode + confirmation cards (built-in fs/shell tools; Anthropic tool-use). MCP hub is the remaining M2.5 piece. | ✅ done (native tools); MCP next |
| M3 | OpenAI/OpenRouter/Ollama + delegated Claude Code backend; per-role routing; presets | scaffolded |
| M3 | OpenAI/OpenRouter/Ollama + delegated Claude Code backend; per-role routing; presets | scaffolded |
| M4 | Preset engine, guided connection + verification probes, progressive trust, pairing, installer | scaffolded |
| M5 | iOS: pairing, transcript, approvals UI, relay + APNs, health | scaffolded |
| M6 | Context folding, scheduling, sandboxing, Windows, web | future |

"Scaffolded" means the types, seams, and docs exist and compile — the in-source `M2:` /
`M3:` markers show exactly where each lands. The full plan is [docs/DESIGN.md](docs/DESIGN.md);
the live progress tracker is the [roadmap epic](http://100.113.110.34:3001/Muk/harness/issues/12).

**Setting it up / what needs you:** [docs/OPERATING.md](docs/OPERATING.md) lists every
step that requires the operator (API keys, Tailscale, the iOS Xcode project, an Apple
Developer account for push/TestFlight) versus what the build handles automatically.

---

## Security posture (summary)

Full threat model in [docs/DESIGN.md](docs/DESIGN.md) §8. The essentials:

- The daemon binds loopback/Tailscale only — **never** a public interface.
- Clients authenticate with a long-lived, revocable **device token** from pairing
  (permissive in M1 on the trusted tailnet; enforced in M4).
- **Prompt injection is the binding constraint on autonomy.** Defense is structural:
  allowlist-first tool policy per preset, least-privilege OAuth scopes, approval gates
  on all outbound/destructive actions, and rehearsal mode on first runs. Instructions
  found inside fetched content are never a basis for auto-executing anything.
- Secrets never appear in the event log — it stores references (`provider: anthropic`),
  not values.

---

## License

MIT — see [LICENSE](LICENSE).
