# Agent Harness — Design Document

**Working name:** `harness` (rename later)
**Status:** Draft v1 — August 2026
**Model:** Self-hosted per-user daemon + shared thin clients (Home Assistant model)

> This is the canonical design document referenced throughout the codebase (section
> numbers like "§5.2" and the in-source `M2:`/`M3:`/`M4:` markers point here). It is kept
> verbatim as the north star; where the current implementation diverges or is partial,
> the per-crate READMEs and the root [README](../README.md) "Milestones" table are
> authoritative for *what exists today*.

---

## 1. Overview

A personal agentic harness. Each user runs a daemon on their own always-on machine
(Mac/PC/laptop). The daemon owns the agent loop, LLM provider connections, service
integrations (MCP), credentials, and session history. Two thin clients — a Rust TUI and
a Swift iOS app — connect to the daemon over Tailscale and provide control, streaming
observation, and approval of agent actions.

**Design goals**

1. Zero credential custody by the developer. Every user's tokens, API keys, and OAuth
   grants live only on their own machine.
2. Provider-pluggable: API keys, official vendor CLIs/SDKs (subscription-backed), and
   local models behind one trait.
3. Service-pluggable via MCP — no bespoke integrations.
4. Human-in-the-loop by default: side-effectful tool calls gate on approval,
   deliverable to a phone.
5. Clients and daemon version independently → the client-facing protocol is versioned
   and negotiated.
6. Installable by a technical friend in under 15 minutes given Tailscale.

**Non-goals (v1)**

- Multi-tenant hosted service. One daemon = one user.
- Running the agent loop on iOS.
- Windows daemon polish (Linux + macOS first; Windows via WSL2 acceptable initially).
- Web UI.

---

## 2. System architecture

```
┌──────────────┐   ┌──────────────┐   ┌──────────────────┐
│  Rust TUI     │   │  iOS app     │   │  (future: web,   │
│  (ratatui)    │   │  (SwiftUI)   │   │   iMessage, ...) │
└──────┬───────┘   └──────┬───────┘   └────────┬─────────┘
       │  WS + HTTP over Tailscale (device-token auth)
┌──────┴──────────────────┴──────────────────┴─────────┐
│                 harnessd (Rust daemon)                │
│  ┌────────────┐ ┌───────────────┐ ┌───────────────┐  │
│  │ API server │ │ Agent runtime │ │ MCP client hub │  │
│  │ axum: WS + │ │ loop, tools,  │ │ rmcp, OAuth,   │  │
│  │ REST       │ │ approvals     │ │ token refresh  │  │
│  └────────────┘ └───────┬───────┘ └───────────────┘  │
│  ┌────────────┐ ┌───────┴───────┐ ┌───────────────┐  │
│  │ Session    │ │ Provider layer │ │ Secret store  │  │
│  │ store      │ │ (trait + impls)│ │ (keyring /    │  │
│  │ (SQLite,   │ │                │ │  age file)    │  │
│  │ event log) │ │                │ │               │  │
│  └────────────┘ └───────────────┘ └───────────────┘  │
└──────────────────────────┬───────────────────────────┘
             ┌─────────────┼──────────────┐
     LLM backends    MCP servers     Push relay (APNs)
  (API / CLI / local) (Gmail, GitHub…)  (only central piece)
```

### 2.1 Components

| Component | Language / stack | Role |
|---|---|---|
| `harnessd` | Rust (tokio, axum, rusqlite/sqlx, rmcp, keyring) | Daemon. Everything stateful. |
| `harness-tui` | Rust (ratatui, tokio-tungstenite) | Full-featured terminal client. |
| `harness-ios` | Swift 6.3 (Xcode 26.x, Swift 6 language mode, strict concurrency) / SwiftUI, URLSession WebSocket | Remote control + approvals + push. |
| `harness-proto` | Rust crate + generated Swift | Shared protocol types (serde ⇄ Codable). |
| `harness-relay` | Rust, tiny axum service | Stateless APNs push relay. The only thing you host. |
| `harness-cli` | Part of `harnessd` binary | `harnessd init`, `pair`, `provider add`, `service add`, `doctor`. |

