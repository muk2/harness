# harness-proto

**The contract.** Every byte on the wire between the daemon (`harnessd`) and its thin
clients — the Rust TUI and the Swift iOS app — is a `serde`-serializable type defined in
this crate. Nothing else in the workspace gets to invent a message shape. A client-visible
change *starts here* (and in `proto-fixtures/`), never in the daemon or a client.

## Where it sits

`harness-proto` has no dependencies on the rest of the system; everyone depends on it. The
daemon speaks it over WebSocket + REST; the TUI links it directly (so schema drift is a
Rust compile error); the iOS app mirrors it by hand as Swift `Codable` types validated
against the same golden fixtures. See the root [README](../../README.md) and
[docs/DESIGN.md](../../docs/DESIGN.md) §5.

## Key types (`src/lib.rs`)

- `PROTOCOL_VERSION` — the integer negotiated in the handshake. The daemon accepts the
  current version and current − 1.
- `Hello` / `Welcome` — the handshake pair (protocol version, client/daemon id, optional
  device token, capabilities, owner identity).
- `EventEnvelope` — one entry in a session's append-only log: `seq`, `session`, `ts`, and
  the `event` payload. **The WebSocket live stream is a tail of this sequence**, so the same
  envelope serves replay and live delivery.
- `Event` — the log payload, an internally `#[serde(tag = "type")]`-tagged enum using the
  dotted names from the design doc (`session.created`, `assistant.delta`,
  `tool.approval_required`, `usage.updated`, …). `Event::type_tag()` returns that dotted
  string for logging and the SQLite `event_type` column.
- `ClientMessage` / `ServerMessage` — everything each side can send. Live activity arrives
  as `ServerMessage::Event(EventEnvelope)`; commands are `Subscribe`, `SendMessage`,
  `Approve`, `Deny`, `CancelTurn`, etc.
- Supporting enums: `ApprovalClass` (allowlist-first: `Auto`/`Notify`/`Approve`/`Forbid`),
  `Reversibility`, `AgentStatus`, `ToolStatus`, `ToolPreview`, `TokenUsage`.

## Forward compatibility

`Event` and `ServerMessage` each carry a `#[serde(other)]` `Unknown` variant. A newer
daemon may add event or message types; older clients deserialize the ones they don't know
into `Unknown` and **ignore them rather than erroring**. This is a hard rule — it's what
lets the daemon and the clients ship on independent schedules.

## The golden-fixture contract tests

`proto-fixtures/` holds golden JSON for every type in both directions (`client_*.json`,
`server_*.json`). `tests/fixtures.rs` round-trips each fixture (deserialize → re-serialize
→ compare) so the Rust types can never silently diverge from the wire format; the iOS suite
(`ios/HarnessAppTests/FixtureTests.swift`) round-trips the *same* files, so the two
implementations can't drift from each other either. A protocol change that doesn't touch a
fixture fails these tests loudly — by design.

## Adding a new event type

Per [CLAUDE.md](../../CLAUDE.md), all five in one change:

1. Add the variant to `Event` with its `#[serde(rename = "dotted.name")]`.
2. Add the matching arm to `Event::type_tag()`.
3. Add a golden fixture under `proto-fixtures/`.
4. Add the Swift `Codable` mirror in `ios/`.
5. Handle it in `harness-tui/src/app.rs` (`apply_event`).

## Build & test

```bash
cargo test -p harness-proto      # unit + fixture round-trip contract tests
```

## Status

Complete and tested (M0/M1). The type surface already includes the tool/approval events
(`tool.requested`, `tool.approval_required`, `tool.approved`, `tool.denied`,
`tool.started`, `tool.output`, `tool.finished`) that the runtime wires up in **M2** — the
contract is defined ahead of the implementation on purpose.
