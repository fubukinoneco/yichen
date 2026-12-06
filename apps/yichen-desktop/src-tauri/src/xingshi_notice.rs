use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) const XINGSHI_NOTICE_OPERATION: &str = "beichen.xingshi.notice";
const MAX_PENDING: usize = 128;
const MAX_IDENTITIES: usize = 65_536;
const MAX_PAYLOAD_BYTES: usize = 65_536;
const RETRY_DELAY: Duration = Duration::from_secs(30);
const PERMANENT_INVALID_NOTICE: &str = "beichen.xingshi.notice_invalid";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiNotice {
    pub schema_version: u8,
    pub kind: String,
    pub notice_id: String,
    pub source_id: String,
    pub actor_id: String,
    pub workspace_id: String,
    pub recorded_at_unix_ms: u64,
    pub data: Value,
}

impl XingshiNotice {
    pub(crate) fn new(
        kind: &str,
        source_id: String,
        actor_id: String,
        workspace_id: String,
        recorded_at_unix_ms: u64,
        data: Value,
    ) -> Result<Self, &'static str> {
        if !matches!(kind, "formal_failed" | "repair_completed" | "task_boundary_start" | "task_boundary_end")
            || source_id.is_empty()
            || source_id.len() > 256
            || actor_id.is_empty()
            || workspace_id.is_empty()
            || actor_id.len() > 160
            || workspace_id.len() > 160
            || [&source_id, &actor_id, &workspace_id]
                .iter()
                .any(|value| value.chars().any(|c| c.is_whitespace() || c.is_control()))
            || recorded_at_unix_ms == 0
            || recorded_at_unix_ms > 253_402_300_799_000
            || !data.is_object()
        {
            return Err("xingshi.notice_invalid");
        }
        if matches!(kind, "task_boundary_start" | "task_boundary_end") {
            let (_, _, phase, outcome) = boundary_source_parts(&source_id)
                .ok_or("xingshi.notice_invalid")?;
            if kind != format!("task_boundary_{phase}")
                || (phase == "start" && outcome != "1")
                || (phase == "end" && (outcome.len() != 64 || !outcome.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())))
            {
                return Err("xingshi.notice_invalid");
            }
        }
        let identity = format!("{kind}\0{actor_id}\0{workspace_id}\0{source_id}");
        let notice = Self {
            schema_version: 1,
            kind: kind.to_owned(),
            notice_id: format!("{:x}", Sha256::digest(identity.as_bytes())),
            source_id,
            actor_id,
            workspace_id,
            recorded_at_unix_ms,
            data,
        };
        notice.encoded()?;
        Ok(notice)
    }

    fn encoded(&self) -> Result<String, &'static str> {
        let value = serde_json::to_string(self).map_err(|_| "xingshi.notice_invalid")?;
        if value.len() > MAX_PAYLOAD_BYTES {
            return Err("xingshi.notice_too_large");
        }
        Ok(value)
    }

    fn boundary_start_notice_id(&self) -> Option<String> {
        if self.kind != "task_boundary_end" {
            return None;
        }
        let (run, generation, _, _) = boundary_source_parts(&self.source_id)?;
        let source = format!("{run}:{generation}:start:1");
        let identity = format!("task_boundary_start\0{}\0{}\0{source}", self.actor_id, self.workspace_id);
        Some(format!("{:x}", Sha256::digest(identity.as_bytes())))
    }

    fn boundary_terminal_state(&self) -> Option<&str> {
        (self.kind == "task_boundary_end").then(||
            self.data.get("task_outcome").and_then(Value::as_str)
                .or_else(|| self.data.get("state").and_then(Value::as_str))
        ).flatten()
    }
}

fn boundary_source_parts(source: &str) -> Option<(&str, u64, &str, &str)> {
    let mut parts = source.rsplitn(4, ':');
    let version = parts.next()?;
    let phase = parts.next()?;
    let generation = parts.next()?.parse().ok()?;
    let run = parts.next()?;
    if run.is_empty() || generation == 0 || !matches!(phase, "start" | "end") {
        return None;
    }
    Some((run, generation, phase, version))
}

struct PendingNotice {
    notice: XingshiNotice,
    ready: bool,
    next_attempt: Instant,
    attempts: u64,
    last_error: Option<String>,
}

struct NoticeInner {
    connection: Connection,
    // None is a compact delivery tombstone, never another executable task.
    notices: BTreeMap<String, Option<PendingNotice>>,
    pending_ids: BTreeSet<String>,
    last_error: Option<String>,
    last_boundary_observation_error: Option<(String, String, String, String)>,
    cleanup_cursors: BTreeMap<(String, String), String>,
    boundary_activation_unix_ms: u64,
    boundary_scan_cursors: BTreeMap<(String, String), (u64, String)>,
}

pub(crate) struct XingshiNoticeOutbox {
    inner: Mutex<NoticeInner>,
}