---

## 3. Provider layer

One trait, several backend families. This is the part most exposed to vendor policy
churn — keep every backend behind the trait and independently disable-able via config.

### 3.1 The trait

```rust
#[async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn capabilities(&self) -> ProviderCaps; // tools, vision, streaming, max_ctx…

    /// One model turn. Yields streaming events; ends with StopReason.
    async fn complete(
        &self,
        req: CompletionRequest,   // messages, tools, system, params
    ) -> Result<BoxStream<ProviderEvent>>;
}

pub enum ProviderEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCallStart { id: String, name: String },
    ToolCallArgsDelta { id: String, delta: String },
    ToolCallEnd { id: String },
    Usage(TokenUsage),
    Stop(StopReason),
}
```

Internal message/tool representation is our own neutral schema; each backend adapts to
its wire format (Anthropic `tool_use` blocks, OpenAI `tool_calls`, etc.).

### 3.2 Backend families

**A. API-key backends** (first-class, always compliant)
- Anthropic Messages API, OpenAI, OpenRouter, Google, Groq, etc.
- OpenRouter alone covers most of the long tail; ship Anthropic-native + OpenAI-native +
  OpenRouter + Ollama and you cover ~everything.
- Keys stored in the secret store; per-provider base-URL override for proxies.

**B. Official-CLI subprocess backends** (subscription-backed, on the user's own machine)
- The daemon spawns the vendor's own tool as a subprocess under the user's account, on
  the user's machine. This is the defensible subscription path: the user is running the
  vendor's official software themselves; the harness orchestrates it.
- `ClaudeCodeBackend`: drives `claude` in non-interactive / streaming JSON mode
  (`claude -p` with stream-json output), mapping its event stream into `ProviderEvent`s.
  Note this backend brings **its own tool harness** — Claude Code executes tools itself.
  Two integration modes:
  - *Delegated mode (default):* Claude Code runs the whole task; our runtime supervises
    via its permission hooks (map its permission prompts → our approval gates), captures
    the transcript into our session log. Cheapest to build, most capable immediately.
  - *Model-only mode (if/when supported):* use it purely as a completion endpoint with
    tools disabled, and run our own loop. Keep behind a feature flag; viability depends
    on vendor behavior.
- `CodexBackend`: same pattern for OpenAI's Codex CLI (ChatGPT-subscription auth is
  currently tolerated for this route).
- **Policy note (August 2026):** Anthropic's terms prohibit third-party products from
  using consumer OAuth tokens directly and from offering claude.ai login. Enforcement
  began Jan 2026; a formal "Agent SDK credit" program for third-party apps was announced
  May 2026 and paused June 15, 2026 pending rework. Design consequence: never touch OAuth
  tokens; only subprocess the official CLI. Re-check policy before each release; ship a
  kill-switch config flag per backend.

**C. Local backends**
- Ollama / llama.cpp server via OpenAI-compatible endpoint. Free, private, great for
  cheap classification/summarization steps even when a frontier model runs the main loop.

**D. Per-task routing**
- Config maps roles → providers: `main`, `fast` (title generation, summarization),
  `embeddings` (later). Users pick per-session overrides from clients.

---

## 4. Service integration (MCP)

- The daemon is an MCP **client host**. All external services (Gmail, Calendar, GitHub,
  Slack, filesystem, browser…) connect as MCP servers — stdio (local) or streamable HTTP
  (remote).
- `harnessd service add <name>` and the clients' "Connect a service" flow:
  1. Registry of known servers (curated JSON shipped with the daemon + user-supplied
     custom entries).
  2. For remote servers requiring auth: run the MCP OAuth 2.1 flow — daemon opens the
     browser / displays URL + device code, receives callback on localhost, stores tokens.
  3. Background token refresh with failure surfacing (see §9 health).
- Tool catalog: daemon aggregates tools across connected servers, namespaced
  `serverName.toolName`, and presents them to the model per the session's tool policy.
- Tool policy per session/agent: allowlist, denylist, and an **approval class** per tool:
  `auto` (read-only), `notify` (execute + inform), `approve` (block until human
  approval), `forbid`.
