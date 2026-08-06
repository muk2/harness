# harness-tui

The terminal client — and the protocol's proving ground. It links
[`harness-proto`](../harness-proto) directly, so any schema drift is a Rust compile error
long before the Swift client would catch it. It talks to `harnessd` over WebSocket + REST
exactly the way the iOS app will.

## Where it sits

```
harness-tui  ──WS + REST──►  harnessd
(ratatui)
```

## Two modes

- **Interactive** (default) — a [ratatui](https://ratatui.rs) app: a session list, a
  streaming transcript with collapsible thinking lines, a confirmation-card overlay, and a
  status/usage bar.
- **Headless** — `harness-tui --script "message"` connects, creates a session, sends one
  message, prints each event type until the turn goes idle (or errors), then exits. It's
  deterministic and CI-friendly, and doubles as the integration-test harness agents use to
  self-verify a runtime change without an API key (design doc §11.2). This is what
  `scripts/e2e-smoke.sh` runs.

```bash
cargo run --bin harness-tui                        # interactive
cargo run --bin harness-tui -- --script "hi"       # headless one turn
cargo run --bin harness-tui -- --url http://host:8787 --token <t>
```

## Keybindings (interactive)

| Key | Action |
|---|---|
| `↑` / `↓` | Move the session selection |
| `Enter` | Open the selected session (subscribe + replay), or send the typed message when the input is focused |
| `Tab` | Toggle focus between the session list and the input |
| `^N` | New session (hint only in M1 — create via REST / `--script`) |
| `y` / `n` | Approve / deny a pending approval card |
| `^C` (or `Esc` on empty input) | Quit |

## Module split

Deliberately separated so the interesting logic is testable without a terminal:

- **`app.rs`** — the model plus the **pure reducer** (`on_server_message` → state, returning
  any `ClientMessage` to send). Coalesces streaming `AssistantDelta`s, finalizes on
  `AssistantMessage`, ignores events for non-active sessions, and populates the approval
  card on `tool.approval_required`. Unit-tested here.
- **`ui.rs`** — **view only**, no state mutation: turns `App` into a ratatui frame
  (sessions pane, transcript, input, status line, approval overlay).
- **`client.rs`** — owns the socket. A background task performs the handshake and pumps
  `ServerMessage`s to the UI over one mpsc channel and `ClientMessage`s back over another,
  so the render loop is a plain `select!` over terminal input and server events. Also holds
  the small REST helpers (`create_session`, `list_sessions`).
- **`main.rs`** — arg parsing, the interactive render loop, `handle_key`, and `run_script`.

## Build & test

```bash
cargo test -p harness-tui        # reducer tests (streaming coalesce, session filtering)
```

## Implemented vs scaffolded

The transcript, session list, streaming, status/usage bar, and the `--script` path are
implemented (M1). The `ApprovalCard` type and its overlay and `y`/`n` handling already
exist and render; they populate for real once the runtime emits `tool.approval_required`
in **M2**.
