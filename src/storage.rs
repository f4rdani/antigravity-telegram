use crate::config::{PermissionPolicy, TableMode, Verbosity};
use crate::error::AppError;
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Row, params};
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
    pub auto_delete_secs: Option<u64>,
    pub max_messages_per_topic: Option<usize>,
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
             PRAGMA busy_timeout=5000;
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
                 auto_delete_secs INTEGER,
                 max_messages_per_topic INTEGER,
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
             CREATE TABLE IF NOT EXISTS topic_messages (
                 chat_id INTEGER NOT NULL,
                 thread_id INTEGER NOT NULL,
                 message_id INTEGER NOT NULL,
                 sender_role TEXT NOT NULL,
                 is_ephemeral INTEGER NOT NULL DEFAULT 0,
                 created_at_epoch INTEGER NOT NULL,
                 PRIMARY KEY (chat_id, thread_id, message_id)
             );
             CREATE INDEX IF NOT EXISTS idx_topic_messages_order
                 ON topic_messages (chat_id, thread_id, message_id ASC);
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
             );
             CREATE TABLE IF NOT EXISTS seen_updates (
                 update_id INTEGER PRIMARY KEY,
                 seen_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_seen_updates_at ON seen_updates (seen_at ASC);",
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;

        ensure_binding_column(&conn, "topic_name", "TEXT")?;
        ensure_binding_column(&conn, "topic_name_implicit", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_binding_column(&conn, "auto_delete_secs", "INTEGER")?;
        ensure_binding_column(&conn, "max_messages_per_topic", "INTEGER")?;

        let backfilled: Option<String> = conn
            .query_row(
                "SELECT value FROM bot_state WHERE key = 'topic_messages_backfilled_v1'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        if backfilled.is_none() {
            let tm_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM topic_messages", [], |r| r.get(0))
                .map_err(|e| AppError::Storage(e.to_string()))?;
            if tm_count == 0 {
                conn.execute_batch(
                    "INSERT OR IGNORE INTO topic_messages
                         (chat_id, thread_id, message_id, sender_role, is_ephemeral, created_at_epoch)
                     SELECT chat_id, thread_id, message_id, sender_role, 0,
                            COALESCE(CAST(strftime('%s', created_at) AS INTEGER), 0)
                     FROM message_history
                     WHERE message_id > 0 AND NOT (thread_id > 0 AND message_id = thread_id);
                     INSERT OR IGNORE INTO bot_state (key, value)
                     VALUES ('topic_messages_backfilled_v1', '1');",
                )
                .map_err(|e| AppError::Storage(e.to_string()))?;
            } else {
                conn.execute(
                    "INSERT OR IGNORE INTO bot_state (key, value) VALUES ('topic_messages_backfilled_v1', '1')",
                    [],
                )
                .map_err(|e| AppError::Storage(e.to_string()))?;
            }
        }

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
                "SELECT chat_id, thread_id, session_id, cwd, extra_dirs_json, verbosity, table_mode, permission_policy, last_prompt_json, topic_name, topic_name_implicit, auto_delete_secs, max_messages_per_topic, updated_at
                 FROM bindings WHERE chat_id = ?1 AND thread_id = ?2",
                params![chat_id, thread_id],
                |row| row_to_binding(row, default_verbosity, default_table_mode, default_policy),
            )
            .optional()
            .map_err(|e| AppError::Storage(e.to_string()))?;

        if let Some(record) = existing {
            return Ok(record);
        }

        let now = Utc::now().to_rfc3339();
        let extra_json = serde_json::to_string(default_extra_dirs)?;
        conn.execute(
            "INSERT INTO bindings (chat_id, thread_id, session_id, cwd, extra_dirs_json, verbosity, table_mode, permission_policy, last_prompt_json, topic_name, topic_name_implicit, auto_delete_secs, max_messages_per_topic, updated_at)
             VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, NULL, NULL, 0, NULL, NULL, ?8)",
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
            auto_delete_secs: None,
            max_messages_per_topic: None,
            updated_at: now,
        })
    }

    pub fn list_bindings_for_chat(
        &self,
        chat_id: i64,
        default_verbosity: Verbosity,
        default_table_mode: TableMode,
        default_policy: PermissionPolicy,
    ) -> Result<Vec<BindingRecord>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn
            .prepare(
                "SELECT chat_id, thread_id, session_id, cwd, extra_dirs_json, verbosity, table_mode, permission_policy, last_prompt_json, topic_name, topic_name_implicit, auto_delete_secs, max_messages_per_topic, updated_at
                 FROM bindings WHERE chat_id = ?1
                 ORDER BY (thread_id = 0) DESC, updated_at DESC",
            )
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![chat_id], |row| {
                row_to_binding(row, default_verbosity, default_table_mode, default_policy)
            })
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| AppError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn save_binding(&self, record: &BindingRecord) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let now = Utc::now().to_rfc3339();
        let extra_json = serde_json::to_string(&record.extra_dirs)?;
        let implicit_int = i64::from(record.topic_name_implicit);
        let auto_del_int = record.auto_delete_secs.and_then(|v| i64::try_from(v).ok());
        let max_msgs_int = record
            .max_messages_per_topic
            .and_then(|v| i64::try_from(v).ok());
        conn.execute(
            "INSERT INTO bindings (chat_id, thread_id, session_id, cwd, extra_dirs_json, verbosity, table_mode, permission_policy, last_prompt_json, topic_name, topic_name_implicit, auto_delete_secs, max_messages_per_topic, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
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
                 auto_delete_secs = excluded.auto_delete_secs,
                 max_messages_per_topic = excluded.max_messages_per_topic,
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
                auto_del_int,
                max_msgs_int,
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

    pub fn record_topic_message(
        &self,
        chat_id: i64,
        thread_id: i64,
        message_id: i64,
        sender_role: &str,
        is_ephemeral: bool,
    ) -> Result<(), AppError> {
        if message_id <= 0 || (thread_id > 0 && message_id == thread_id) {
            return Ok(());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let now_epoch = Utc::now().timestamp();
        let eph_int = i64::from(is_ephemeral);
        conn.execute(
            "INSERT INTO topic_messages (chat_id, thread_id, message_id, sender_role, is_ephemeral, created_at_epoch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(chat_id, thread_id, message_id) DO UPDATE SET
                 sender_role = excluded.sender_role,
                 is_ephemeral = excluded.is_ephemeral",
            params![chat_id, thread_id, message_id, sender_role, eph_int, now_epoch],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn mark_topic_message_permanent(
        &self,
        chat_id: i64,
        thread_id: i64,
        message_id: i64,
    ) -> Result<(), AppError> {
        if message_id <= 0 {
            return Ok(());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "UPDATE topic_messages SET is_ephemeral = 0
             WHERE chat_id = ?1 AND thread_id = ?2 AND message_id = ?3",
            params![chat_id, thread_id, message_id],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn remove_topic_messages(
        &self,
        chat_id: i64,
        thread_id: i64,
        message_ids: &[i64],
    ) -> Result<(), AppError> {
        if message_ids.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let tx = conn
            .transaction()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        {
            let mut stmt = tx
                .prepare("DELETE FROM topic_messages WHERE chat_id = ?1 AND thread_id = ?2 AND message_id = ?3")
                .map_err(|e| AppError::Storage(e.to_string()))?;
            for &mid in message_ids {
                stmt.execute(params![chat_id, thread_id, mid])
                    .map_err(|e| AppError::Storage(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn clear_topic_messages(&self, chat_id: i64, thread_id: i64) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "DELETE FROM topic_messages WHERE chat_id = ?1 AND thread_id = ?2",
            params![chat_id, thread_id],
        )
        .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn count_topic_messages(&self, chat_id: i64, thread_id: i64) -> Result<usize, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM topic_messages
                 WHERE chat_id = ?1 AND thread_id = ?2 AND is_ephemeral = 0",
                params![chat_id, thread_id],
                |r| r.get(0),
            )
            .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(usize::try_from(count.max(0)).unwrap_or(0))
    }

    pub fn pop_excess_topic_messages(
        &self,
        chat_id: i64,
        thread_id: i64,
        limit: usize,
    ) -> Result<Vec<i64>, AppError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let tx = conn
            .transaction()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let ids: Vec<i64> = {
            let mut stmt = tx
                .prepare(
                    "SELECT message_id FROM topic_messages
                     WHERE chat_id = ?1 AND thread_id = ?2 AND is_ephemeral = 0
                       AND (?2 = 0 OR message_id != ?2)
                     ORDER BY message_id ASC",
                )
                .map_err(|e| AppError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![chat_id, thread_id], |r| r.get::<_, i64>(0))
                .map_err(|e| AppError::Storage(e.to_string()))?;
            let mut collected = Vec::new();
            for item in rows {
                collected.push(item.map_err(|e| AppError::Storage(e.to_string()))?);
            }
            collected
        };
        if ids.len() <= limit {
            return Ok(Vec::new());
        }
        let excess = ids[..ids.len() - limit].to_vec();
        {
            let mut del = tx
                .prepare("DELETE FROM topic_messages WHERE chat_id = ?1 AND thread_id = ?2 AND message_id = ?3")
                .map_err(|e| AppError::Storage(e.to_string()))?;
            for &mid in &excess {
                del.execute(params![chat_id, thread_id, mid])
                    .map_err(|e| AppError::Storage(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(excess)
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

    pub fn mark_update_seen(&self, update_id: i64, now_epoch: i64) -> Result<bool, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO seen_updates (update_id, seen_at) VALUES (?1, ?2)",
                params![update_id, now_epoch],
            )
            .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(inserted == 1)
    }

    pub fn prune_seen_updates(&self, older_than_epoch: i64) -> Result<usize, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let deleted = conn
            .execute(
                "DELETE FROM seen_updates WHERE seen_at < ?1",
                params![older_than_epoch],
            )
            .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(deleted)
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

fn row_to_binding(
    row: &Row<'_>,
    default_verbosity: Verbosity,
    default_table_mode: TableMode,
    default_policy: PermissionPolicy,
) -> rusqlite::Result<BindingRecord> {
    let extra_json: String = row.get(4)?;
    let verb_s: String = row.get(5)?;
    let tbl_s: String = row.get(6)?;
    let pol_s: String = row.get(7)?;
    let extra_dirs: Vec<String> = serde_json::from_str(&extra_json).unwrap_or_default();
    let auto_del = row
        .get::<_, Option<i64>>(11)?
        .and_then(|v| u64::try_from(v).ok());
    let max_msgs = row
        .get::<_, Option<i64>>(12)?
        .and_then(|v| usize::try_from(v).ok());
    Ok(BindingRecord {
        chat_id: row.get(0)?,
        thread_id: row.get(1)?,
        session_id: row.get(2)?,
        cwd: row.get(3)?,
        extra_dirs,
        verbosity: Verbosity::from_str(&verb_s).unwrap_or(default_verbosity),
        table_mode: TableMode::from_str(&tbl_s).unwrap_or(default_table_mode),
        permission_policy: PermissionPolicy::from_str(&pol_s).unwrap_or(default_policy),
        last_prompt_json: row.get(8)?,
        topic_name: row.get(9)?,
        topic_name_implicit: row.get::<_, i64>(10)? != 0,
        auto_delete_secs: auto_del,
        max_messages_per_topic: max_msgs,
        updated_at: row.get(13)?,
    })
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