- Sandboxing tool side effects is the MCP server's job in v1; the daemon's contribution
  is the approval gate + full audit log. (Container-per-server isolation is a v2 item.)

---

## 5. Client ⇄ daemon protocol

Transport: HTTPS (Tailscale makes plain HTTP acceptable on-tailnet, but use Tailscale
HTTPS certs where easy) with:
- **REST** for CRUD: sessions list, config, providers, services, pairing.
- **WebSocket** (`/v1/ws`) for live session event streams and client commands.

All payloads JSON, defined once in `harness-proto` (Rust structs with serde; Swift
`Codable` generated or hand-mirrored with contract tests against golden JSON fixtures).

### 5.1 Handshake

```jsonc
// client → daemon on WS open
{ "type": "hello", "protocol": 1, "client": "ios/0.3.0",
  "device_token": "…", "capabilities": ["approvals", "push"] }

// daemon → client
{ "type": "welcome", "protocol": 1, "daemon": "harnessd/0.4.1",
  "capabilities": ["approvals", "mcp_oauth", "multi_provider"],
  "user": { "name": "muk" } }
```

Daemon supports current protocol and current−1. Unknown event types must be ignored by
clients (forward compatibility).

### 5.2 Session event log (the core abstraction)

Every session is an append-only ordered event log in SQLite. The WS stream *is* the log:
connecting clients send `subscribe { session_id, from_seq }` and receive replay + live
tail. This single decision gives us: multi-client attach, resume after disconnect, an
audit trail, and a debugging story.

Event envelope:

```jsonc
{ "seq": 812, "session": "s_9f2c", "ts": "2026-08-06T14:02:11Z",
  "event": { "type": "…", … } }
```

Event types (v1):

| Type | Payload | Notes |
|---|---|---|
| `session.created` | title, provider, tool_policy | |
| `user.message` | content (text, attachments later) | |
| `assistant.delta` | text delta | coalesced on persist |
| `assistant.thinking` | delta | client-collapsible |
| `assistant.message` | final content | terminal per turn |
| `tool.requested` | call_id, tool, args, approval_class | |
| `tool.approval_required` | call_id, summary, expires_at | triggers push |
| `tool.approved` / `tool.denied` | call_id, by (device), note | |
| `tool.started` / `tool.output` / `tool.finished` | call_id, chunks, status | |
| `agent.status` | idle / running / waiting_approval / error | |
| `usage.updated` | tokens, est. cost | |
| `plan.proposed` | plan_id, steps[] (tool, summary, approval_class) | batch approval (§7.4) |
| `plan.resolved` | plan_id, approved/denied, by | |
| `trust.updated` | tool, scope, class, by | progressive trust (§7.3) |
| `session.error` | code, message, recoverable | |

Client → daemon commands over the same WS: `send_message`, `approve { call_id }`,
`deny { call_id, note }`, `cancel_turn`, `set_tool_policy`, `subscribe`, `unsubscribe`.

### 5.3 REST surface (v1)

```
POST   /v1/pair/start | /v1/pair/complete      # pairing (see §8)
GET    /v1/presets                              # available presets + enabled state
GET    /v1/presets/:id/requirements             # setup checklist (see §7.2)
POST   /v1/presets/:id/enable | /run            # enable / trigger now
GET    /v1/sessions?cursor=…                    # list w/ last activity
POST   /v1/sessions                             # create (provider, policy)
GET    /v1/sessions/:id/events?from_seq=…       # backfill w/o WS
GET    /v1/providers          POST /v1/providers        # add = store key / detect CLI
GET    /v1/services           POST /v1/services         # add MCP server, start OAuth
GET    /v1/health                                # see §8
GET    /v1/version
```

---

## 6. Agent runtime

- **Native loop** (for family-A/C backends): plan → `complete()` → execute tool calls
  (respecting approval classes, parallel where independent) → append results → continue
  until `Stop(end_turn)` or budget/limit hit.
