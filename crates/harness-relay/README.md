# harness-relay

The one component you host centrally — and deliberately the least trusted: a **stateless,
content-free** APNs push relay. It exists only to wake a phone; it never learns what any
agent is doing.

## Where it sits

```
harnessd  ──POST /v1/push (relay key)──►  harness-relay  ──APNs──►  iPhone
                                          (content-free wake-up)      │
iPhone  ◄────── fetches real detail directly over Tailscale ─────── harnessd
```

A user's daemon POSTs `{ device_push_token, kind }` with a shared relay key. The relay
signs the APNs request and forwards a **content-free** wake-up ("check your daemon"). The
phone then fetches the actual transcript / approval detail *directly* from its paired
daemon over Tailscale — never from the relay.

## Why it carries no content

Because the push payload is only `{ "aps": { "content-available": 1 }, "kind": ... }` — a
category, never a message — a compromised or subpoenaed relay leaks nothing about what an
agent did, only that *something* happened. Keeping the relay thin and ignorant is the whole
point: it's the only piece outside the user's own machine, so it must hold no secrets and no
content. (Compare this to the daemon, which holds every key and every transcript on hardware
the user owns.)

## The `/v1/push` contract (`src/main.rs`)

- `GET /healthz` → `ok`.
- `POST /v1/push` with body:
  ```json
  { "device_push_token": "<apns token>", "kind": "approval_required" }
  ```
  `kind` is a category the app maps to a notification action (e.g. `approval_required`,
  `daemon_unreachable`, `preset_result`) — **never** any content. Responds
  `{ "accepted": true }`.

## Auth

Daemons present the shared secret in an `Authorization: Bearer <key>` header. The relay
compares it against `RELAY_KEY` (`--relay-key` / `RELAY_KEY` env). If `RELAY_KEY` is unset
the relay runs open (dev only). Tokens are never logged in full — only a 6-char suffix.
Bind and key are configurable via `--bind` / `RELAY_BIND` and `--relay-key` / `RELAY_KEY`.

## Build & run

```bash
cargo build -p harness-relay
RELAY_KEY=secret cargo run --bin harness-relay        # listens on 0.0.0.0:8788
```

## Status

**Scaffolded for M5.** This skeleton implements the full HTTP surface, the relay-key auth,
the safe-logging helper, and the request/response schema, so the daemon and iOS sides can
be built against a stable contract now. The actual **APNs JWT signing** (which needs an
Apple Developer key) and the per-daemon rate limit are the M5 work — marked
`TODO(M5)` in `src/main.rs`.