impl XingshiNoticeOutbox {
    pub(crate) fn open(root: &Path) -> Result<Self, &'static str> {
        std::fs::create_dir_all(root).map_err(|_| "xingshi.notice_store_unavailable")?;
        let connection = Connection::open(root.join("terminal-notices.sqlite3"))
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        connection
            .busy_timeout(Duration::from_millis(200))
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=DELETE;
                 PRAGMA synchronous=FULL;
                 PRAGMA auto_vacuum=INCREMENTAL;
                 PRAGMA max_page_count=8192;
                 CREATE TABLE IF NOT EXISTS terminal_notices (
                   notice_id TEXT PRIMARY KEY,
                   owner_id TEXT NOT NULL,
                   workspace_id TEXT NOT NULL,
                   source_id TEXT NOT NULL,
                   kind TEXT NOT NULL,
                   terminal_state TEXT,
                   payload TEXT,
                   notification_run_id TEXT,
                   ready INTEGER NOT NULL DEFAULT 1 CHECK (ready IN (0, 1)),
                   CHECK ((payload IS NULL) = (notification_run_id IS NOT NULL))
                 );
                 CREATE TABLE IF NOT EXISTS notice_metadata (
                   key TEXT PRIMARY KEY,
                   value INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS boundary_scan_cursors (
                   owner_id TEXT NOT NULL,
                   workspace_id TEXT NOT NULL,
                   created_at_unix_ms INTEGER NOT NULL,
                   run_id TEXT NOT NULL,
                   PRIMARY KEY(owner_id, workspace_id)
                 );",
            )
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        let has_terminal_state = {
            let mut statement = connection.prepare("PRAGMA table_info(terminal_notices)")
                .map_err(|_| "xingshi.notice_store_unavailable")?;
            let columns = statement.query_map([], |row| row.get::<_, String>(1))
                .map_err(|_| "xingshi.notice_store_unavailable")?;
            columns.collect::<Result<Vec<_>, _>>().map_err(|_| "xingshi.notice_store_unavailable")?
                .iter().any(|name| name == "terminal_state")
        };
        if !has_terminal_state {
            connection.execute("ALTER TABLE terminal_notices ADD COLUMN terminal_state TEXT", [])
                .map_err(|_| "xingshi.notice_store_write_failed")?;
        }
        let opened_at = SystemTime::now().duration_since(UNIX_EPOCH)
            .map_err(|_| "xingshi.notice_store_unavailable")?.as_millis();
        let opened_at = u64::try_from(opened_at).map_err(|_| "xingshi.notice_store_unavailable")?;
        connection.execute(
            "INSERT OR IGNORE INTO notice_metadata(key, value) VALUES('boundary_activation_unix_ms', ?1)",
            [opened_at],
        ).map_err(|_| "xingshi.notice_store_write_failed")?;
        let boundary_activation_unix_ms: u64 = connection.query_row(
            "SELECT value FROM notice_metadata WHERE key='boundary_activation_unix_ms'", [], |row| row.get(0),
        ).map_err(|_| "xingshi.notice_store_invalid")?;
        if boundary_activation_unix_ms == 0 || boundary_activation_unix_ms > 253_402_300_799_000 {
            return Err("xingshi.notice_store_invalid");
        }
        let mut boundary_scan_cursors = BTreeMap::new();
        {
            let mut statement = connection.prepare(
                "SELECT owner_id, workspace_id, created_at_unix_ms, run_id FROM boundary_scan_cursors",
            ).map_err(|_| "xingshi.notice_store_unavailable")?;
            let rows = statement.query_map([], |row| Ok((
                row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, u64>(2)?, row.get::<_, String>(3)?,
            ))).map_err(|_| "xingshi.notice_store_unavailable")?;
            for row in rows {
                let (owner, workspace, created_at, run) = row.map_err(|_| "xingshi.notice_store_invalid")?;
                if owner.is_empty() || workspace.is_empty() || run.is_empty() || created_at == 0 {
                    return Err("xingshi.notice_store_invalid");
                }
                boundary_scan_cursors.insert((owner, workspace), (created_at, run));
            }
        }
        // A previous host cannot finish its asynchronous operation after its
        // owner has exited. Report the reserved, explicitly unknown outcome;
        // this does not resume that operation or infer whether it had effects.
        connection
            .execute("UPDATE terminal_notices SET ready=1 WHERE ready=0", [])
            .map_err(|_| "xingshi.notice_store_write_failed")?;
        let mut notices = BTreeMap::new();
        {
            let mut statement = connection
                .prepare(
                    "SELECT notice_id, owner_id, workspace_id, source_id, kind,
                            payload, notification_run_id, ready, terminal_state
                     FROM terminal_notices",
                )
                .map_err(|_| "xingshi.notice_store_unavailable")?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, Option<String>>(8)?,
                    ))
                })
                .map_err(|_| "xingshi.notice_store_unavailable")?;
            for row in rows {
                let (id, owner, workspace, source, kind, payload, notification_run_id, ready, terminal_state) =
                    row.map_err(|_| "xingshi.notice_store_unavailable")?;
                if notices.len() >= MAX_IDENTITIES {
                    return Err("xingshi.notice_store_full");
                }
                let checked_identity = XingshiNotice::new(
                    &kind,
                    source.clone(),
                    owner.clone(),
                    workspace.clone(),
                    1,
                    Value::Object(Default::default()),
                )
                .map_err(|_| "xingshi.notice_store_invalid")?;
                if id != checked_identity.notice_id || ready != 1 {
                    return Err("xingshi.notice_store_invalid");
                }
                if kind == "task_boundary_end" && !matches!(terminal_state.as_deref(), Some("completed" | "completed_noop" | "failed" | "cancelled")) {
                    return Err("xingshi.notice_store_invalid");
                }
                let pending = match payload {
                    None => {
                        if notification_run_id
                            .as_deref()
                            .is_none_or(|run_id| run_id.is_empty() || run_id.len() > 160)
                        {
                            return Err("xingshi.notice_store_invalid");
                        }
                        None
                    }
                    Some(payload) => {
                        if notification_run_id.is_some() {
                            return Err("xingshi.notice_store_invalid");
                        }
                        if payload.len() > MAX_PAYLOAD_BYTES {
                            return Err("xingshi.notice_store_invalid");
                        }
                        let notice: XingshiNotice = serde_json::from_str(&payload)
                            .map_err(|_| "xingshi.notice_store_invalid")?;
                        let checked = XingshiNotice::new(
                            &notice.kind,
                            notice.source_id.clone(),
                            notice.actor_id.clone(),
                            notice.workspace_id.clone(),
                            notice.recorded_at_unix_ms,
                            notice.data.clone(),
                        )
                        .map_err(|_| "xingshi.notice_store_invalid")?;
                        if checked.notice_id != id
                            || notice.notice_id != id
                            || notice.schema_version != 1
                            || notice.actor_id != owner
                            || notice.workspace_id != workspace
                            || notice.source_id != source
                            || notice.kind != kind
                            || (kind == "task_boundary_end" && notice.boundary_terminal_state() != terminal_state.as_deref())
                        {
                            return Err("xingshi.notice_store_invalid");
                        }
                        Some(PendingNotice {
                            notice,
                            ready: true,
                            next_attempt: Instant::now(),
                            attempts: 0,
                            last_error: None,
                        })
                    }
                };
                notices.insert(id, pending);
            }
        }
        if notices.values().filter(|row| row.is_some()).count() > MAX_PENDING {
            return Err("xingshi.notice_store_full");
        }
        let pending_ids = notices
            .iter()
            .filter(|(_, row)| row.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        Ok(Self {
            inner: Mutex::new(NoticeInner {
                connection,
                notices,
                pending_ids,
                last_error: None,
                last_boundary_observation_error: None,
                cleanup_cursors: BTreeMap::new(),
                boundary_activation_unix_ms,
                boundary_scan_cursors,
            }),
        })
    }

    pub(crate) fn enqueue(&self, notice: XingshiNotice) -> Result<(), &'static str> {
        self.insert(notice, true)
    }

    pub(crate) fn reserve_repair(&self, notice: XingshiNotice) -> Result<(), &'static str> {
        if notice.kind != "repair_completed" {
            return Err("xingshi.notice_invalid");
        }
        self.insert(notice, false)
    }

    fn insert(&self, notice: XingshiNotice, ready: bool) -> Result<(), &'static str> {
        if notice.kind == "task_boundary_end" && !matches!(notice.data.get("state").and_then(Value::as_str), Some("completed" | "completed_noop" | "failed" | "cancelled")) {
            return Err("xingshi.notice_invalid");
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        if inner.notices.contains_key(&notice.notice_id) {
            if !ready {
                return Err("xingshi.notice_operation_already_reserved");
            }
            return Ok(());
        }
        if let Some(start_id) = notice.boundary_start_notice_id() {
            if !inner.notices.contains_key(&start_id) {
                return Err("xingshi.notice_boundary_start_missing");
            }
        }
        if inner.notices.len() >= MAX_IDENTITIES || inner.pending_ids.len() >= MAX_PENDING {
            inner.last_error = Some("xingshi.notice_store_full".to_owned());
            return Err("xingshi.notice_store_full");
        }
        let payload = notice.encoded()?;
        inner.connection.execute(
            "INSERT INTO terminal_notices (notice_id, owner_id, workspace_id, payload, source_id, kind, ready, terminal_state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![notice.notice_id, notice.actor_id, notice.workspace_id, payload, notice.source_id, notice.kind, ready,
                notice.boundary_terminal_state()],
        ).map_err(|_| "xingshi.notice_store_write_failed")?;
        inner.pending_ids.insert(notice.notice_id.clone());
        inner.notices.insert(
            notice.notice_id.clone(),
            Some(PendingNotice {
                notice,
                ready,
                next_attempt: Instant::now(),
                attempts: 0,
                last_error: None,
            }),
        );
        Ok(())
    }

    pub(crate) fn complete_repair(&self, notice: XingshiNotice) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        let pending = inner
            .notices
            .get(&notice.notice_id)
            .and_then(Option::as_ref)
            .ok_or("xingshi.notice_operation_not_reserved")?;
        if pending.ready
            || pending.notice.kind != "repair_completed"
            || pending.notice.actor_id != notice.actor_id
            || pending.notice.workspace_id != notice.workspace_id
        {
            return Err("xingshi.notice_operation_not_reserved");
        }
        let payload = notice.encoded()?;
        let changed = inner
            .connection
            .execute(
                "UPDATE terminal_notices SET payload=?2, ready=1 WHERE notice_id=?1 AND ready=0",
                params![notice.notice_id, payload],
            )
            .map_err(|_| "xingshi.notice_store_write_failed")?;
        if changed != 1 {
            return Err("xingshi.notice_store_invalid");
        }
        inner.notices.insert(
            notice.notice_id.clone(),
            Some(PendingNotice {
                notice,
                ready: true,
                next_attempt: Instant::now(),
                attempts: 0,
                last_error: None,
            }),
        );
        Ok(())
    }

    pub(crate) fn begin_repair_effects(
        &self,
        notice_id: &str,
        activation_id: Option<&str>,
    ) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        let pending = inner
            .notices
            .get(notice_id)
            .and_then(Option::as_ref)
            .filter(|row| !row.ready && row.notice.kind == "repair_completed")
            .ok_or("xingshi.notice_operation_not_reserved")?;
        let mut notice = pending.notice.clone();
        notice.data["activation_id"] = serde_json::json!(activation_id);
        notice.data["effect_state"] = serde_json::json!("unknown_after_host_restart");
        notice.data["error_code"] =
            serde_json::json!("xingshi.formal.basic_store.recovery_interrupted");
        let payload = notice.encoded()?;
        let changed = inner
            .connection
            .execute(
                "UPDATE terminal_notices SET payload=?2 WHERE notice_id=?1 AND ready=0",
                params![notice_id, payload],
            )
            .map_err(|_| "xingshi.notice_store_write_failed")?;
        if changed != 1 {
            return Err("xingshi.notice_store_invalid");
        }
        if let Some(Some(pending)) = inner.notices.get_mut(notice_id) {
            pending.notice = notice;
        }
        Ok(())
    }

    pub(crate) fn due(
        &self,
        actor: &str,
        workspace: &str,
    ) -> Result<Option<XingshiNotice>, &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        let now = Instant::now();
        let due_id = inner
            .pending_ids
            .iter()
            .filter(|id| {
                inner
                    .notices
                    .get(*id)
                    .and_then(Option::as_ref)
                    .is_some_and(|pending| {
                        pending.ready
                            && pending.last_error.as_deref() != Some(PERMANENT_INVALID_NOTICE)
                            && pending.notice.actor_id == actor
                            && pending.notice.workspace_id == workspace
                            && pending.next_attempt <= now
                            && pending.notice.boundary_start_notice_id().is_none_or(|start_id| {
                                inner.notices.get(&start_id).is_some_and(Option::is_none)
                            })
                    })
            })
            .min_by_key(|id| {
                let pending = inner.notices.get(*id).and_then(Option::as_ref);
                let boundary = pending.filter(|pending| matches!(pending.notice.kind.as_str(), "task_boundary_start" | "task_boundary_end"));
                (boundary.map_or(0, |pending| pending.notice.recorded_at_unix_ms), (*id).clone())
            })
            .cloned();
        let pending = due_id
            .and_then(|id| inner.notices.get_mut(&id))
            .and_then(Option::as_mut);
        // Empty/idle maintenance is memory-only; no file or PG polling.
        Ok(pending.map(|pending| {
            pending.next_attempt = now + RETRY_DELAY;
            pending.attempts = pending.attempts.saturating_add(1);
            pending.notice.clone()
        }))
    }

    pub(crate) fn acknowledge(
        &self,
        notice: &XingshiNotice,
        run_id: &str,
    ) -> Result<(), &'static str> {
        if run_id.is_empty() || run_id.len() > 160 {
            return Err("xingshi.notice_ack_invalid");
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        let row = inner
            .notices
            .get(&notice.notice_id)
            .ok_or("xingshi.notice_ack_invalid")?;
        let Some(pending) = row else {
            return Ok(());
        };
        if !pending.ready
            || pending.notice.actor_id != notice.actor_id
            || pending.notice.workspace_id != notice.workspace_id
            || pending.notice.source_id != notice.source_id
            || pending.notice.kind != notice.kind
        {
            return Err("xingshi.notice_ack_invalid");
        }
        let changed = inner
            .connection
            .execute(
                "UPDATE terminal_notices SET payload=NULL, notification_run_id=?2
             WHERE notice_id=?1 AND owner_id=?3 AND workspace_id=?4",
                params![
                    notice.notice_id,
                    run_id,
                    notice.actor_id,
                    notice.workspace_id
                ],
            )
            .map_err(|_| "xingshi.notice_store_write_failed")?;
        if changed != 1 {
            return Err("xingshi.notice_store_invalid");
        }
        inner.notices.insert(notice.notice_id.clone(), None);
        inner.pending_ids.remove(&notice.notice_id);
        // Full payloads are removed at ACK. Only bounded deduplication metadata
        // survives; forgetting it would resurrect old failed-chain alerts.
        // ACK already committed above; compaction is best-effort hygiene and
        // must not make the caller retry an accepted notification.
        let _ = inner
            .connection
            .execute_batch("PRAGMA incremental_vacuum(64)");
        Ok(())
    }

    pub(crate) fn boundary_activation_unix_ms(&self) -> Result<u64, &'static str> {
        Ok(self.inner.lock().map_err(|_| "xingshi.notice_store_unavailable")?.boundary_activation_unix_ms)
    }

    pub(crate) fn boundary_scan_cursor(&self, actor: &str, workspace: &str) -> Result<Option<(u64, String)>, &'static str> {
        let inner = self.inner.lock().map_err(|_| "xingshi.notice_store_unavailable")?;
        Ok(inner.boundary_scan_cursors.get(&(actor.to_owned(), workspace.to_owned())).cloned())
    }

    pub(crate) fn set_boundary_scan_cursor(&self, actor: &str, workspace: &str, cursor: Option<(u64, String)>) -> Result<(), &'static str> {
        if actor.is_empty() || workspace.is_empty() || cursor.as_ref().is_some_and(|(time, run)| *time == 0 || run.is_empty() || run.len() > 160) {
            return Err("xingshi.notice_invalid");
        }
        let mut inner = self.inner.lock().map_err(|_| "xingshi.notice_store_unavailable")?;
        let key = (actor.to_owned(), workspace.to_owned());
        if let Some((time, run)) = cursor {
            inner.connection.execute(
                "INSERT INTO boundary_scan_cursors(owner_id, workspace_id, created_at_unix_ms, run_id) VALUES(?1,?2,?3,?4)
                 ON CONFLICT(owner_id, workspace_id) DO UPDATE SET created_at_unix_ms=excluded.created_at_unix_ms, run_id=excluded.run_id",
                params![actor, workspace, time, run],
            ).map_err(|_| "xingshi.notice_store_write_failed")?;
            inner.boundary_scan_cursors.insert(key, (time, run));
        } else {
            inner.connection.execute("DELETE FROM boundary_scan_cursors WHERE owner_id=?1 AND workspace_id=?2", params![actor, workspace])
                .map_err(|_| "xingshi.notice_store_write_failed")?;
            inner.boundary_scan_cursors.remove(&key);
        }
        Ok(())
    }

    pub(crate) fn boundary_unfinished_run_ids(&self, actor: &str, workspace: &str, after_run_id: Option<&str>, limit: usize) -> Result<Vec<String>, &'static str> {
        if limit == 0 || limit > 256 {
            return Err("xingshi.notice_invalid");
        }
        let inner = self.inner.lock().map_err(|_| "xingshi.notice_store_unavailable")?;
        let after_source = after_run_id.map(|run| format!("{run}:~")).unwrap_or_default();
        let mut statement = inner.connection.prepare(
            "SELECT start.source_id FROM terminal_notices AS start
             WHERE start.owner_id=?1 AND start.workspace_id=?2 AND start.kind='task_boundary_start'
               AND start.source_id > ?3 AND NOT EXISTS (
                 SELECT 1 FROM terminal_notices AS finish WHERE finish.owner_id=start.owner_id
                   AND finish.workspace_id=start.workspace_id AND finish.kind='task_boundary_end'
                   AND substr(finish.source_id,1,length(start.source_id)-7)=substr(start.source_id,1,length(start.source_id)-7)
                   AND finish.terminal_state IN ('completed', 'completed_noop')
                   AND finish.notification_run_id IS NOT NULL
               ) ORDER BY start.source_id LIMIT ?4",
        ).map_err(|_| "xingshi.notice_store_unavailable")?;
        let sources = statement.query_map(params![actor, workspace, after_source, limit], |row| row.get::<_, String>(0))
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        let mut runs = BTreeSet::new();
        for source in sources {
            let source = source.map_err(|_| "xingshi.notice_store_invalid")?;
            let (run, _, _, _) = boundary_source_parts(&source).ok_or("xingshi.notice_store_invalid")?;
            runs.insert(run.to_owned());
        }
        Ok(runs.into_iter().collect())
    }

    pub(crate) fn record_error(&self, notice_id: Option<&str>, error: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            let code = if error.len() <= 160
                && error.is_ascii()
                && error
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
            {
                error
            } else {
                "xingshi.notice_delivery_failed"
            };
            inner.last_error = Some(code.to_owned());
            if let Some(Some(pending)) = notice_id.and_then(|id| inner.notices.get_mut(id)) {
                pending.last_error = Some(code.to_owned());
            }
        }
    }

    pub(crate) fn record_boundary_observation_error(&self, actor: &str, workspace: &str, run_id: &str, error: &'static str) {
        if [actor, workspace, run_id, error].iter().any(|value| value.is_empty() || value.len() > 160) {
            return;
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.last_error = Some(error.to_owned());
            inner.last_boundary_observation_error = Some((actor.to_owned(), workspace.to_owned(), run_id.to_owned(), error.to_owned()));
        }
    }

    pub(crate) fn retire_formal_tombstones(
        &self,
        actor: &str,
        workspace: &str,
        still_exists: impl FnOnce(&[String]) -> Result<BTreeSet<String>, &'static str>,
    ) -> Result<usize, &'static str> {
        let scope = (actor.to_owned(), workspace.to_owned());
        let (after, candidates) = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| "xingshi.notice_store_unavailable")?;
            let after = inner
                .cleanup_cursors
                .get(&scope)
                .cloned()
                .unwrap_or_default();
            let rows = {
                let mut query = inner
                    .connection
                    .prepare(
                        "SELECT notice_id, source_id FROM terminal_notices
                     WHERE owner_id=?1 AND workspace_id=?2 AND kind='formal_failed'
                       AND payload IS NULL AND notice_id>?3 ORDER BY notice_id LIMIT 256",
                    )
                    .map_err(|_| "xingshi.notice_store_unavailable")?;
                query
                    .query_map(params![actor, workspace, &after], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|_| "xingshi.notice_store_unavailable")?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| "xingshi.notice_store_unavailable")?
            };
            (after, rows)
        };
        if candidates.is_empty() {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "xingshi.notice_store_unavailable")?;
            if inner
                .cleanup_cursors
                .get(&scope)
                .map(String::as_str)
                .unwrap_or("")
                == after.as_str()
            {
                inner.cleanup_cursors.remove(&scope);
            }
            return Ok(0);
        }
        let sources = candidates
            .iter()
            .map(|(_, source)| source.clone())
            .collect::<Vec<_>>();
        let existing = still_exists(&sources)?;
        let last_candidate = candidates
            .last()
            .map(|(id, _)| id.clone())
            .ok_or("xingshi.notice_store_invalid")?;
        let retired = candidates
            .into_iter()
            .filter(|(_, source)| !existing.contains(source))
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        let mut deleted = Vec::new();
        if !retired.is_empty() {
            let transaction = inner
                .connection
                .transaction()
                .map_err(|_| "xingshi.notice_store_write_failed")?;
            for id in &retired {
                let changed = transaction
                    .execute(
                        "DELETE FROM terminal_notices WHERE notice_id=?1 AND owner_id=?2
                         AND workspace_id=?3 AND kind='formal_failed' AND payload IS NULL",
                        params![id, actor, workspace],
                    )
                    .map_err(|_| "xingshi.notice_store_write_failed")?;
                if changed == 1 {
                    deleted.push(id.clone());
                }
            }
            transaction
                .commit()
                .map_err(|_| "xingshi.notice_store_write_failed")?;
        }
        for id in &deleted {
            inner.notices.remove(id);
        }
        if inner
            .cleanup_cursors
            .get(&scope)
            .map(String::as_str)
            .unwrap_or("")
            == after.as_str()
        {
            inner.cleanup_cursors.insert(scope, last_candidate);
        }
        // Source retirement has already committed. Compaction is storage
        // hygiene and must not turn a successful semantic delete into failure.
        let _ = inner
            .connection
            .execute_batch("PRAGMA incremental_vacuum(64)");
        Ok(deleted.len())
    }

    pub(crate) fn snapshot(&self, actor: &str, workspace: &str) -> Result<Value, &'static str> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.notice_store_unavailable")?;
        let pending = inner
            .notices
            .values()
            .filter_map(Option::as_ref)
            .filter(|row| row.notice.actor_id == actor && row.notice.workspace_id == workspace)
            .map(|row| {
                serde_json::json!({
                    "notice_id": row.notice.notice_id, "kind": row.notice.kind,
                    "source_id": row.notice.source_id, "delivery_attempts": row.attempts,
                    "last_error_code": row.last_error,
                    "delivery_blocked": row.last_error.as_deref() == Some(PERMANENT_INVALID_NOTICE),
                    "state": if row.ready { "pending_delivery" } else { "awaiting_producer" },
                })
            })
            .collect::<Vec<_>>();
        let mut query = inner.connection.prepare(
            "SELECT notice_id, source_id, kind, notification_run_id FROM terminal_notices
             WHERE owner_id=?1 AND workspace_id=?2 AND payload IS NULL ORDER BY rowid DESC LIMIT 32"
        ).map_err(|_| "xingshi.notice_store_unavailable")?;
        let delivered = query.query_map(params![actor, workspace], |row| Ok(serde_json::json!({
            "notice_id": row.get::<_, String>(0)?, "source_id": row.get::<_, String>(1)?,
            "kind": row.get::<_, String>(2)?, "notification_run_id": row.get::<_, String>(3)?,
            "state": "hub_run_accepted",
        }))).map_err(|_| "xingshi.notice_store_unavailable")?
            .collect::<Result<Vec<_>, _>>().map_err(|_| "xingshi.notice_store_unavailable")?;
        Ok(serde_json::json!({
            "schema_version": 1, "pending_count": pending.len(), "pending": pending,
            "last_error_code": inner.last_error, "delivery_ack_means": "hub_run_accepted",
            "last_boundary_observation_error": inner.last_boundary_observation_error.as_ref()
                .filter(|(owner, scope, _, _)| owner == actor && scope == workspace)
                .map(|(_, _, run, code)| serde_json::json!({"formal_run_id": run, "error_code": code})),
            "automatic_task_resume": false,
            "recently_delivered": delivered,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn boundary(phase: &str, outcome: &str, state: &str) -> XingshiNotice {
        XingshiNotice::new(
            &format!("task_boundary_{phase}"), format!("xrun_boundary:1:{phase}:{outcome}"),
            "owner".to_owned(), "workspace".to_owned(), 1,
            if phase == "end" { json!({"state":state}) } else { json!({}) },
        ).expect("boundary notice")
    }

    #[test]
    fn boundary_start_ack_precedes_end_and_retry_success_has_a_distinct_outcome() {
        let root = TestRoot::new();
        let start = boundary("start", "1", "");
        let failed = boundary("end", &"a".repeat(64), "failed");
        let completed = boundary("end", &"b".repeat(64), "completed");
        {
            let outbox = XingshiNoticeOutbox::open(root.path()).expect("open");
            assert_eq!(outbox.enqueue(failed.clone()), Err("xingshi.notice_boundary_start_missing"));
            outbox.enqueue(start.clone()).expect("start");
            outbox.enqueue(failed.clone()).expect("failed");
            assert_eq!(outbox.due("owner", "workspace").expect("due").expect("start due").notice_id, start.notice_id);
            assert!(outbox.due("owner", "workspace").expect("due").is_none());
        }
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("reopen");
        assert_eq!(outbox.due("owner", "workspace").expect("due").expect("replayed start").notice_id, start.notice_id);
        outbox.acknowledge(&start, "notice-start").expect("ack start");
        assert_eq!(outbox.due("owner", "workspace").expect("due").expect("failed due").notice_id, failed.notice_id);
        outbox.acknowledge(&failed, "notice-failed").expect("ack failure");
        assert_eq!(outbox.boundary_unfinished_run_ids("owner", "workspace", None, 8).expect("tracked"), vec!["xrun_boundary"]);
        outbox.enqueue(completed.clone()).expect("genuine retry success");
        assert_eq!(outbox.due("owner", "workspace").expect("due").expect("success due").notice_id, completed.notice_id);
        outbox.acknowledge(&completed, "notice-completed").expect("ack success");
        assert!(outbox.boundary_unfinished_run_ids("owner", "workspace", None, 8).expect("tracked").is_empty());
        assert!(outbox.boundary_unfinished_run_ids("other", "workspace", None, 8).expect("other scope").is_empty());
        drop(outbox);
        let reopened = XingshiNoticeOutbox::open(root.path()).expect("reopen outcomes");
        assert!(reopened.due("owner", "workspace").expect("due").is_none());
    }

    #[test]
    fn committed_failed_tail_is_not_a_full_chain_success_tombstone() {
        let root = TestRoot::new();
        let start = boundary("start", "1", "");
        let mut failed_tail = boundary("end", &"c".repeat(64), "completed");
        failed_tail.data["task_outcome"] = json!("failed");
        {
            let outbox = XingshiNoticeOutbox::open(root.path()).unwrap();
            outbox.enqueue(start.clone()).unwrap();
            outbox.acknowledge(&start, "start-run").unwrap();
            outbox.enqueue(failed_tail.clone()).unwrap();
        }
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("pending tail metadata survives restart");
        outbox.acknowledge(&failed_tail, "failed-tail-run").unwrap();
        assert_eq!(outbox.boundary_unfinished_run_ids("owner", "workspace", None, 8).unwrap(), vec!["xrun_boundary"]);
        let success = boundary("end", &"d".repeat(64), "completed");
        outbox.enqueue(success.clone()).unwrap();
        outbox.acknowledge(&success, "completed-tail-run").unwrap();
        assert!(outbox.boundary_unfinished_run_ids("owner", "workspace", None, 8).unwrap().is_empty());
    }

    #[test]
    fn boundary_activation_and_owner_scan_cursor_survive_host_restart() {
        let root = TestRoot::new();
        let activation;
        {
            let outbox = XingshiNoticeOutbox::open(root.path()).expect("open");
            activation = outbox.boundary_activation_unix_ms().expect("activation");
            assert!(activation > 0);
            outbox.set_boundary_scan_cursor("owner", "workspace", Some((7, "xrun_cursor".to_owned()))).expect("cursor");
        }
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("reopen");
        assert_eq!(outbox.boundary_activation_unix_ms().expect("activation"), activation);
        assert_eq!(outbox.boundary_scan_cursor("owner", "workspace").expect("cursor"), Some((7, "xrun_cursor".to_owned())));
        assert!(outbox.boundary_scan_cursor("other", "workspace").expect("other owner").is_none());
        outbox.record_boundary_observation_error("owner", "workspace", "xrun_cursor", "xingshi.formal.storage_integrity");
        assert_eq!(outbox.snapshot("owner", "workspace").unwrap()["last_boundary_observation_error"],
            json!({"formal_run_id":"xrun_cursor", "error_code":"xingshi.formal.storage_integrity"}));
        assert!(outbox.snapshot("other", "workspace").unwrap()["last_boundary_observation_error"].is_null());
        outbox.set_boundary_scan_cursor("owner", "workspace", None).expect("reset");
        assert!(outbox.boundary_scan_cursor("owner", "workspace").expect("cursor").is_none());
    }

    struct TestRoot(std::path::PathBuf, std::path::PathBuf);

    impl TestRoot {
        fn new() -> Self {
            static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let base = std::env::temp_dir()
                .canonicalize()
                .expect("expected a value in test new");
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("expected a value in test new")
                .as_nanos();
            let path = base.join(format!(
                "yichen-notice-test-{}-{unique}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).expect("expected a value in test new");
            Self(
                path.canonicalize().expect("expected a value in test new"),
                base,
            )
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            if self.0.parent() == Some(self.1.as_path())
                && self
                    .0
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("yichen-notice-test-"))
            {
                std::fs::remove_dir_all(&self.0).expect("expected a value in test drop");
            }
        }
    }

    fn notice(source: &str, owner: &str) -> XingshiNotice {
        notice_in(source, owner, "workspace")
    }

    fn notice_in(source: &str, owner: &str, workspace: &str) -> XingshiNotice {
        XingshiNotice::new(
            "formal_failed",
            source.to_owned(),
            owner.to_owned(),
            workspace.to_owned(),
            1,
            json!({"queue_state": "failed"}),
        )
        .expect("expected a value in test notice in")
    }

    fn repair_notice(source: &str, owner: &str, workspace: &str) -> XingshiNotice {
        XingshiNotice::new(
            "repair_completed",
            source.to_owned(),
            owner.to_owned(),
            workspace.to_owned(),
            1,
            json!({"effect_state": "observed"}),
        )
        .expect("expected a value in test repair notice")
    }

    fn stored_count(outbox: &XingshiNoticeOutbox, owner: &str, workspace: &str) -> i64 {
        outbox
            .inner
            .lock()
            .expect("expected a value in test stored count")
            .connection
            .query_row(
                "SELECT count(*) FROM terminal_notices WHERE owner_id=?1 AND workspace_id=?2",
                params![owner, workspace],
                |row| row.get(0),
            )
            .expect("expected a value in test stored count")
    }

    fn seed_tombstones(outbox: &XingshiNoticeOutbox, notices: &[XingshiNotice]) {
        let mut inner = outbox
            .inner
            .lock()
            .expect("expected a value in test seed tombstones");
        {
            let transaction = inner
                .connection
                .transaction()
                .expect("expected a value in test seed tombstones");
            for notice in notices {
                transaction
                    .execute(
                        "INSERT INTO terminal_notices
                         (notice_id, owner_id, workspace_id, source_id, kind, payload,
                          notification_run_id, ready)
                         VALUES (?1, ?2, ?3, ?4, ?5, NULL, 'notification-run', 1)",
                        params![
                            notice.notice_id,
                            notice.actor_id,
                            notice.workspace_id,
                            notice.source_id,
                            notice.kind,
                        ],
                    )
                    .expect("expected a value in test seed tombstones");
            }
            transaction
                .commit()
                .expect("expected a value in test seed tombstones");
        }
        for notice in notices {
            inner.notices.insert(notice.notice_id.clone(), None);
        }
    }

    #[test]
    fn xingshi_notice_ack_is_durable_owner_scoped_and_discards_payload() {
        let root = TestRoot::new();
        let first = notice("job:1", "owner");
        {
            let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload");
            outbox.enqueue(first.clone()).expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload");
            assert!(outbox.due("other", "workspace").expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload").is_none());
            assert_eq!(
                outbox.due("owner", "workspace").expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload").expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload").notice_id,
                first.notice_id
            );
            assert!(outbox.due("owner", "workspace").expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload").is_none());
        }
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload");
        assert!(outbox.due("owner", "workspace").expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload").is_some());
        outbox.acknowledge(&first, "run-notification").expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload");
        outbox.enqueue(first.clone()).expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload");
        drop(outbox);
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload");
        assert!(outbox.due("owner", "workspace").expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload").is_none());
        let inner = outbox.inner.lock().expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload");
        let payload: Option<String> = inner
            .connection
            .query_row(
                "SELECT payload FROM terminal_notices WHERE notice_id=?1",
                [&first.notice_id],
                |row| row.get(0),
            )
            .expect("expected a value in test xingshi notice ack is durable owner scoped and discards payload");
        assert!(payload.is_none());
    }

    #[test]
    fn xingshi_notice_backpressure_keeps_unacknowledged_facts_and_has_no_task_effect() {
        let root = TestRoot::new();
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test xingshi notice backpressure keeps unacknowledged facts and has no task effect");
        for index in 0..MAX_PENDING {
            outbox
                .enqueue(notice(&format!("job:{index}"), "owner"))
                .expect("expected a value in test xingshi notice backpressure keeps unacknowledged facts and has no task effect");
        }
        assert_eq!(
            outbox.enqueue(notice("overflow", "owner")),
            Err("xingshi.notice_store_full")
        );
        let status = outbox.snapshot("owner", "workspace").expect("expected a value in test xingshi notice backpressure keeps unacknowledged facts and has no task effect");
        assert_eq!(status["pending_count"], MAX_PENDING);
        assert_eq!(status["automatic_task_resume"], false);
        assert_eq!(
            outbox.snapshot("other", "workspace").expect("expected a value in test xingshi notice backpressure keeps unacknowledged facts and has no task effect")["pending_count"],
            0
        );
        drop(outbox);
        assert_eq!(
            XingshiNoticeOutbox::open(root.path())
                .expect("expected a value in test xingshi notice backpressure keeps unacknowledged facts and has no task effect")
                .snapshot("owner", "workspace")
                .expect("expected a value in test xingshi notice backpressure keeps unacknowledged facts and has no task effect")["pending_count"],
            MAX_PENDING
        );
    }

    #[test]
    fn permanent_invalid_notice_is_quarantined_in_memory_without_blocking_its_sibling() {
        let root = TestRoot::new();
        let bad = notice("bad-source", "owner");
        let good = notice("good-source", "owner");
        let transient = notice("transient-source", "owner");
        {
            let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
            outbox.enqueue(bad.clone()).expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
            outbox.enqueue(good.clone()).expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
            outbox.enqueue(transient.clone()).expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
            outbox.record_error(Some(&bad.notice_id), PERMANENT_INVALID_NOTICE);
            outbox.record_error(
                Some(&transient.notice_id),
                "sidecar.host_gateway_unavailable",
            );

            let delivered = [
                outbox.due("owner", "workspace").expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling").expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling").notice_id,
                outbox.due("owner", "workspace").expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling").expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling").notice_id,
            ]
            .into_iter()
            .collect::<BTreeSet<_>>();
            assert_eq!(
                delivered,
                BTreeSet::from([good.notice_id.clone(), transient.notice_id.clone()]),
                "only the permanently invalid payload is blocked"
            );
            assert!(outbox.due("owner", "workspace").expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling").is_none());
            let status = outbox.snapshot("owner", "workspace").expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
            let bad_status = status["pending"]
                .as_array()
                .expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling")
                .iter()
                .find(|row| row["source_id"] == "bad-source")
                .expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
            assert_eq!(bad_status["delivery_blocked"], true);
            assert_eq!(bad_status["last_error_code"], PERMANENT_INVALID_NOTICE);
            let transient_status = status["pending"]
                .as_array()
                .expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling")
                .iter()
                .find(|row| row["source_id"] == "transient-source")
                .expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
            assert_eq!(transient_status["delivery_blocked"], false);
        }

        let reopened = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
        let status = reopened.snapshot("owner", "workspace").expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling");
        assert!(
            status["pending"].as_array().expect("expected a value in test permanent invalid notice is quarantined in memory without blocking its sibling").iter().all(|row| {
                row["delivery_blocked"] == false && row["last_error_code"].is_null()
            })
        );
    }

    #[test]
    fn formal_tombstone_retirement_is_owner_scoped_and_preserves_live_or_other_kinds() {
        let root = TestRoot::new();
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");
        let stale = notice_in("stale:1", "owner-a", "workspace-a");
        let existing = notice_in("existing:1", "owner-a", "workspace-a");
        let other_owner = notice_in("other:1", "owner-b", "workspace-b");
        let pending = notice_in("pending:1", "owner-a", "workspace-a");
        let repair = repair_notice("repair:1", "owner-a", "workspace-a");
        for delivered in [&stale, &existing, &other_owner] {
            outbox.enqueue(delivered.clone()).expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");
            outbox.acknowledge(delivered, "notification-run").expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");
        }
        outbox.enqueue(pending.clone()).expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");
        outbox.reserve_repair(repair.clone()).expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");
        outbox.complete_repair(repair.clone()).expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");
        outbox
            .acknowledge(&repair, "repair-notification-run")
            .expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");

        let retired = outbox
            .retire_formal_tombstones("owner-a", "workspace-a", |sources| {
                assert_eq!(
                    sources.iter().cloned().collect::<BTreeSet<_>>(),
                    BTreeSet::from(["existing:1".to_owned(), "stale:1".to_owned()])
                );
                Ok(BTreeSet::from(["existing:1".to_owned()]))
            })
            .expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");
        assert_eq!(retired, 1);
        assert_eq!(stored_count(&outbox, "owner-a", "workspace-a"), 3);
        assert_eq!(stored_count(&outbox, "owner-b", "workspace-b"), 1);
        let inner = outbox.inner.lock().expect("expected a value in test formal tombstone retirement is owner scoped and preserves live or other kinds");
        assert!(!inner.notices.contains_key(&stale.notice_id));
        assert!(inner.notices.contains_key(&existing.notice_id));
        assert!(inner.notices.contains_key(&pending.notice_id));
        assert!(inner.notices.contains_key(&repair.notice_id));
        assert!(inner.notices.contains_key(&other_owner.notice_id));
    }

    #[test]
    fn formal_tombstone_source_query_error_retains_rows_and_retries_the_same_page() {
        let root = TestRoot::new();
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test formal tombstone source query error retains rows and retries the same page");
        for source in ["failed-a:1", "failed-b:1"] {
            let delivered = notice(source, "owner");
            outbox.enqueue(delivered.clone()).expect("expected a value in test formal tombstone source query error retains rows and retries the same page");
            outbox.acknowledge(&delivered, "notification-run").expect("expected a value in test formal tombstone source query error retains rows and retries the same page");
        }
        let first_page = std::cell::RefCell::new(Vec::new());
        assert_eq!(
            outbox.retire_formal_tombstones("owner", "workspace", |sources| {
                first_page.replace(sources.to_vec());
                Err("xingshi.formal_database_unavailable")
            }),
            Err("xingshi.formal_database_unavailable")
        );
        assert_eq!(stored_count(&outbox, "owner", "workspace"), 2);

        let retry_page = std::cell::RefCell::new(Vec::new());
        assert_eq!(
            outbox
                .retire_formal_tombstones("owner", "workspace", |sources| {
                    retry_page.replace(sources.to_vec());
                    Ok(BTreeSet::new())
                })
                .expect("expected a value in test formal tombstone source query error retains rows and retries the same page"),
            2
        );
        assert_eq!(*retry_page.borrow(), *first_page.borrow());
        assert_eq!(stored_count(&outbox, "owner", "workspace"), 0);
    }

    #[test]
    fn formal_tombstone_keyset_cursors_are_per_owner_and_wrap_without_starvation() {
        let root = TestRoot::new();
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test formal tombstone keyset cursors are per owner and wrap without starvation");
        let mut tombstones = Vec::new();
        for index in 0..300 {
            for (owner, workspace) in [("owner-a", "workspace-a"), ("owner-b", "workspace-b")] {
                tombstones.push(notice_in(&format!("job-{index}:1"), owner, workspace));
            }
        }
        seed_tombstones(&outbox, &tombstones);

        for (owner, workspace) in [("owner-a", "workspace-a"), ("owner-b", "workspace-b")] {
            let inspected = std::cell::Cell::new(0);
            assert_eq!(
                outbox
                    .retire_formal_tombstones(owner, workspace, |sources| {
                        inspected.set(sources.len());
                        Ok(sources.iter().cloned().collect())
                    })
                    .expect("expected a value in test formal tombstone keyset cursors are per owner and wrap without starvation"),
                0
            );
            assert_eq!(inspected.get(), 256);
        }
        for (owner, workspace) in [("owner-a", "workspace-a"), ("owner-b", "workspace-b")] {
            let inspected = std::cell::Cell::new(0);
            assert_eq!(
                outbox
                    .retire_formal_tombstones(owner, workspace, |sources| {
                        inspected.set(sources.len());
                        Ok(BTreeSet::new())
                    })
                    .expect("expected a value in test formal tombstone keyset cursors are per owner and wrap without starvation"),
                44
            );
            assert_eq!(inspected.get(), 44);
            assert_eq!(stored_count(&outbox, owner, workspace), 256);
        }

        assert_eq!(
            outbox
                .retire_formal_tombstones("owner-a", "workspace-a", |_| {
                    panic!("an exhausted keyset page must wrap before querying the source")
                })
                .expect("expected a value in test formal tombstone keyset cursors are per owner and wrap without starvation"),
            0
        );
        let wrapped = std::cell::Cell::new(0);
        assert_eq!(
            outbox
                .retire_formal_tombstones("owner-a", "workspace-a", |sources| {
                    wrapped.set(sources.len());
                    Ok(BTreeSet::new())
                })
                .expect("expected a value in test formal tombstone keyset cursors are per owner and wrap without starvation"),
            256
        );
        assert_eq!(wrapped.get(), 256);
        assert_eq!(stored_count(&outbox, "owner-a", "workspace-a"), 0);
        assert_eq!(stored_count(&outbox, "owner-b", "workspace-b"), 256);
    }

    #[test]
    fn reopening_rejects_tombstone_identity_drift_instead_of_suppressing_a_real_notice() {
        let root = TestRoot::new();
        let delivered = notice("job:1", "owner");
        {
            let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test reopening rejects tombstone identity drift instead of suppressing a real notice");
            outbox.enqueue(delivered.clone()).expect("expected a value in test reopening rejects tombstone identity drift instead of suppressing a real notice");
            outbox.acknowledge(&delivered, "notification-run").expect("expected a value in test reopening rejects tombstone identity drift instead of suppressing a real notice");
        }
        let connection = Connection::open(root.path().join("terminal-notices.sqlite3")).expect("expected a value in test reopening rejects tombstone identity drift instead of suppressing a real notice");
        connection
            .execute(
                "UPDATE terminal_notices SET source_id='different:1' WHERE notice_id=?1",
                [&delivered.notice_id],
            )
            .expect("expected a value in test reopening rejects tombstone identity drift instead of suppressing a real notice");
        drop(connection);
        assert!(matches!(
            XingshiNoticeOutbox::open(root.path()),
            Err("xingshi.notice_store_invalid")
        ));
    }

    #[test]
    fn xingshi_notice_reservation_tracks_pre_effect_boundary_and_host_interruption() {
        let root = TestRoot::new();
        let mut reserved = XingshiNotice::new(
            "repair_completed",
            "repair-1".to_owned(),
            "owner".to_owned(),
            "workspace".to_owned(),
            1,
            json!({"effect_state": "not_started", "activation_id": null}),
        )
        .expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption");
        {
            let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption");
            outbox.reserve_repair(reserved.clone()).expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption");
            assert!(outbox.due("owner", "workspace").expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption").is_none());
            assert_eq!(
                outbox.reserve_repair(reserved.clone()),
                Err("xingshi.notice_operation_already_reserved")
            );
            outbox
                .begin_repair_effects(&reserved.notice_id, Some("activation-1"))
                .expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption");
            assert!(outbox.due("owner", "workspace").expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption").is_none());
        }
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption");
        let interrupted = outbox.due("owner", "workspace").expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption").expect("expected a value in test xingshi notice reservation tracks pre effect boundary and host interruption");
        assert_eq!(
            interrupted.data["effect_state"],
            "unknown_after_host_restart"
        );
        assert_eq!(interrupted.data["activation_id"], "activation-1");
        // An obsolete producer cannot overwrite the new host's terminal fact.
        reserved.data["effect_state"] = json!("observed");
        assert_eq!(
            outbox.complete_repair(reserved),
            Err("xingshi.notice_operation_not_reserved")
        );
    }

    #[test]
    fn xingshi_notice_completion_replaces_reserved_unknown_and_ack_is_scope_checked() {
        let root = TestRoot::new();
        let outbox = XingshiNoticeOutbox::open(root.path()).expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked");
        let mut reserved = XingshiNotice::new(
            "repair_completed",
            "repair-1".to_owned(),
            "owner".to_owned(),
            "workspace".to_owned(),
            1,
            json!({"effect_state": "not_started"}),
        )
        .expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked");
        outbox.reserve_repair(reserved.clone()).expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked");
        reserved.data =
            json!({"effect_state": "observed", "task_settlement": {"task_queue_settled": true}});
        outbox.complete_repair(reserved.clone()).expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked");
        assert_eq!(
            outbox.due("owner", "workspace").expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked").expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked").data,
            reserved.data
        );
        let mut forged = reserved.clone();
        forged.actor_id = "other".to_owned();
        assert_eq!(
            outbox.acknowledge(&forged, "notification-run"),
            Err("xingshi.notice_ack_invalid")
        );
        assert_eq!(
            outbox.snapshot("owner", "workspace").expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked")["pending_count"],
            1
        );
        outbox.acknowledge(&reserved, "notification-run").expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked");
        assert_eq!(
            outbox.snapshot("owner", "workspace").expect("expected a value in test xingshi notice completion replaces reserved unknown and ack is scope checked")["recently_delivered"][0]["source_id"],
            "repair-1"
        );
        assert!(
            XingshiNotice::new(
                "formal_failed",
                "job:1".to_owned(),
                "owner".to_owned(),
                "workspace".to_owned(),
                u64::MAX,
                json!({})
            )
            .is_err()
        );
    }
}