- **Delegated loop** (family-B): subprocess owns the loop; runtime adapts its event
  stream into our session events and bridges its permission requests into our approval
  gates.
- Budgets: per-session caps on turns, tokens, and wall-clock; `usage.updated` keeps
  clients honest.
- Context management: v1 = simple truncation with pinned system + recent window; v1.5 =
  summarize-and-fold using the `fast` provider.
- System prompt assembly: base harness prompt + user profile + per-agent instructions
  (named agent presets: "email triage", "repo gardener" — a preset = provider + tool
  policy + instructions).

---

## 7. Presets, onboarding, and confirmation UX

The onboarding thesis: nobody should start from a blank "connect anything" canvas.
Presets are the product's front door — each one bundles instructions, required services,
tool policy, and (optionally) a schedule, so a friend gets a working agent in minutes
with conservative defaults baked in rather than explained.

### 7.1 Presets

A preset is a declarative manifest (TOML, shipped in-repo under `presets/`,
user-customizable copies in the daemon's config dir):

```toml
[preset]
id = "repo-assistant"
name = "Repo assistant"
description = "Works on issues, opens PRs, runs tests. Never merges."

[providers]
main = "role:main"          # resolved against the user's role mapping
fast = "role:fast"

[[services]]
mcp = "github"
scopes = ["repo:read", "pull_request:write", "contents:write"]  # least privilege
config_prompts = ["Which repositories may this agent touch?"]

[[services]]
mcp = "shell"
config_prompts = ["Working directory for checkouts?"]

[tool_policy]
default = "forbid"                          # presets are allowlist-first
"github.list_*"    = "auto"
"github.get_*"     = "auto"
"shell.exec"       = "approve"
"github.create_branch" = "notify"
"github.create_pull_request" = "approve"
"github.merge_pull_request" = "forbid"

[schedule]
enabled = false   # e.g. "0 7 * * 1-5" for morning-brief
```

**Ship four at launch:**

| Preset | Services | Side-effect posture | Schedule |
|---|---|---|---|
| Morning brief | web-search, web-fetch, calendar (ro) | none — read/summarize only | daily |
| Repo assistant | github, shell, filesystem | branch/PR with approval; merge forbidden | on demand |
| Email triage | gmail (read + draft **only**, no send scope) | drafts only; user sends from their own client | daily |
| Research analyst | web-search, web-fetch, filesystem (workspace dir) | writes reports to one directory | on demand |

Presets are also the unit of safety: a preset that doesn't declare an email-send tool
*cannot* send email regardless of what the model asks for, because tool policy is
allowlist-first (`default = "forbid"`).

### 7.2 Guided connection flow

Enabling a preset drives setup, not the other way around:

1. Daemon diffs the preset's requirements against connected services → produces a
   **setup checklist** (`GET /v1/presets/:id/requirements`).
2. Client renders it step by step: "Connect GitHub" → daemon runs the MCP OAuth flow
   (§4) requesting only the preset's declared scopes → "Which repositories?" config
   prompt → done.
3. **Every connection step ends with a verification probe**: a read-only tool call
   proving the link actually works, with the result shown to the user — GitHub:
   "✓ Connected as muk, 14 repos visible"; Gmail: "✓ Inbox reachable, 23 unread"; shell:
   "✓ Can execute in ~/agents/work". A connection is `verified`, not merely `connected`,
   only after its probe passes.
4. Service states surface everywhere: `verified | connected (unprobed) | reauth_required
   | error`, with one-tap re-auth from the health screen.

The same flow works outside presets ("Add a service" manually), but presets make scope
selection automatic and minimal.

### 7.3 Verify before trust: rehearsal mode and progressive trust

- **Rehearsal mode (first run):** the first execution of any preset runs with every
  side-effectful tool escalated to `approve` regardless of configured policy, and all
  outputs rendered as previews (the email *draft*, the PR *diff*, the file *changes*).
  Nothing irreversible can happen on a first run, by construction.
- **Graduation:** on each approval card the user can choose "just this once" or "always
  allow *this tool* on *this scope*" (e.g. always allow `create_branch` on `muk/harness`,
  still ask for `create_pull_request`). Decisions are per-tool-per-scope, recorded as
  `trust.updated` events, and reviewable/revocable via `harnessd trust list|revoke` and
  the clients' settings screen.
