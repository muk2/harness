# harness-core

The stateful heart of the system: the provider layer, the SQLite event log, and the agent
runtime. Everything that holds state or talks to an LLM lives here. `harnessd` is a thin
transport shell over this crate; the TUI and iOS clients never link it — they speak
[`harness-proto`](../harness-proto) over the wire.

## Where it sits

```
harnessd (axum WS/REST) ──► harness-core (this crate) ──► LLM backends
                             store · runtime · provider
```

No transport code lives here. The daemon owns the socket; this crate owns the truth.

## Key modules (`src/`)

- **`provider/`** — one neutral [`Provider`] trait plus a neutral message schema
  (`Message`, `Role`, `CompletionRequest`, `ProviderEvent`, `StopReason`, `ProviderCaps`).
  Backends adapt this schema to each vendor's wire format; the runtime only ever sees the
  neutral form. `provider::build(cfg)` constructs the right backend from a config entry and
  resolves the API key from the configured env var.
  - `provider/mock.rs` — a **deterministic** in-process backend. Streams a canned reply
    derived from the last user message, word by word, with zero credentials and zero
    network. Backbone of the runtime tests and the zero-key quick start.
  - `provider/anthropic.rs` — a **native streaming** Anthropic Messages API backend. POSTs
    `/v1/messages` with `"stream": true` and maps the SSE frames onto `ProviderEvent`s
    (text deltas, thinking deltas, usage, stop reason). Key comes from the user's own env
    var; nothing is stored.
- **`store.rs`** — [`Store`], the append-only event log in SQLite. `create_session`,
  `append_event` (assigns the next per-session `seq`), `events_since(session, from_seq)`
  (replay: `from_seq = 0` yields the whole log), and `list_sessions`.
- **`runtime.rs`** — [`Runtime`], the native chat loop. `handle_user_message` runs one turn
  to completion, streaming provider output into the log.
- **`config.rs`** — [`Config`] / `harnessd.toml`: providers (with per-provider `enabled`
  kill-switch), role→provider routing (`main`/`fast`), and a zero-config `demo_default()`
  (mock-only) so the daemon boots with no setup.
- **`error.rs`** — [`CoreError`], deliberately coarse; each variant maps to a stable
  `code()` the daemon surfaces on `session.error` events.

## The event log & the runtime

The runtime is **persist-then-broadcast**: every state change is written to the `Store` as
an `Event` *and then* sent on a `tokio::sync::broadcast` bus for live WebSocket subscribers.
Because the log is written first, a client that reconnects and replays sees exactly what a
live client saw — the log is authoritative, the broadcast is best-effort (broadcast errors
when there are no subscribers are ignored).

The M1 loop is `history → complete() → stream deltas → finalize`: it rebuilds the neutral
message history from the log, streams the provider, coalesces `AssistantDelta`s, and emits a
terminal `AssistantMessage`.

## Concurrency choice

The `Store` is a single `rusqlite::Connection` behind a `Mutex` (`Arc<Mutex<Connection>>`).
SQLite writes are in-process and fast, and each operation holds the lock only briefly. The
design doc's "dedicated writer task" (open question §13.3) is a straightforward future
evolution if contention ever appears — the public `Store` API would not change. See
[ADR-0004](../../docs/adr/0004-rusqlite-over-sqlx.md).

## Build & test

```bash
cargo test -p harness-core       # store append/replay, mock chat turn, SSE parsing
```

The mock chat-turn test drives a full turn and asserts the event shape end-to-end, no API
key required.

## Implemented vs scaffolded

- **Implemented (M1):** neutral provider trait, mock + anthropic backends, SQLite log
  (append/replay/list), native chat loop.
- **M2 (marked in-source):** the tool-call loop plugs into `run_turn` where the stream stops
  with `StopReason::ToolUse` — execute tools through the approval gate and continue instead
  of finalizing. Tool-call `ProviderEvent`s are already parsed but ignored on the M1 path.
- **M3 (marked in-source):** the OpenAI-compatible backend in `provider::build` returns a
  "scaffolded for M3" error today; the delegated Claude Code (subprocess) backend lands
  here too.
- **M4:** keyring / age-file secret storage replaces the `api_key_env` fallback in
  `config.rs`.
