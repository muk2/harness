# Testing the harness

How the system is verified, what each layer covers, and how to reproduce it. Everything
here runs in CI (`.forgejo/workflows/ci.yml`) except the parts that need a real vendor
CLI / API key, which are called out.

## 1. The automated suite (no credentials)

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace          # ~57 tests
bash scripts/e2e-smoke.sh       # boots the daemon + drives it over a real WebSocket
```

**What `cargo test` covers (by crate):**

| Area | What's asserted |
|---|---|
| `harness-proto` | every protocol type round-trips through `proto-fixtures/*.json`; unknown events/messages are tolerated (forward-compat) |
| provider parsers | Anthropic + OpenAI SSE parsing incl. streaming **tool calls**; the delegated **CLI** stream-json parser; API-safe tool-name round-trip (`fs.read`↔`fs__read`) |
| tools | fs read/write round-trip, **path-traversal rejection**, shell capture, **catastrophic-command denylist** blocks `rm -rf /` etc. while normal commands run |
| policy | allowlist-first (undeclared ⇒ forbid), longest-glob-wins, rehearsal escalation |
| runtime (gate) | approve → tool **executes and writes the file**; deny → **does not execute**; trust "always-allow" auto-approves the next call; plan proposed→approved→step runs; auto-approve runs a gated tool with **no card**; preset-bound session enforces the preset policy |
| store | append/replay/resume, sessions-by-activity, trust grants, devices + one-time pairing codes (single-use + expiry) |
| provider mgmt | secret store round-trip + `0600` perms; delegated-CLI `--dangerously-skip-permissions` added only when autonomous |
| TUI (reducer) | streaming coalesce, approval card → y/a/n commands, plan resolve, provider screen nav, model cycling, auto-approve toggle, tool-lifecycle render |

**What `e2e-smoke.sh` covers:** boots `harnessd` on an ephemeral port, drives a full chat
turn via `harness-tui --script`, and (if the python `websockets` package is installed)
runs `scripts/live-verify.py` — a **real WebSocket** exercise of: handshake → subscribe →
streamed chat → **tool.approval_required → approve → tool.finished + file written on
disk**. This is the proof that the tests reflect real behavior, not stubs.

## 2. What needs real credentials (run locally)

These aren't in CI (no keys on the runner) but are the way to verify the live provider
paths:

- **Delegated Claude Code** (`claude_cli`): with `claude` installed + logged in,
  ```bash
  harness-tui --url http://127.0.0.1:8787 --script "reply with exactly: HARNESS_OK"
  ```
  against a daemon whose `roles.main` is a `claude_cli` provider. Verified: the daemon
  spawns `claude -p … --output-format stream-json`, parses it, and `HARNESS_OK` reaches
  the transcript. (A single tiny call, ~$0.01–0.14 of subscription usage.)
- **Native Anthropic/OpenAI**: add a key (TUI **Ctrl-P**), then ask in plain language and
  watch the approval card + tool output. This exercises the real streaming + tool-call
  path (the API-safe-name fix is what makes it work).
- **MCP**: `cargo test -p harness-core tool::mcp` spins up a **python stub MCP server** and
  does a real stdio handshake → `tools/list` → `tools/call` round-trip (skipped if no
  `python3`). For a live server, add a `[[services]]` entry and `harnessd serve`.

## 3. Manual acceptance walkthrough

With the daemon running (`harnessd serve`) and `harness-tui`:

1. **Chat** — type a message; a streamed reply appears (mock needs no key).
2. **Tool + approval** (mock, zero key): send `/tool shell.exec {"command":"echo hi && ls"}`
   → an approval card → **y** → you see `$ echo hi && ls`, its output, a green `ok`.
3. **Deny** — send another `/tool …` → **n** → it does not run.
4. **Auto-approve** — **Ctrl-A** (status shows `AUTO-APPROVE`) → send `/tool …` → runs with
   no card. **Ctrl-A** again to restore prompting.
5. **Progressive trust** — on a card press **a** (always-allow); the same tool auto-runs
   next time (`harnessd trust list` shows the grant).
6. **Providers** — **Ctrl-P** → **n** add a provider (paste a key, or pick a subscription
   CLI); **m** cycles the model; **Enter** switches. Status bar shows the active model.
7. **Preset policy** — create a session with the `repo-assistant` preset and confirm merge
   is forbidden; or the `developer` preset for full shell/fs freedom.
8. **Help** — **?** or **F1** shows the keybindings.

## 4. Gotchas the tests won't catch

- **Stale installed binaries.** If `harness-tui`/`harnessd` on your PATH are older than the
  branch, new keys/endpoints won't exist. Re-run `cargo install --path crates/harnessd
  --force` and `… crates/harness-tui --force`, or run `./target/debug/…`.
- **Restart the daemon** after upgrading — the running process is the old binary until you
  do.
- **Delegated CLI ≠ harness cards.** `claude_cli`/`codex_cli` run their *own* tools under
  their own permission system; the harness approval card doesn't gate them. Auto-approve
  makes them autonomous (`--dangerously-skip-permissions`). For harness-gated approvals
  use a **native** provider (Anthropic/OpenAI/mock).