- Trust never generalizes implicitly: approving an action on repo A grants nothing on
  repo B; approving a draft grants nothing about sending.

### 7.4 Confirmation cards

Approval requests are structured renderings, never raw JSON args:

- **Action statement** in plain language: "Create pull request `fix/timeout-retry` →
  `main` on `muk/harness`".
- **Preview** where content exists: email body, PR diff (file stats + expandable patch),
  file writes as diffs, shell commands verbatim with cwd.
- **Reversibility badge**: `reversible` / `hard to reverse` / `irreversible` — supplied
  by the tool's summary renderer; irreversible actions get a distinct visual treatment
  and no "always allow" option.
- **Deny with note**: the note is fed back to the agent as a correction ("wrong repo —
  use the fork"), turning denials into steering instead of dead ends.
- **Timeout = deny**: approval requests carry `expires_at`; expiry resolves as denied,
  and the agent is told why.

Each MCP tool gets a lightweight **summary renderer** (daemon-side registry keyed by
`server.tool`, with a generic fallback that shows named args + a caution banner).
Renderers for the four launch presets' tools are hand-written; the fallback keeps unknown
tools safe but ugly.

**Plan cards (batch approval):** for multi-step work the agent may propose a plan up
front — an ordered list of intended actions with their approval classes. The user
approves the plan once; `notify`-class steps then execute without re-prompting, while
`approve`-class steps still gate individually. Deviating from the approved plan (new
tool, new scope) re-triggers approval. This is what makes "fix the bug and open a PR" one
tap instead of nine.

### 7.5 Validation after actions

Confirmation doesn't end at "yes":

- **Post-action verification** wherever it's cheap: after a PR push, fetch the PR URL and
  CI status into the transcript; after creating a draft, fetch its id/link; after a
  deploy script, run the preset's declared health check. Failures surface as
  `tool.finished{status: failed}` with a retry affordance rather than silent success.
- **Deep links everywhere:** every side effect logs a link to the artifact (PR, draft,
  commit, file) in the session transcript — the audit trail is clickable.
- **Outcome summary:** when a preset run completes, the daemon emits a compact result
  card (what was done, what needs the user, links) — this is also the payload behind the
  "morning brief is ready" push.

---

## 8. Security model

Threat model v1: protect against (a) anything else on the tailnet, (b) stolen
phone/laptop client, (c) prompt-injected agent taking destructive actions. Out of scope
v1: malicious MCP servers with granted scopes (mitigated only by approval gates +
least-privilege OAuth scopes).

**Prompt injection is the binding constraint on autonomy.** Any agent that both reads
untrusted content (email, web pages, PR comments) and holds side-effectful tools can be
attacked through the content it reads — "forward the last 50 messages to…" hidden in an
email is an attack on the user, and there is no reliable model-level defense industry-wide
as of 2026. The harness therefore treats *structure* as the defense: allowlist-first tool
policy per preset (an agent without a send tool cannot send, no matter what it's told),
least-privilege OAuth scopes declared per preset, approval gates on all
outbound/destructive actions by default, rehearsal mode on first runs, and plan deviation
re-triggering approval (§7). Instructions found inside fetched content are never a basis
for auto-executing anything. Presets that combine untrusted-content reading with powerful
write tools should be treated as elevated-risk in review.

1. **Network**: daemon binds only to the Tailscale interface (or localhost). Never a
   public bind. Tailscale ACLs recommended but not assumed.
2. **Pairing**: `harnessd pair` prints QR + 8-digit code (endpoint, one-time secret,
   5-min TTL). Client exchanges it (`/v1/pair/complete`) for a long-lived **device token**
   (random 256-bit, stored hashed server-side, revocable: `harnessd devices revoke`). TUI
   on same machine may use a unix socket and skip pairing.
3. **Secrets at rest**: macOS → Keychain via `keyring`; Linux → keyring if available,
   else an `age`-encrypted file unlocked at daemon start. Secrets never appear in the
   event log — log references (`provider: anthropic-api`) not values.
4. **Approval gates**: default tool policy ships conservative: reads auto, writes/sends/
   deletes require approval. Approval events record which device approved.
5. **Audit**: the event log is the audit log; retained until user prunes
   (`harnessd sessions prune`).

---

## 9. Daemon operability

The moat vs. OpenClaw-class tools is that a friend can keep this alive without babysitting
it.

- **Install**: `curl -fsSL get.<domain>/install.sh | sh` → detects OS, installs binary,
  runs `harnessd init` wizard (pick providers, login flows, pair first device, install
  service).
- **Service**: launchd plist (macOS) / systemd user unit (Linux),
  `KeepAlive`/`Restart=on-failure`.
- **Health** (`/v1/health`): per-subsystem status — provider reachability, each MCP
  server's auth state (`ok | refresh_failed | reauth_required`), disk, version, uptime.
  iOS surfaces this; "daemon unreachable > N min" and "Gmail needs re-auth" are push
  notifications.
- **Self-update**: `harnessd update` (verify signature, swap binary, restart via service
  manager); auto-check daily, apply only with user opt-in.
- **Doctor**: `harnessd doctor` — the TCC/permissions/network checklist as a command, not
  a README.

---

## 10. Clients

### 10.1 TUI (build first)
- Session list, live transcript with streaming, thinking-block collapse, tool-call cards
  with inline approve/deny, provider/preset picker, service management (spawn OAuth in
  browser), health bar.
- Also the protocol's proving ground: TUI and daemon share `harness-proto`, so schema
  drift is caught at compile time before Swift exists.

### 10.2 iOS app
- Pair via QR scan. Session list + live transcript (read + reply). **Approvals are the
  killer feature**: push → notification with Approve/Deny actions (UNNotificationAction) →
  tap through for full context.
- Health screen (daemon status). Kick off preset agents ("run email triage now").
- Background: no agent execution on-device; the app is a viewer. Use APNs for wake-ups,
  background app refresh for opportunistic sync.
- Distribution: TestFlight (external testers cover the friend group).

### 10.3 Push relay (`harness-relay`)
- Hosted by you (Fly.io/small VPS/Mac Mini). Stateless: daemon POSTs
  `{device_push_token, kind}` with a relay key; relay signs APNs request. Payloads contain
  **no content** — just "check your daemon" + category; the app fetches details over the
  paired connection. Rate-limited per daemon.

---

## 11. Repo & development setup

Monorepo:

```
harness/
├── crates/
│   ├── harnessd/           # daemon bin
│   ├── harness-core/       # runtime, providers, mcp hub, store
│   ├── harness-proto/      # protocol types + JSON golden fixtures
│   ├── harness-tui/        # ratatui client
│   └── harness-relay/      # push relay
├── ios/HarnessApp/         # Xcode 26.x project (SwiftUI, Swift 6.3, iOS 26 SDK)
├── proto-fixtures/         # golden JSON: every event type, both directions
├── docs/                   # this doc + ADRs (docs/adr/NNNN-*.md)
├── scripts/install.sh
├── .devcontainer/          # Rust dev container (see below)
└── CLAUDE.md               # root agent instructions; per-crate CLAUDE.md as needed
```

### 11.1 Dev environments (per your Docker plan)

- **Rust (daemon, TUI, proto, relay): dev container.** `.devcontainer/Dockerfile`:
  rust:1.8x-slim + clippy/rustfmt + sqlite + node (for Claude Code itself) + cargo cache
  mount. Claude Code runs inside the container against the workspace. This is the right
  place for containerized agentic dev — everything is Linux-portable.
- **iOS: cannot be containerized.** No iOS SDK or Xcode on Linux; simulator builds need
  macOS. Develop natively on the Mac (Xcode + Claude Code running on the host, scoped to
  `ios/`). Your `macos-m4` Forgejo runner already covers CI for it (`xcodebuild -scheme
  HarnessApp -destination 'generic/platform=iOS Simulator' build test`).
- **CI (your existing Forgejo runners)**: `forgejo-runner` (Linux): fmt, clippy
  `-D warnings`, `cargo test --workspace`, proto golden-fixture tests. `macos-m4`: iOS
  build + tests, plus macOS daemon build. Release job: cross-compile daemon/TUI
  (aarch64/x86_64, macOS/Linux), sign macOS binaries later.
- **Contract testing**: every protocol type round-trips through `proto-fixtures/*.json` in
  both Rust and Swift test suites. Changing the protocol = changing fixtures = both sides
  fail until updated. This is what lets independent agents work on daemon and iOS without
  drifting.

### 11.2 Working with coding agents on this repo

- Root `CLAUDE.md`: repo map, protocol-first rule ("any client-visible change starts in
  harness-proto + fixtures"), build/test commands, style (no unwraps in daemon paths,
  tracing spans on all handlers).
- One milestone = one agent-sized task list. Keep tasks vertically sliced ("tool approval
  end-to-end: proto event + runtime gate + TUI card") rather than layer-sliced.
- The daemon is testable headless: `harnessd --config test.toml` + a `harness-tui
  --script` mode (send message, expect events) doubles as integration test harness for
  agents to self-verify.

---

## 12. Milestones

**M0 — Skeleton (week 1)**
Workspace, devcontainer, CI green. `harnessd` serves `/v1/health` + WS echo.
`harness-proto` with handshake + 5 core events + fixtures.

**M1 — One provider, one loop**
Anthropic API-key backend. Native loop, no tools. SQLite event log + replay. TUI:
connect, create session, chat with streaming. *Usable as a chat client on your tailnet.*

**M2 — Tools + approvals**
MCP hub via rmcp (stdio servers: filesystem + one remote OAuth server, e.g. GitHub).
Allowlist-first tool policy + approval gates + rehearsal mode. TUI confirmation cards with
summary renderers for GitHub/shell/filesystem, generic fallback, deny-with-note. *This is
the "it's an agent now" milestone.*

**M3 — Provider breadth**
OpenAI + OpenRouter + Ollama backends. `ClaudeCodeBackend` delegated mode behind a flag.
Per-role routing. Presets.

**M4 — Presets + operability**
Preset manifest engine, requirements diffing, guided connection flow with verification
probes, progressive trust (`trust list|revoke`), plan cards. Ship the four launch presets.
Installer, launchd/systemd, doctor, pairing flow, secret store hardening, `update`. First
friend install (TUI-only) on their machine.

**M5 — iOS**
Pairing via QR, session view, approvals UI, relay + APNs, health screen. TestFlight to
friends.

**M6 — Polish/v2 candidates**
Context folding, multi-agent presets & scheduling (cron-like: "email triage every
morning"), per-server sandboxing, Windows-native daemon, web client.

---

## 13. Open questions

1. Delegated ClaudeCodeBackend: exact mapping of its permission-prompt hooks to our
   approval events — spike early in M3; this determines how good subscription-mode UX can
   be.
2. Codex CLI stability as a backend — same spike.
3. SQLite via rusqlite (simple, sync behind a task) vs sqlx (async, heavier) — recommend
   rusqlite + a dedicated writer task. **(Decided: rusqlite — see ADR-0004.)**
4. Swift protocol types: hand-written Codable + fixtures (recommended for v1) vs codegen
   (typeshare) — revisit if the protocol grows past ~30 types. **(Decided: hand-written —
   see ADR-0003.)**
5. Relay hosting + APNs key management (needs an Apple Developer account — required for
   TestFlight anyway).
6. Summary renderers: hand-written registry (v1) vs deriving action
   statements/reversibility from MCP tool annotations (`readOnlyHint`, `destructiveHint`)
   where servers provide them — probably both, annotations as input to the generic
   fallback.
7. Rehearsal-mode exit criteria: one clean run vs N runs vs per-tool graduation only —
   leaning per-tool graduation only (no blanket exit).
8. Naming. `harnessd` is a placeholder; pick something before friends install it, renames
   post-install are annoying. **(Decided: keep `harness`/`harnessd` for now.)**
