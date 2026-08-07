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
use rusqlite::Connection;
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
