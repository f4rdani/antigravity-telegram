use crate::config::{PermissionPolicy, TableMode, Verbosity};
use crate::error::AppError;
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BindingRecord {
    pub chat_id: i64,
    pub thread_id: i64,
    pub session_id: Option<String>,
    pub cwd: String,
    pub extra_dirs: Vec<String>,
    pub verbosity: Verbosity,
    pub table_mode: TableMode,
    pub permission_policy: PermissionPolicy,
    pub last_prompt_json: Option<String>,
    pub topic_name: Option<String>,
    pub topic_name_implicit: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMessage {
    pub chat_id: i64,
    pub thread_id: i64,
    pub message_id: i64,
    pub sender_role: String,
    pub text_content: String,
    pub media_summary: String,
    pub file_paths: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: String,
    pub user_id: i64,
    pub chat_id: i64,
    pub event_type: String,
    pub detail: String,
}

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self, AppError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS bindings (
                 chat_id INTEGER NOT NULL,
                 thread_id INTEGER NOT NULL,
                 session_id TEXT,
                 cwd TEXT NOT NULL,
                 extra_dirs_json TEXT NOT NULL DEFAULT '[]',
                 verbosity TEXT NOT NULL,
                 table_mode TEXT NOT NULL,
                 permission_policy TEXT NOT NULL,
                 last_prompt_json TEXT,
                 topic_name TEXT,
                 topic_name_implicit INTEGER NOT NULL DEFAULT 0,
                 updated_at TEXT NOT NULL,
                 PRIMARY KEY (chat_id, thread_id)
             );
             CREATE TABLE IF NOT EXISTS message_history (
                 chat_id INTEGER NOT NULL,
                 thread_id INTEGER NOT NULL,
                 message_id INTEGER NOT NULL,
                 sender_role TEXT NOT NULL,
                 text_content TEXT NOT NULL,
                 media_summary TEXT NOT NULL DEFAULT '',
                 file_paths_json TEXT NOT NULL DEFAULT '[]',
                 created_at TEXT NOT NULL,
                 PRIMARY KEY (chat_id, message_id)
             );
             CREATE TABLE IF NOT EXISTS audit_log (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ts TEXT NOT NULL,
                 user_id INTEGER NOT NULL,
                 chat_id INTEGER NOT NULL,
                 event_type TEXT NOT NULL,
                 detail TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS bot_state (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;

        ensure_binding_column(&conn, "topic_name", "TEXT")?;
        ensure_binding_column(&conn, "topic_name_implicit", "INTEGER NOT NULL DEFAULT 0")?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_or_init_binding(
        &self,
        chat_id: i64,
        thread_id: i64,
        default_cwd: &str,
        default_extra_dirs: &[String],
        default_verbosity: Verbosity,
        default_table_mode: TableMode,
        default_policy: PermissionPolicy,
    ) -> Result<BindingRecord, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;

        let existing = conn
            .query_row(
                "SELECT chat_id, thread_id, session_id, cwd, extra_dirs_json, verbosity, table_mode, permission_policy, last_prompt_json, topic_name, topic_name_implicit, updated_at
                 FROM bindings WHERE chat_id = ?1 AND thread_id = ?2",
                params![chat_id, thread_id],
                |row| {
                    let extra_json: String = row.get(4)?;
                    let verb_s: String = row.get(5)?;
                    let tbl_s: String = row.get(6)?;
                    let pol_s: String = row.get(7)?;
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                        extra_json,
                        verb_s,
                        tbl_s,
                        pol_s,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, Option<String>>(9)?,
                        row.get::<_, i64>(10)? != 0,
                        row.get::<_, String>(11)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| AppError::Storage(e.to_string()))?;

        if let Some((
            cid,
            tid,
            sid,
            cwd,
            extra_json,
            verb_s,
            tbl_s,
            pol_s,
            last_p,
            topic_name,
            topic_name_implicit,
            updated,
        )) = existing
        {
            let extra_dirs: Vec<String> = serde_json::from_str(&extra_json).unwrap_or_default();
            return Ok(BindingRecord {
                chat_id: cid,
                thread_id: tid,
                session_id: sid,
                cwd,
                extra_dirs,
                verbosity: Verbosity::from_str(&verb_s).unwrap_or(default_verbosity),
                table_mode: TableMode::from_str(&tbl_s).unwrap_or(default_table_mode),
                permission_policy: PermissionPolicy::from_str(&pol_s).unwrap_or(default_policy),
                last_prompt_json: last_p,
                topic_name,
                topic_name_implicit,
                updated_at: updated,
            });
        }

        let now = Utc::now().to_rfc3339();
        let extra_json = serde_json::to_string(default_extra_dirs)?;
        conn.execute(
            "INSERT INTO bindings (chat_id, thread_id, session_id, cwd, extra_dirs_json, verbosity, table_mode, permission_policy, last_prompt_json, topic_name, topic_name_implicit, updated_at)
             VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, NULL, NULL, 0, ?8)",
            params![
                chat_id,
                thread_id,
                default_cwd,
                extra_json,
                default_verbosity.as_str(),
                default_table_mode.as_str(),
                default_policy.as_str(),
                now
            ],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;

        Ok(BindingRecord {
            chat_id,
            thread_id,
            session_id: None,
            cwd: default_cwd.to_owned(),
            extra_dirs: default_extra_dirs.to_vec(),
            verbosity: default_verbosity,
            table_mode: default_table_mode,
            permission_policy: default_policy,
            last_prompt_json: None,
            topic_name: None,
            topic_name_implicit: false,
            updated_at: now,
        })
    }

    pub fn save_binding(&self, record: &BindingRecord) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let now = Utc::now().to_rfc3339();
        let extra_json = serde_json::to_string(&record.extra_dirs)?;
        let implicit_int = i64::from(record.topic_name_implicit);
        conn.execute(
            "INSERT INTO bindings (chat_id, thread_id, session_id, cwd, extra_dirs_json, verbosity, table_mode, permission_policy, last_prompt_json, topic_name, topic_name_implicit, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(chat_id, thread_id) DO UPDATE SET
                 session_id = excluded.session_id,
                 cwd = excluded.cwd,
                 extra_dirs_json = excluded.extra_dirs_json,
                 verbosity = excluded.verbosity,
                 table_mode = excluded.table_mode,
                 permission_policy = excluded.permission_policy,
                 last_prompt_json = excluded.last_prompt_json,
                 topic_name = excluded.topic_name,
                 topic_name_implicit = excluded.topic_name_implicit,
                 updated_at = excluded.updated_at",
            params![
                record.chat_id,
                record.thread_id,
                record.session_id,
                record.cwd,
                extra_json,
                record.verbosity.as_str(),
                record.table_mode.as_str(),
                record.permission_policy.as_str(),
                record.last_prompt_json,
                record.topic_name,
                implicit_int,
                now
            ],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn delete_binding(&self, chat_id: i64, thread_id: i64) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "DELETE FROM bindings WHERE chat_id = ?1 AND thread_id = ?2",
            params![chat_id, thread_id],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn clear_all_session_ids(&self) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute("UPDATE bindings SET session_id = NULL", [])
            .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_message(
        &self,
        chat_id: i64,
        thread_id: i64,
        message_id: i64,
        sender_role: &str,
        text_content: &str,
        media_summary: &str,
        file_paths: &[String],
    ) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let now = Utc::now().to_rfc3339();
        let files_json = serde_json::to_string(file_paths)?;
        conn.execute(
            "INSERT INTO message_history (chat_id, thread_id, message_id, sender_role, text_content, media_summary, file_paths_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(chat_id, message_id) DO UPDATE SET
                 text_content = excluded.text_content,
                 media_summary = excluded.media_summary,
                 file_paths_json = excluded.file_paths_json",
            params![
                chat_id,
                thread_id,
                message_id,
                sender_role,
                text_content,
                media_summary,
                files_json,
                now
            ],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_message(
        &self,
        chat_id: i64,
        message_id: i64,
    ) -> Result<Option<StoredMessage>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let row = conn
            .query_row(
                "SELECT chat_id, thread_id, message_id, sender_role, text_content, media_summary, file_paths_json, created_at
                 FROM message_history WHERE chat_id = ?1 AND message_id = ?2",
                params![chat_id, message_id],
                |r| {
                    let files_json: String = r.get(6)?;
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        files_json,
                        r.get::<_, String>(7)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| AppError::Storage(e.to_string()))?;

        Ok(row.map(
            |(cid, tid, mid, role, text, media, files_json, ts)| StoredMessage {
                chat_id: cid,
                thread_id: tid,
                message_id: mid,
                sender_role: role,
                text_content: text,
                media_summary: media,
                file_paths: serde_json::from_str(&files_json).unwrap_or_default(),
                created_at: ts,
            },
        ))
    }

    pub fn record_audit(
        &self,
        user_id: i64,
        chat_id: i64,
        event_type: &str,
        detail: &str,
    ) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO audit_log (ts, user_id, chat_id, event_type, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![now, user_id, chat_id, event_type, detail],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn recent_audit(&self, limit: usize) -> Result<Vec<AuditEntry>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn
            .prepare(
                "SELECT id, ts, user_id, chat_id, event_type, detail FROM audit_log ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(AuditEntry {
                    id: r.get(0)?,
                    ts: r.get(1)?,
                    user_id: r.get(2)?,
                    chat_id: r.get(3)?,
                    event_type: r.get(4)?,
                    detail: r.get(5)?,
                })
            })
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(|e| AppError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn get_last_update_id(&self) -> Result<Option<i64>, AppError> {
        let val = self.get_state("last_update_id")?;
        Ok(val.and_then(|s| s.parse::<i64>().ok()))
    }

    pub fn set_last_update_id(&self, update_id: i64) -> Result<(), AppError> {
        self.set_state("last_update_id", &update_id.to_string())
    }

    pub fn get_state(&self, key: &str) -> Result<Option<String>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.query_row(
            "SELECT value FROM bot_state WHERE key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| AppError::Storage(e.to_string()))
    }

    pub fn set_state(&self, key: &str, value: &str) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "INSERT INTO bot_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }
}

fn ensure_binding_column(conn: &Connection, col: &str, col_def: &str) -> Result<(), AppError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(bindings)")
        .map_err(|e| AppError::Storage(e.to_string()))?;
    let names: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| AppError::Storage(e.to_string()))?
        .filter_map(Result::ok)
        .collect();
    if !names.iter().any(|n| n == col) {
        let sql = format!("ALTER TABLE bindings ADD COLUMN {col} {col_def}");
        conn.execute(&sql, [])
            .map_err(|e| AppError::Storage(e.to_string()))?;
    }
    Ok(())
}
