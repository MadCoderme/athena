use std::path::Path;
use std::sync::Mutex;

use athena_types::{
    BackendKind, Message, ProposedDiff, RoutingStatRow, RunStatus, RunTelemetryRecord,
    SessionSummary, SessionUsage,
};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::CoreError;

/// SQLite (WAL mode) session store at `<workspace>/.athena/sessions.db`.
/// Safe to share across `athena-core`, CLI `--resume`, and future Tauri desktop GUI.
pub struct SessionStore {
    conn: Mutex<Connection>,
}

impl SessionStore {
    pub fn open_in_workspace(workspace_root: &Path) -> Result<Self, CoreError> {
        let dir = workspace_root.join(".athena");
        std::fs::create_dir_all(&dir)?;
        Self::open(&dir.join("sessions.db"))
    }

    pub fn open(db_path: &Path) -> Result<Self, CoreError> {
        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                workspace TEXT NOT NULL,
                backend TEXT NOT NULL,
                task TEXT NOT NULL,
                status TEXT,
                snapshot_id TEXT,
                usage_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                node TEXT NOT NULL,
                message_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS diffs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                path TEXT NOT NULL,
                unified_diff TEXT NOT NULL,
                added INTEGER NOT NULL,
                removed INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS run_telemetry (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                task_hash TEXT NOT NULL,
                language TEXT NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                role TEXT NOT NULL,
                input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                cached_tokens INTEGER NOT NULL,
                cost_usd REAL NOT NULL,
                repair_cycles INTEGER NOT NULL,
                escalated INTEGER NOT NULL,
                passed INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS session_tool_groups (
                session_id TEXT PRIMARY KEY,
                groups_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            "#,
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn create_session(
        &self,
        id: &str,
        workspace: &str,
        backend: BackendKind,
        task: &str,
        snapshot_id: Option<&str>,
    ) -> Result<(), CoreError> {
        let now = Utc::now().to_rfc3339();
        let backend_json = serde_json::to_string(&backend)?;
        let usage_json = serde_json::to_string(&SessionUsage::default())?;
        let conn = self.conn.lock().expect("session store lock");
        conn.execute(
            "INSERT OR IGNORE INTO sessions (id, workspace, backend, task, status, snapshot_id, usage_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?7)",
            params![id, workspace, backend_json, task, snapshot_id, usage_json, now],
        )?;
        Ok(())
    }

    pub fn append_message(
        &self,
        session_id: &str,
        node: &str,
        message: &Message,
    ) -> Result<(), CoreError> {
        let now = Utc::now().to_rfc3339();
        let message_json = serde_json::to_string(message)?;
        let conn = self.conn.lock().expect("session store lock");
        conn.execute(
            "INSERT INTO messages (session_id, node, message_json, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, node, message_json, now],
        )?;
        Ok(())
    }

    pub fn record_diff(&self, session_id: &str, diff: &ProposedDiff) -> Result<(), CoreError> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().expect("session store lock");
        conn.execute(
            "INSERT INTO diffs (session_id, path, unified_diff, added, removed, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                diff.path,
                diff.unified_diff,
                diff.added as i64,
                diff.removed as i64,
                now
            ],
        )?;
        Ok(())
    }

    pub fn update_usage(&self, session_id: &str, usage: &SessionUsage) -> Result<(), CoreError> {
        let now = Utc::now().to_rfc3339();
        let usage_json = serde_json::to_string(usage)?;
        let conn = self.conn.lock().expect("session store lock");
        conn.execute(
            "UPDATE sessions SET usage_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![usage_json, now, session_id],
        )?;
        Ok(())
    }

    pub fn complete_session(
        &self,
        session_id: &str,
        status: RunStatus,
        usage: &SessionUsage,
    ) -> Result<(), CoreError> {
        let now = Utc::now().to_rfc3339();
        let status_json = serde_json::to_string(&status)?;
        let usage_json = serde_json::to_string(usage)?;
        let conn = self.conn.lock().expect("session store lock");
        conn.execute(
            "UPDATE sessions SET status = ?1, usage_json = ?2, updated_at = ?3 WHERE id = ?4",
            params![status_json, usage_json, now, session_id],
        )?;
        Ok(())
    }

    pub fn get_session(&self, session_id: &str) -> Result<Option<SessionSummary>, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        conn.query_row(
            "SELECT id, workspace, backend, task, status, snapshot_id, usage_json, created_at, updated_at
             FROM sessions WHERE id = ?1",
            params![session_id],
            row_to_summary,
        )
        .optional()
        .map_err(CoreError::from)
    }

