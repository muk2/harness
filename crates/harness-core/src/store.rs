//! The session store: an append-only event log in SQLite (design doc §5.2).
//!
//! Every session is an ordered sequence of [`EventEnvelope`]s. This one decision
//! gives multi-client attach, resume-after-disconnect, an audit trail, and a
//! debugging story for free — the WebSocket stream is just a tail of this log.
//!
//! Concurrency: a single [`rusqlite::Connection`] behind a `Mutex`. SQLite writes are
//! in-process and fast; the operations here hold the lock only briefly. The design
//! doc's "dedicated writer task" (open question §13.3) is a straightforward evolution
//! if contention ever shows up — the public API here would not change.

use crate::error::Result;
use harness_proto::{ApprovalClass, Event, EventEnvelope, Seq};
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// A lightweight session summary for the sessions-list REST endpoint.
#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub provider: String,
    pub tool_policy: String,
    pub created_at: String,
    pub last_seq: Seq,
    pub last_activity: String,
}

/// Handle to the SQLite-backed event log. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    /// Open (creating if needed) the database at `path` and run migrations.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    /// Open an in-memory store (tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS sessions (
                id           TEXT PRIMARY KEY,
                title        TEXT NOT NULL,
                provider     TEXT NOT NULL,
                tool_policy  TEXT NOT NULL,
                created_at   TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS events (
                session      TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                seq          INTEGER NOT NULL,
                ts           TEXT NOT NULL,
                event_type   TEXT NOT NULL,
                payload      TEXT NOT NULL,   -- full serialized harness_proto::Event
                PRIMARY KEY (session, seq)
            );

            CREATE INDEX IF NOT EXISTS idx_events_session_seq ON events(session, seq);

            -- Progressive-trust grants (design doc §7.3): "always allow this tool on
            -- this scope". Keyed by (tool, scope) so trust never generalizes.
            CREATE TABLE IF NOT EXISTS trust (
                tool        TEXT NOT NULL,
                scope       TEXT NOT NULL,
                class       TEXT NOT NULL,
                granted_by  TEXT NOT NULL,
                created_at  TEXT NOT NULL,
                PRIMARY KEY (tool, scope)
            );

            -- Paired devices (design doc §8). Only the SHA-256 *hash* of a device token
            -- is stored, never the token itself; revocation deletes the row.
            CREATE TABLE IF NOT EXISTS devices (
                token_hash  TEXT PRIMARY KEY,
                name        TEXT NOT NULL,
                created_at  TEXT NOT NULL
            );

            -- One-time pairing codes (5-min TTL). Only the code's hash is stored.
            CREATE TABLE IF NOT EXISTS pairing_codes (
                code_hash   TEXT PRIMARY KEY,
                expires_at  TEXT NOT NULL
            );
            "#,
        )?;
        Ok(Store {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn now() -> String {
        OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .unwrap_or_default()
    }

    /// Create a session row and append its `session.created` event as seq 1.
    pub fn create_session(
        &self,
        id: &str,
        title: &str,
        provider: &str,
        tool_policy: &str,
    ) -> Result<EventEnvelope> {
        let now = Self::now();
        {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO sessions (id, title, provider, tool_policy, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![id, title, provider, tool_policy, now],
            )?;
        }
        self.append_event(
            id,
            Event::SessionCreated {
                title: title.to_string(),
                provider: provider.to_string(),
                tool_policy: tool_policy.to_string(),
            },
        )
    }

    /// Rename a session's title. Returns `true` if the session existed.
    pub fn rename_session(&self, id: &str, title: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE sessions SET title = ?1 WHERE id = ?2",
            rusqlite::params![title, id],
        )?;
        Ok(n > 0)
    }

    /// Delete a session and its entire event log. Returns `true` if it existed.
    /// (Events are removed explicitly so this holds regardless of the FK pragma.)
    pub fn delete_session(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM events WHERE session = ?1", rusqlite::params![id])?;
        let n = conn.execute("DELETE FROM sessions WHERE id = ?1", rusqlite::params![id])?;
        Ok(n > 0)
    }

    /// Append an event to a session's log, assigning the next `seq` and a timestamp.
    /// Returns the full envelope so the caller can broadcast it to live subscribers.
    pub fn append_event(&self, session: &str, event: Event) -> Result<EventEnvelope> {
        let payload = serde_json::to_string(&event)?;
        let ts = Self::now();
        let conn = self.conn.lock().unwrap();
        let seq: Seq = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE session = ?1",
            [session],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO events (session, seq, ts, event_type, payload) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![session, seq, ts, event.type_tag(), payload],
        )?;
        Ok(EventEnvelope {
            seq,
            session: session.to_string(),
            ts,
            event,
        })
    }

    /// All events for a session with `seq > from_seq`, ordered. `from_seq = 0` yields
    /// the entire log (used for replay on subscribe).
    pub fn events_since(&self, session: &str, from_seq: Seq) -> Result<Vec<EventEnvelope>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT seq, ts, payload FROM events WHERE session = ?1 AND seq > ?2 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![session, from_seq], |row| {
            let seq: Seq = row.get(0)?;
            let ts: String = row.get(1)?;
            let payload: String = row.get(2)?;
            Ok((seq, ts, payload))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, ts, payload) = row?;
            let event: Event = serde_json::from_str(&payload)?;
            out.push(EventEnvelope {
                seq,
                session: session.to_string(),
                ts,
                event,
            });
        }
        Ok(out)
    }

    /// List sessions, most recently active first.
    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            r#"
            SELECT s.id, s.title, s.provider, s.tool_policy, s.created_at,
                   COALESCE(MAX(e.seq), 0)                AS last_seq,
                   COALESCE(MAX(e.ts), s.created_at)      AS last_activity
            FROM sessions s
            LEFT JOIN events e ON e.session = s.id
            GROUP BY s.id
            ORDER BY last_activity DESC
            "#,
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(SessionSummary {
                id: row.get(0)?,
                title: row.get(1)?,
                provider: row.get(2)?,
                tool_policy: row.get(3)?,
                created_at: row.get(4)?,
                last_seq: row.get(5)?,
                last_activity: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Metadata for a *single* session (the "startup stub" lookup), without materializing
    /// the whole session list. Returns `None` if the session doesn't exist. Use this on
    /// per-turn hot paths (provider/policy resolution) instead of scanning
    /// [`Self::list_sessions`].
    pub fn get_session(&self, id: &str) -> Result<Option<SessionSummary>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                r#"
                SELECT s.id, s.title, s.provider, s.tool_policy, s.created_at,
                       COALESCE(MAX(e.seq), 0)                AS last_seq,
                       COALESCE(MAX(e.ts), s.created_at)      AS last_activity
                FROM sessions s
                LEFT JOIN events e ON e.session = s.id
                WHERE s.id = ?1
                GROUP BY s.id
                "#,
                [id],
                |row| {
                    Ok(SessionSummary {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        provider: row.get(2)?,
                        tool_policy: row.get(3)?,
                        created_at: row.get(4)?,
                        last_seq: row.get(5)?,
                        last_activity: row.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// The conversational message events (`user.message` / `assistant.message`) for a
    /// session, oldest-first. `limit = Some(n)` keeps only the most recent `n` (still
    /// returned oldest-first); `None` returns them all.
    ///
    /// Filtering by `event_type` at the SQL layer is the memory win: the whole-log
    /// `events_since` deserializes every `assistant.delta` and `tool.output` row just to
    /// throw them away when building history. Here the scan cost scales with the number of
    /// turns, not with how chatty the tools were.
    pub fn history_messages(
        &self,
        session: &str,
        limit: Option<usize>,
    ) -> Result<Vec<EventEnvelope>> {
        let conn = self.conn.lock().unwrap();
        let base = "SELECT seq, ts, payload FROM events \
                    WHERE session = ?1 AND event_type IN ('user.message', 'assistant.message')";
        let sql = match limit {
            Some(_) => format!("{base} ORDER BY seq DESC LIMIT ?2"),
            None => format!("{base} ORDER BY seq ASC"),
        };
        let mut stmt = conn.prepare(&sql)?;
        let map = |row: &rusqlite::Row| -> rusqlite::Result<(Seq, String, String)> {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        };
        let collected: Vec<(Seq, String, String)> = match limit {
            Some(n) => stmt
                .query_map(rusqlite::params![session, n as i64], map)?
                .collect::<std::result::Result<_, _>>()?,
            None => stmt
                .query_map(rusqlite::params![session], map)?
                .collect::<std::result::Result<_, _>>()?,
        };
        let mut out = Vec::with_capacity(collected.len());
        for (seq, ts, payload) in collected {
            out.push(EventEnvelope {
                seq,
                session: session.to_string(),
                ts,
                event: serde_json::from_str(&payload)?,
            });
        }
        if limit.is_some() {
            out.reverse(); // newest-first LIMIT → back to oldest-first
        }
        Ok(out)
    }

    /// Whether a session exists.
    pub fn session_exists(&self, session: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1",
            [session],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    // ── Progressive trust (§7.3) ──────────────────────────────────────────────

    /// Record (or replace) a trust grant for a tool on a scope.
    pub fn grant_trust(
        &self,
        tool: &str,
        scope: &str,
        class: ApprovalClass,
        by: &str,
    ) -> Result<()> {
        let now = Self::now();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO trust (tool, scope, class, granted_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(tool, scope) DO UPDATE SET class=excluded.class, granted_by=excluded.granted_by, created_at=excluded.created_at",
            rusqlite::params![tool, scope, class_to_str(class), by, now],
        )?;
        Ok(())
    }

    /// The trusted class for a tool on a scope, if a grant exists.
    pub fn find_trust(&self, tool: &str, scope: &str) -> Result<Option<ApprovalClass>> {
        let conn = self.conn.lock().unwrap();
        let row: rusqlite::Result<String> = conn.query_row(
            "SELECT class FROM trust WHERE tool = ?1 AND scope = ?2",
            rusqlite::params![tool, scope],
            |r| r.get(0),
        );
        match row {
            Ok(s) => Ok(class_from_str(&s)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// All trust grants, for `trust list`.
    pub fn list_trust(&self) -> Result<Vec<TrustGrant>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT tool, scope, class, granted_by, created_at FROM trust ORDER BY tool, scope",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TrustGrant {
                tool: row.get(0)?,
                scope: row.get(1)?,
                class: row.get::<_, String>(2)?,
                granted_by: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Revoke a grant. Returns whether a row was removed.
    pub fn revoke_trust(&self, tool: &str, scope: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "DELETE FROM trust WHERE tool = ?1 AND scope = ?2",
            rusqlite::params![tool, scope],
        )?;
        Ok(n > 0)
    }

    // ── Devices & pairing (§8) ────────────────────────────────────────────────

    /// Register a paired device by the hash of its token.
    pub fn add_device(&self, token_hash: &str, name: &str) -> Result<()> {
        let now = Self::now();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO devices (token_hash, name, created_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![token_hash, name, now],
        )?;
        Ok(())
    }

    /// Whether a device token hash is registered (used by the WS auth check).
    pub fn device_hash_exists(&self, token_hash: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM devices WHERE token_hash = ?1",
            [token_hash],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// List paired devices (name, created_at).
    pub fn list_devices(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT name, created_at FROM devices ORDER BY created_at")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Revoke a device by name. Returns how many rows were removed.
    pub fn revoke_device(&self, name: &str) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM devices WHERE name = ?1", [name])?)
    }

    /// Store a one-time pairing code (by hash) with an expiry timestamp.
    pub fn add_pairing_code(&self, code_hash: &str, expires_at: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO pairing_codes (code_hash, expires_at) VALUES (?1, ?2)",
            rusqlite::params![code_hash, expires_at],
        )?;
        Ok(())
    }

    /// Consume a pairing code: succeeds once if it exists and `now` < expiry. Deletes
    /// the row regardless so a code can never be used twice.
    pub fn consume_pairing_code(&self, code_hash: &str, now: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let expires: rusqlite::Result<String> = conn.query_row(
            "SELECT expires_at FROM pairing_codes WHERE code_hash = ?1",
            [code_hash],
            |r| r.get(0),
        );
        conn.execute(
            "DELETE FROM pairing_codes WHERE code_hash = ?1",
            [code_hash],
        )?;
        match expires {
            Ok(exp) => Ok(now < exp.as_str()),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

/// A trust grant row, for `trust list`.
#[derive(Debug, Clone)]
pub struct TrustGrant {
    pub tool: String,
    pub scope: String,
    pub class: String,
    pub granted_by: String,
    pub created_at: String,
}

fn class_to_str(c: ApprovalClass) -> &'static str {
    match c {
        ApprovalClass::Auto => "auto",
        ApprovalClass::Notify => "notify",
        ApprovalClass::Approve => "approve",
        ApprovalClass::Forbid => "forbid",
    }
}

fn class_from_str(s: &str) -> Option<ApprovalClass> {
    match s {
        "auto" => Some(ApprovalClass::Auto),
        "notify" => Some(ApprovalClass::Notify),
        "approve" => Some(ApprovalClass::Approve),
        "forbid" => Some(ApprovalClass::Forbid),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_proto::Event;

    #[test]
    fn append_and_replay() {
        let store = Store::open_in_memory().unwrap();
        let created = store
            .create_session("s_1", "Test", "mock", "default")
            .unwrap();
        assert_eq!(created.seq, 1);
        assert!(matches!(created.event, Event::SessionCreated { .. }));

        let e2 = store
            .append_event(
                "s_1",
                Event::UserMessage {
                    content: "hi".into(),
                },
            )
            .unwrap();
        assert_eq!(e2.seq, 2);

        // Replay everything.
        let all = store.events_since("s_1", 0).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].seq, 1);
        assert_eq!(all[1].seq, 2);

        // Resume from a cursor.
        let tail = store.events_since("s_1", 1).unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].seq, 2);
    }

    #[test]
    fn get_session_is_a_single_row_lookup() {
        let store = Store::open_in_memory().unwrap();
        store
            .create_session("s_1", "Only", "mock", "repo-assistant")
            .unwrap();
        let ev = Event::UserMessage {
            content: "hi".into(),
        };
        store.append_event("s_1", ev).unwrap();

        let got = store.get_session("s_1").unwrap().expect("session exists");
        assert_eq!(got.id, "s_1");
        assert_eq!(got.title, "Only");
        assert_eq!(got.provider, "mock");
        assert_eq!(got.tool_policy, "repo-assistant");
        assert_eq!(got.last_seq, 2); // created + user message

        assert!(store.get_session("nope").unwrap().is_none());
    }

    #[test]
    fn history_messages_skips_non_message_events() {
        let store = Store::open_in_memory().unwrap();
        store.create_session("s_1", "T", "mock", "default").unwrap();
        // A realistic turn: user msg, streaming delta, tool output, final assistant msg.
        let turn = [
            Event::UserMessage {
                content: "q".into(),
            },
            Event::AssistantDelta { text: "par".into() },
            Event::ToolOutput {
                call_id: "c".into(),
                chunk: "noise\n".into(),
            },
            Event::AssistantMessage {
                content: "answer".into(),
            },
        ];
        for ev in turn {
            store.append_event("s_1", ev).unwrap();
        }

        // Only the two message events come back, oldest-first — deltas/tool-output skipped.
        let kinds: Vec<_> = store
            .history_messages("s_1", None)
            .unwrap()
            .iter()
            .map(|e| e.event.type_tag())
            .collect();
        assert_eq!(kinds, ["user.message", "assistant.message"]);

        // A window keeps only the most recent N, still oldest-first.
        let last1 = store.history_messages("s_1", Some(1)).unwrap();
        assert_eq!(last1.len(), 1);
        assert_eq!(last1[0].event.type_tag(), "assistant.message");
    }

    #[test]
    fn devices_and_pairing_codes() {
        let store = Store::open_in_memory().unwrap();
        // Device register / exists / revoke.
        store.add_device("hash_a", "phone").unwrap();
        assert!(store.device_hash_exists("hash_a").unwrap());
        assert!(!store.device_hash_exists("hash_b").unwrap());
        assert_eq!(store.list_devices().unwrap().len(), 1);
        assert_eq!(store.revoke_device("phone").unwrap(), 1);
        assert!(!store.device_hash_exists("hash_a").unwrap());

        // Pairing code: valid before expiry, single-use, expired rejected.
        store
            .add_pairing_code("code1", "2999-01-01T00:00:00Z")
            .unwrap();
        assert!(store
            .consume_pairing_code("code1", "2026-01-01T00:00:00Z")
            .unwrap());
        // Second use fails (consumed).
        assert!(!store
            .consume_pairing_code("code1", "2026-01-01T00:00:00Z")
            .unwrap());

        store
            .add_pairing_code("code2", "2000-01-01T00:00:00Z")
            .unwrap();
        assert!(!store
            .consume_pairing_code("code2", "2026-01-01T00:00:00Z")
            .unwrap());
    }

    #[test]
    fn lists_sessions_by_activity() {
        let store = Store::open_in_memory().unwrap();
        store.create_session("s_a", "A", "mock", "default").unwrap();
        store.create_session("s_b", "B", "mock", "default").unwrap();
        store
            .append_event(
                "s_a",
                Event::UserMessage {
                    content: "later".into(),
                },
            )
            .unwrap();

        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "s_a"); // most recent activity first
        assert_eq!(sessions[0].last_seq, 2);
    }
}