    pub fn get_latest_session(&self) -> Result<Option<SessionSummary>, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        conn.query_row(
            "SELECT id, workspace, backend, task, status, snapshot_id, usage_json, created_at, updated_at
             FROM sessions ORDER BY rowid DESC LIMIT 1",
            [],
            row_to_summary,
        )
        .optional()
        .map_err(CoreError::from)
    }

    pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        let mut stmt = conn.prepare(
            "SELECT id, workspace, backend, task, status, snapshot_id, usage_json, created_at, updated_at
             FROM sessions ORDER BY rowid DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_summary)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_session_diffs(&self, session_id: &str) -> Result<Vec<ProposedDiff>, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        let mut stmt = conn.prepare(
            "SELECT path, unified_diff, added, removed FROM diffs WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok(ProposedDiff {
                path: row.get(0)?,
                unified_diff: row.get(1)?,
                added: row.get::<_, i64>(2)? as usize,
                removed: row.get::<_, i64>(3)? as usize,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_session_messages(&self, session_id: &str) -> Result<Vec<Message>, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        let mut stmt = conn
            .prepare("SELECT message_json FROM messages WHERE session_id = ?1 ORDER BY id ASC")?;
        let rows = stmt.query_map(params![session_id], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let json = row?;
            out.push(serde_json::from_str(&json)?);
        }
        Ok(out)
    }

    pub fn get_session_messages_with_nodes(
        &self,
        session_id: &str,
    ) -> Result<Vec<(String, Message)>, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        let mut stmt = conn.prepare(
            "SELECT node, message_json FROM messages WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (node, json) = row?;
            out.push((node, serde_json::from_str(&json)?));
        }
        Ok(out)
    }

    pub fn count_session_messages(&self, session_id: &str) -> Result<usize, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    /// Returns `(active_messages, total_messages)` where `active_messages` matches the
    /// exact filter applied when resuming `conversation_history` in `athena chat`.
    pub fn count_session_message_stats(
        &self,
        session_id: &str,
    ) -> Result<(usize, usize), CoreError> {
        let msgs = self.get_session_messages(session_id)?;
        let total = msgs.len();
        let active = msgs
            .iter()
            .filter(|m| {
                matches!(
                    m.role,
                    athena_types::MessageRole::User | athena_types::MessageRole::Assistant
                ) && !m.text_concat().trim().is_empty()
            })
            .count();
        Ok((active, total))
    }

    /// Inserts a completed run telemetry record into `run_telemetry`.
    pub fn record_run_telemetry(&self, rec: &RunTelemetryRecord) -> Result<(), CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        conn.execute(
            "INSERT INTO run_telemetry (
                session_id, task_hash, language, provider, model, role,
                input_tokens, output_tokens, cached_tokens, cost_usd,
                repair_cycles, escalated, passed, duration_ms, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                rec.session_id,
                rec.task_hash,
                rec.language,
                rec.provider,
                rec.model,
                rec.role,
                rec.input_tokens as i64,
                rec.output_tokens as i64,
                rec.cached_tokens as i64,
                rec.cost_usd,
                rec.repair_cycles as i64,
                i64::from(rec.escalated),
                i64::from(rec.passed),
                rec.duration_ms as i64,
                rec.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// Aggregates routing metrics grouped by `(language, model)`.
    pub fn aggregate_routing_stats(&self) -> Result<Vec<RoutingStatRow>, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        let mut stmt = conn.prepare(
            "SELECT language, model,
                    COUNT(*) as runs,
                    AVG(CAST(passed AS REAL)) as pass_rate,
                    AVG(cost_usd) as avg_cost_usd,
                    AVG(CAST(duration_ms AS REAL)) as avg_duration_ms,
                    AVG(CAST(repair_cycles AS REAL)) as avg_repair_cycles,
                    SUM(cached_tokens) as sum_cached,
                    SUM(input_tokens) as sum_input
             FROM run_telemetry
             GROUP BY language, model
             ORDER BY runs DESC, pass_rate DESC, avg_cost_usd ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let sum_cached: i64 = row.get(7)?;
            let sum_input: i64 = row.get(8)?;
            let cache_hit_pct = if sum_input > 0 {
                (sum_cached as f64 / sum_input as f64) * 100.0
            } else {
                0.0
            };
            Ok(RoutingStatRow {
                language: row.get(0)?,
                model: row.get(1)?,
                runs: row.get::<_, i64>(2)?.max(0) as u64,
                pass_rate: row.get(3)?,
                avg_cost_usd: row.get(4)?,
                avg_duration_ms: row.get::<_, f64>(5)?.max(0.0).round() as u64,
                avg_repair_cycles: row.get(6)?,
                cache_hit_pct,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Returns one routing recommendation per language when a model has `>= 2` runs
    /// and a superior pass rate (or equal pass rate at lower average cost).
    pub fn recommend_routing(&self) -> Result<Vec<String>, CoreError> {
        let stats = self.aggregate_routing_stats()?;
        let mut by_lang: std::collections::BTreeMap<String, Vec<RoutingStatRow>> =
            std::collections::BTreeMap::new();
        for row in stats {
            if row.runs >= 2 {
                by_lang.entry(row.language.clone()).or_default().push(row);
            }
        }
        let mut recs = Vec::new();
        for (lang, mut rows) in by_lang {
            if rows.len() < 2 {
                continue;
            }
            rows.sort_by(|a, b| {
                b.pass_rate
                    .partial_cmp(&a.pass_rate)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        a.avg_cost_usd
                            .partial_cmp(&b.avg_cost_usd)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
            });
            let best = &rows[0];
            recs.push(format!(
                "{lang}: prefer `{}` ({:.0}% pass, ${:.4} avg cost across {} runs)",
                best.model,
                best.pass_rate * 100.0,
                best.avg_cost_usd,
                best.runs
            ));
        }
        Ok(recs)
    }

    pub fn get_enabled_tool_groups(&self, session_id: &str) -> Result<Vec<String>, CoreError> {
        let conn = self.conn.lock().expect("session store lock");
        let raw: Option<String> = conn
            .query_row(
                "SELECT groups_json FROM session_tool_groups WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(serde_json::from_str(&json).unwrap_or_default()),
            None => Ok(Vec::new()),
        }
    }

    pub fn set_enabled_tool_groups(
        &self,
        session_id: &str,
        groups: &[String],
    ) -> Result<(), CoreError> {
        let now = Utc::now().to_rfc3339();
        let json = serde_json::to_string(groups)?;
        let conn = self.conn.lock().expect("session store lock");
        conn.execute(
            "INSERT INTO session_tool_groups (session_id, groups_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id) DO UPDATE SET groups_json = excluded.groups_json, updated_at = excluded.updated_at",
            params![session_id, json, now],
        )?;
        Ok(())
    }
}

fn row_to_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionSummary> {
    let backend_json: String = row.get(2)?;
    let status_json: Option<String> = row.get(4)?;
    let usage_json: String = row.get(6)?;
    let created_str: String = row.get(7)?;
    let updated_str: String = row.get(8)?;

    let backend: BackendKind = serde_json::from_str(&backend_json).unwrap_or(BackendKind::Local);
    let status: Option<RunStatus> = status_json.and_then(|s| serde_json::from_str(&s).ok());
    let usage: SessionUsage = serde_json::from_str(&usage_json).unwrap_or_default();
    let created_at = DateTime::parse_from_rfc3339(&created_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let updated_at = DateTime::parse_from_rfc3339(&updated_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(SessionSummary {
        id: row.get(0)?,
        workspace: row.get(1)?,
        backend,
        task: row.get(3)?,
        status,
        snapshot_id: row.get(5)?,
        usage,
        created_at,
        updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_wal_persists_sessions_messages_and_diffs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::open_in_workspace(dir.path()).expect("open");
        store
            .create_session(
                "s1",
                "/tmp/repo",
                BackendKind::Local,
                "fix bug",
                Some("snap-1"),
            )
            .expect("create");
        store
            .append_message("s1", "code", &Message::user_text("fix it"))
            .expect("append");
        store
            .record_diff(
                "s1",
                &ProposedDiff {
                    path: "src/lib.rs".into(),
                    unified_diff: "@@ -1 +1 @@\n-a\n+b\n".into(),
                    added: 1,
                    removed: 1,
                },
            )
            .expect("diff");
        let mut usage = SessionUsage::default();
        usage.total.input = 100;
        usage.total.cost_usd = 0.01;
        store
            .complete_session("s1", RunStatus::Succeeded, &usage)
            .expect("complete");

        let latest = store.get_latest_session().expect("latest").expect("some");
        assert_eq!(latest.id, "s1");
        assert_eq!(latest.status, Some(RunStatus::Succeeded));
        assert_eq!(latest.snapshot_id.as_deref(), Some("snap-1"));
        assert_eq!(store.get_session_messages("s1").expect("msgs").len(), 1);
        assert_eq!(store.get_session_diffs("s1").expect("diffs").len(), 1);
    }
}
