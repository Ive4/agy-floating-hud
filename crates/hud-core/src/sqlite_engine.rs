use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

use crate::checklist::ChecklistCache;
use crate::hook::path_basename;
use crate::model::{
    AlertSound, EngineAlert, FlashBanner, HudEngineSnapshot, HudSettings, SessionPhase,
    SessionSnapshot,
};
use crate::paths::{atomic_write_bytes, FileSignature, HudPaths};
use crate::proto;
use crate::settings::datetime_to_epoch_secs;

const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(150);
const DIR_SCAN_REFRESH_INTERVAL: Duration = Duration::from_secs(15);
const ACTIVE_HELPER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const MAX_STEP_SCAN_WINDOW: i64 = 600;
const RECENT_DB_LIMIT: usize = 40;
const MAX_ANNOTATION_CACHE_ENTRIES: usize = 256;
const WINDOWS_HOT_WAL_PROBE_COUNT: usize = 4;

/// Windows NTFS WAL-safe cache key for SQLite databases.
///
/// On Windows NTFS, `.db-wal` `LastWriteTime` often lags while Antigravity keeps the file open.
/// Combining both `.db` and `.db-wal` metadata with the first 32 bytes of the WAL header
/// (checkpoint sequence & salts) guarantees immediate change detection on Windows, macOS, and Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbCacheKey {
    pub db_mtime: Option<SystemTime>,
    pub db_size: u64,
    pub wal_mtime: Option<SystemTime>,
    pub wal_size: u64,
    pub wal_header: [u8; 32],
    pub wal_header_len: u8,
}

impl DbCacheKey {
    pub fn compute(db_path: &Path) -> Option<Self> {
        let meta = stat_db_metadata(db_path)?;
        Some(Self::from_meta_and_path(db_path, &meta))
    }

    fn from_meta_and_path(db_path: &Path, meta: &DbStatMeta) -> Self {
        let mut wal_header = [0u8; 32];
        let mut wal_header_len = 0u8;

        if meta.wal_size > 0 {
            let wal_path = wal_path_for(db_path);
            if let Ok(mut fh) = File::open(&wal_path) {
                let mut total_read = 0usize;
                while total_read < 32 {
                    match fh.read(&mut wal_header[total_read..]) {
                        Ok(0) => break,
                        Ok(n) => total_read += n,
                        Err(_) => break,
                    }
                }
                wal_header_len = total_read as u8;
            }
        }

        Self {
            db_mtime: meta.db_mtime,
            db_size: meta.db_size,
            wal_mtime: meta.wal_mtime,
            wal_size: meta.wal_size,
            wal_header,
            wal_header_len,
        }
    }

    pub fn effective_mtime_secs(&self) -> f64 {
        let db_secs = self.db_mtime.map(system_time_to_secs).unwrap_or(0.0);
        let wal_secs = self.wal_mtime.map(system_time_to_secs).unwrap_or(0.0);
        db_secs.max(wal_secs)
    }
}

pub fn wal_path_for(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

fn system_time_to_secs(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as f64 + f64::from(d.subsec_nanos()) / 1_000_000_000.0)
        .unwrap_or(0.0)
}

fn epoch_secs_to_datetime(secs: f64) -> DateTime<Utc> {
    if !secs.is_finite() || secs <= 0.0 {
        return DateTime::<Utc>::UNIX_EPOCH;
    }
    let whole = secs.floor() as i64;
    let nanos = ((secs - secs.floor()) * 1_000_000_000.0)
        .round()
        .clamp(0.0, 999_999_999.0) as u32;
    DateTime::from_timestamp(whole, nanos).unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

/// Builds a cross-platform SQLite URI (`file:...`) handling Windows drive letters and special chars.
pub fn build_sqlite_uri(db_path: &Path, query: &str) -> String {
    let raw = db_path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            _ => encoded.push(ch),
        }
    }
    if encoded.starts_with('/') {
        format!("file:{encoded}?{query}")
    } else {
        // Windows drive path (`C:/...`) requires a leading slash in SQLite file URIs.
        format!("file:/{encoded}?{query}")
    }
}

/// Opens a SQLite database strictly read-only (`SQLITE_OPEN_READ_ONLY | URI | NO_MUTEX`),
/// with `mode=ro` (falling back to `mode=ro&immutable=1`), 150ms busy timeout, and `PRAGMA query_only = ON`.
pub fn open_sqlite_read_only(db_path: &Path) -> Option<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    for suffix in ["mode=ro", "mode=ro&immutable=1"] {
        let uri = build_sqlite_uri(db_path, suffix);
        if let Ok(conn) = Connection::open_with_flags(&uri, flags) {
            let _ = conn.busy_timeout(SQLITE_BUSY_TIMEOUT);
            if conn.execute_batch("PRAGMA query_only = ON;").is_err() {
                continue;
            }
            let probe_ok = conn
                .query_row("SELECT 1 FROM sqlite_master LIMIT 1;", [], |row| {
                    row.get::<_, i64>(0)
                })
                .is_ok();
            if probe_ok {
                return Some(conn);
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
struct DbCachedRecord {
    conv_id: String,
    cache_key: DbCacheKey,
    effective_mtime: f64,
    parent_conversation_id: String,
    root_conversation_id: String,
    project_id: String,
    workspace_name: String,
    subagent_role: String,
    model_name: String,
    has_user_step: bool,
    last_user_prompt: String,
    last_user_at: Option<DateTime<Utc>>,
    effective_turn_started_at: Option<DateTime<Utc>>,
    total_steps: u32,
    turn_tool_count: u32,
    turn_tool_mix: String,

    // Immediate running state if status IN (1, 2, 8, 9)
    immediate_active_phase: Option<SessionPhase>,
    immediate_active_detail: String,

    // Tail step facts when no step has status IN (1, 2, 8, 9)
    effective_tail_idx: i64,
    ignored_server_restart_tail: bool,
    tail_step_type: i64,
    tail_status: i64,
    tail_has_tool_calls: bool,
    tail_first_tool_summary: String,
    tail_created_at: Option<DateTime<Utc>>,
    tail_completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct SummaryDbEntry {
    title: String,
    status: String,
    not_fully_idle: bool,
    parent_conversation_id: String,
    workspace_name: String,
    project_id: String,
    last_modified_at: Option<DateTime<Utc>>,
    last_user_input_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct ActiveSubagent {
    role: String,
    phase: SessionPhase,
    detail: String,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct RawStepRow {
    idx: i64,
    step_type: i64,
    status: i64,
    meta: Option<Vec<u8>>,
    payload: Option<Vec<u8>>,
    perm_len: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SystemMessageKind {
    ServerRestart,
    TaskContinuation,
    Passive,
    Trigger,
}

/// Real-time read-only SQLite + hook merger engine.
pub struct HudEngine {
    paths: HudPaths,
    summaries_cache_key: Option<DbCacheKey>,
    summaries_cache: HashMap<String, SummaryDbEntry>,
    summaries_ordered_ids: Vec<String>,
    db_cache: HashMap<String, DbCachedRecord>,
    cached_conv_files: Vec<(String, PathBuf)>,
    dirty_conv_ids: HashSet<String>,
    last_dir_scan: Option<Instant>,
    dir_scan_dirty: bool,
    hud_state_sig: Option<FileSignature>,
    hud_state_cache: HashMap<String, Value>,
    sibling_status_sig: Option<FileSignature>,
    sibling_status_cache: HashMap<String, Value>,
    annotation_title_cache: HashMap<String, (Option<FileSignature>, String)>,
    checklist_cache: ChecklistCache,
    previous_phases: HashMap<String, SessionPhase>,
    has_seeded_initial_phases: bool,
    last_helper_status_fingerprint: Option<String>,
    last_helper_status_write: Option<Instant>,
}

impl HudEngine {
    pub fn new(paths: HudPaths) -> Self {
        Self {
            paths,
            summaries_cache_key: None,
            summaries_cache: HashMap::new(),
            summaries_ordered_ids: Vec::new(),
            db_cache: HashMap::new(),
            cached_conv_files: Vec::new(),
            dirty_conv_ids: HashSet::new(),
            last_dir_scan: None,
            dir_scan_dirty: true,
            hud_state_sig: None,
            hud_state_cache: HashMap::new(),
            sibling_status_sig: None,
            sibling_status_cache: HashMap::new(),
            annotation_title_cache: HashMap::new(),
            checklist_cache: ChecklistCache::new(),
            previous_phases: HashMap::new(),
            has_seeded_initial_phases: false,
            last_helper_status_fingerprint: None,
            last_helper_status_write: None,
        }
    }

    pub fn paths(&self) -> &HudPaths {
        &self.paths
    }

    /// Marks the cached `conversations/` directory listing as dirty so the next refresh rescans it.
    pub fn mark_conversations_dir_dirty(&mut self) {
        self.dir_scan_dirty = true;
    }

    /// Marks a specific conversation DB as dirty so the next refresh prioritizes and probes its WAL header.
    pub fn mark_conversation_dirty(&mut self, conv_id: &str) {
        if conv_id.len() >= 32 {
            self.dirty_conv_ids.insert(conv_id.to_string());
        }
    }

    /// Performs a full refresh using the current wall-clock time.
    pub fn refresh(&mut self, settings: &HudSettings) -> HudEngineSnapshot {
        self.refresh_at(settings, Utc::now())
    }

    /// Performs a deterministic refresh at a specified timestamp `now` (ideal for tests).
    pub fn refresh_at(&mut self, settings: &HudSettings, now: DateTime<Utc>) -> HudEngineSnapshot {
        self.refresh_conversation_summaries();
        refresh_cached_session_map(
            &self.paths.hud_state_file,
            &mut self.hud_state_sig,
            &mut self.hud_state_cache,
        );
        refresh_cached_session_map(
            &self.paths.sibling_status_file,
            &mut self.sibling_status_sig,
            &mut self.sibling_status_cache,
        );

        let dirty_ids = std::mem::take(&mut self.dirty_conv_ids);

        let mut prioritized_ids: HashSet<String> = HashSet::new();
        prioritized_ids.extend(dirty_ids.iter().cloned());
        prioritized_ids.extend(self.hud_state_cache.keys().cloned());
        prioritized_ids.extend(self.sibling_status_cache.keys().cloned());
        for cid in self.summaries_ordered_ids.iter().take(25) {
            prioritized_ids.insert(cid.clone());
        }

        let mut wal_probe_ids: HashSet<String> = HashSet::new();
        wal_probe_ids.extend(dirty_ids.iter().cloned());
        wal_probe_ids.extend(self.hud_state_cache.keys().cloned());
        wal_probe_ids.extend(self.sibling_status_cache.keys().cloned());
        for (cid, sum) in &self.summaries_cache {
            if sum.not_fully_idle
                || (!sum.status.is_empty() && sum.status != "CASCADE_RUN_STATUS_IDLE")
            {
                wal_probe_ids.insert(cid.clone());
            }
        }

        let recent_dbs = self.list_recent_conversation_dbs(
            RECENT_DB_LIMIT,
            &prioritized_ids,
            &wal_probe_ids,
            &dirty_ids,
        );

        let mut records: Vec<DbCachedRecord> = Vec::with_capacity(recent_dbs.len());
        for (cid, path, cache_key) in recent_dbs {
            if let Some(rec) = self.inspect_conversation_db(&cid, &path, cache_key) {
                records.push(rec);
            }
        }

        // First pass: active subagents grouped by rootConversationId
        let mut active_subagents_by_root: HashMap<String, Vec<ActiveSubagent>> = HashMap::new();
        for rec in &records {
            if rec.parent_conversation_id.is_empty() && rec.has_user_step {
                continue;
            }
            let sum_entry = self.summaries_cache.get(&rec.conv_id);
            let root_id = first_non_empty(&[
                rec.root_conversation_id.as_str(),
                rec.parent_conversation_id.as_str(),
                sum_entry
                    .map(|s| s.parent_conversation_id.as_str())
                    .unwrap_or(""),
            ]);
            if root_id.is_empty() || root_id == rec.conv_id {
                continue;
            }

            let raw_sub_hook = self
                .hud_state_cache
                .get(&rec.conv_id)
                .or_else(|| self.sibling_status_cache.get(&rec.conv_id));
            let effective_sub_hook = raw_sub_hook.filter(|h| {
                if rec.ignored_server_restart_tail {
                    if let Some(h_idx) = h.get("stepIdx").and_then(Value::as_i64) {
                        if h_idx > rec.effective_tail_idx {
                            return false;
                        }
                    }
                }
                true
            });

            let (phase, detail) = evaluate_phase(rec, sum_entry, effective_sub_hook, &[], now);
            if phase.is_active() {
                let role = if rec.subagent_role.is_empty() {
                    "子代理".to_string()
                } else {
                    rec.subagent_role.clone()
                };
                let sub_step_date = rec
                    .tail_completed_at
                    .or(rec.tail_created_at)
                    .or(rec.effective_turn_started_at);
                let db_date = epoch_secs_to_datetime(rec.effective_mtime);
                let updated_at = max_date(sub_step_date, Some(db_date)).unwrap_or(db_date);
                active_subagents_by_root
                    .entry(root_id)
                    .or_default()
                    .push(ActiveSubagent {
                        role,
                        phase,
                        detail,
                        updated_at,
                    });
            }
        }

        // Second pass: root user conversations
        let mut built: Vec<SessionSnapshot> = Vec::new();
        for rec in &records {
            let sum_entry = self.summaries_cache.get(&rec.conv_id);
            let is_subagent = !rec.parent_conversation_id.is_empty()
                || sum_entry.is_some_and(|s| !s.parent_conversation_id.is_empty())
                || !rec.has_user_step;
            if is_subagent {
                continue;
            }

            let conv_id = &rec.conv_id;
            let hook_entry = self.hud_state_cache.get(conv_id);
            let sibling_entry = self.sibling_status_cache.get(conv_id);
            let raw_hook = hook_entry.or(sibling_entry);
            let step_latest_date = rec
                .tail_completed_at
                .or(rec.tail_created_at)
                .or(rec.effective_turn_started_at)
                .or(rec.last_user_at);

            let effective_hook = raw_hook.filter(|h| {
                if rec.ignored_server_restart_tail {
                    if let Some(h_idx) = h.get("stepIdx").and_then(Value::as_i64) {
                        if h_idx > rec.effective_tail_idx {
                            return false;
                        }
                    }
                    if let (Some(s_date), Some(h_date)) = (
                        step_latest_date,
                        h.get("updatedAt")
                            .and_then(Value::as_str)
                            .and_then(parse_iso),
                    ) {
                        let diff = (h_date - s_date).num_milliseconds() as f64 / 1000.0;
                        if diff > 10.0 {
                            return false;
                        }
                    }
                }
                true
            });

            let children = active_subagents_by_root
                .get(conv_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let (phase, detail) = evaluate_phase(rec, sum_entry, effective_hook, children, now);

            let sum_title = sum_entry.map(|s| s.title.as_str()).unwrap_or("");
            let conv_title = if !sum_title.is_empty() {
                sum_title.to_string()
            } else {
                cached_annotation_title(
                    &self.paths.annotations_dir,
                    conv_id,
                    &mut self.annotation_title_cache,
                )
            };

            let raw_hook_ws = extract_workspace_name_from_hook(raw_hook);
            let ws_name = first_non_empty(&[
                rec.workspace_name.as_str(),
                sum_entry.map(|s| s.workspace_name.as_str()).unwrap_or(""),
                hook_entry
                    .and_then(|h| h.get("workspaceName"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                raw_hook_ws.as_str(),
            ]);

            let raw_model = first_non_empty(&[
                hook_entry
                    .and_then(|h| h.get("modelName"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                sibling_entry
                    .and_then(|h| h.get("modelName"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                rec.model_name.as_str(),
            ]);
            let model_short = shorten_model_name(&raw_model);

            let prompt_title = first_non_empty(&[
                rec.last_user_prompt.as_str(),
                hook_entry
                    .and_then(|h| h.get("lastUserInput"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ]);

            let db_updated_date = epoch_secs_to_datetime(rec.effective_mtime);
            let summary_fallback_date = if rec.ignored_server_restart_tail {
                sum_entry.and_then(|s| s.last_user_input_at)
            } else {
                sum_entry.and_then(|s| s.last_modified_at.or(s.last_user_input_at))
            };
            let base_updated_date = if phase.is_active() {
                if rec.ignored_server_restart_tail {
                    step_latest_date.unwrap_or(db_updated_date)
                } else {
                    max_date(step_latest_date, Some(db_updated_date)).unwrap_or(db_updated_date)
                }
            } else {
                step_latest_date
                    .or(summary_fallback_date)
                    .unwrap_or(db_updated_date)
            };
            let child_latest_date = children.iter().map(|c| c.updated_at).max();
            let updated_at =
                max_date(Some(base_updated_date), child_latest_date).unwrap_or(base_updated_date);

            // Hide finished sessions that the user explicitly cleared (unless a newer turn happened)
            if !phase.is_active() {
                let updated_ts = datetime_to_epoch_secs(updated_at);
                if let Some(clear_all_cutoff) = settings.cleared_completed_before {
                    if updated_ts <= clear_all_cutoff + 1.5 {
                        continue;
                    }
                }
                if let Some(single_cutoff) = settings
                    .dismissed_sessions
                    .as_ref()
                    .and_then(|m| m.get(conv_id))
                {
                    if updated_ts <= *single_cutoff + 1.5 {
                        continue;
                    }
                }
            }

            let hook_turn_start = effective_hook
                .and_then(|h| h.get("turnStartedAt"))
                .and_then(Value::as_str)
                .and_then(parse_iso);
            let turn_started_at = rec
                .effective_turn_started_at
                .or(rec.last_user_at)
                .or(hook_turn_start)
                .or(rec.tail_created_at)
                .unwrap_or(updated_at);

            let hook_completed_at = effective_hook
                .and_then(|h| h.get("completedAt"))
                .and_then(Value::as_str)
                .and_then(parse_iso);
            let completed_at = if phase.is_active() {
                None
            } else {
                Some(
                    rec.tail_completed_at
                        .or(hook_completed_at)
                        .or(step_latest_date)
                        .or(summary_fallback_date)
                        .unwrap_or(updated_at),
                )
            };

            let artifact_dir = hook_entry
                .and_then(|h| h.get("artifactDirectoryPath"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(Path::new);
            let task_stats =
                self.checklist_cache
                    .inspect(conv_id, artifact_dir, &self.paths.brain_dir);

            let project_id = first_non_empty(&[
                rec.project_id.as_str(),
                sum_entry.map(|s| s.project_id.as_str()).unwrap_or(""),
            ]);

            built.push(SessionSnapshot {
                id: conv_id.clone(),
                short_id: conv_id.chars().take(8).collect(),
                project_id,
                conversation_title: conv_title,
                workspace_name: ws_name,
                model_short_name: model_short,
                prompt_title,
                phase,
                detail_text: detail,
                step_count: rec.total_steps,
                turn_tool_count: rec.turn_tool_count + (children.len() as u32),
                turn_tool_mix: rec.turn_tool_mix.clone(),
                task_stats,
                turn_started_at,
                updated_at,
                completed_at,
            });
        }

        // Sort: active first -> waiting highest priority -> most recently updated
        built.sort_by(|a, b| {
            b.phase
                .is_active()
                .cmp(&a.phase.is_active())
                .then_with(|| {
                    (b.phase == SessionPhase::Waiting).cmp(&(a.phase == SessionPhase::Waiting))
                })
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });

        built.truncate(settings.clamped_max_sessions());

        let alerts = self.collect_phase_transition_alerts(&built);

        HudEngineSnapshot {
            sessions: built,
            settings: settings.clone(),
            alerts,
            generated_at: now,
        }
    }

    /// Writes `helper_status.json` ONLY when the serialized sessions/settings state actually changed,
    /// OR when `active_count > 0` and 30 seconds have elapsed since the last write (active heartbeat).
    /// Returns `true` if the file was written.
    pub fn write_helper_status_if_needed(
        &mut self,
        snapshot: &HudEngineSnapshot,
        has_hardware_notch: bool,
        now_instant: Instant,
    ) -> bool {
        let fingerprint = helper_status_fingerprint(snapshot, has_hardware_notch);
        let active_count = snapshot.active_count();
        let changed = self.last_helper_status_fingerprint.as_deref() != Some(fingerprint.as_str());
        let heartbeat_due = active_count > 0
            && self.last_helper_status_write.is_none_or(|last| {
                now_instant.duration_since(last) >= ACTIVE_HELPER_HEARTBEAT_INTERVAL
            });

        if !changed && !heartbeat_due {
            return false;
        }

        let payload = build_helper_status_json(snapshot, has_hardware_notch);
        if let Ok(bytes) = serde_json::to_vec_pretty(&payload) {
            if atomic_write_bytes(&self.paths.helper_status_file, &bytes).is_ok() {
                self.last_helper_status_fingerprint = Some(fingerprint);
                self.last_helper_status_write = Some(now_instant);
                return true;
            }
        }
        false
    }

    fn collect_phase_transition_alerts(
        &mut self,
        next_sessions: &[SessionSnapshot],
    ) -> Vec<EngineAlert> {
        let mut alerts = Vec::new();
        if self.has_seeded_initial_phases {
            for snap in next_sessions {
                if let Some(&old_phase) = self.previous_phases.get(&snap.id) {
                    if old_phase != snap.phase && old_phase.is_active() {
                        let title = snap.display_title();
                        match snap.phase {
                            SessionPhase::Completed => alerts.push(EngineAlert {
                                session_id: snap.id.clone(),
                                banner: FlashBanner::Completed(title),
                                sound: AlertSound::Completed,
                            }),
                            SessionPhase::Waiting if old_phase != SessionPhase::Waiting => {
                                alerts.push(EngineAlert {
                                    session_id: snap.id.clone(),
                                    banner: FlashBanner::Waiting(title),
                                    sound: AlertSound::Waiting,
                                });
                            }
                            SessionPhase::Error => alerts.push(EngineAlert {
                                session_id: snap.id.clone(),
                                banner: FlashBanner::Error(title),
                                sound: AlertSound::Error,
                            }),
                            _ => {}
                        }
                    }
                }
                self.previous_phases.insert(snap.id.clone(), snap.phase);
            }
        } else {
            for snap in next_sessions {
                self.previous_phases.insert(snap.id.clone(), snap.phase);
            }
            self.has_seeded_initial_phases = true;
        }
        alerts
    }

    fn refresh_conversation_summaries(&mut self) {
        let Some(key) = DbCacheKey::compute(&self.paths.summaries_db) else {
            return;
        };
        if self.summaries_cache_key.as_ref() == Some(&key) && !self.summaries_cache.is_empty() {
            return;
        }

        let Some(conn) = open_sqlite_read_only(&self.paths.summaries_db) else {
            return;
        };

        let sql = "\
            SELECT conversation_id, title, preview, status, not_fully_idle, \
                   parent_conversation_id, workspace_uris, project_id, \
                   last_modified_time, last_user_input_time \
            FROM conversation_summaries \
            ORDER BY last_modified_time DESC \
            LIMIT 60;";

        let Ok(mut stmt) = conn.prepare(sql) else {
            return;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return;
        };

        let mut next_map: HashMap<String, SummaryDbEntry> = HashMap::new();
        let mut next_order: Vec<String> = Vec::new();

        while let Ok(Some(row)) = rows.next() {
            let cid = col_string(row, 0);
            if cid.is_empty() {
                continue;
            }
            let raw_title = col_string(row, 1);
            let raw_preview = col_string(row, 2);
            let status = col_string(row, 3);
            let not_fully_idle = row.get::<_, i64>(4).unwrap_or(0) != 0;
            let parent_id = col_string(row, 5);
            let ws_json = col_string(row, 6);
            let project_id = col_string(row, 7);
            let last_mod_str = col_string(row, 8);
            let last_user_str = col_string(row, 9);

            let ws_name = parse_first_workspace_uri_json(&ws_json);

            next_map.insert(
                cid.clone(),
                SummaryDbEntry {
                    title: if raw_title.is_empty() {
                        raw_preview
                    } else {
                        raw_title
                    },
                    status,
                    not_fully_idle,
                    parent_conversation_id: parent_id,
                    workspace_name: ws_name,
                    project_id,
                    last_modified_at: parse_iso(&last_mod_str),
                    last_user_input_at: parse_iso(&last_user_str),
                },
            );
            next_order.push(cid);
        }

        self.summaries_cache_key = Some(key);
        self.summaries_cache = next_map;
        self.summaries_ordered_ids = next_order;
    }

    fn refresh_conv_dir_cache_if_needed(&mut self) {
        let needs_scan = self.dir_scan_dirty
            || self
                .last_dir_scan
                .is_none_or(|t| t.elapsed() >= DIR_SCAN_REFRESH_INTERVAL);
        if !needs_scan {
            return;
        }
        self.dir_scan_dirty = false;
        self.last_dir_scan = Some(Instant::now());

        let Ok(entries) = fs::read_dir(&self.paths.conversations_dir) else {
            self.cached_conv_files.clear();
            return;
        };

        let mut files = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("db") {
                continue;
            }
            let Some(cid) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if cid.starts_with('.') || cid.len() < 32 {
                continue;
            }
            files.push((cid.to_string(), path));
        }
        self.cached_conv_files = files;
    }

    fn list_recent_conversation_dbs(
        &mut self,
        limit: usize,
        must_include: &HashSet<String>,
        wal_probe_ids: &HashSet<String>,
        dirty_ids: &HashSet<String>,
    ) -> Vec<(String, PathBuf, DbCacheKey)> {
        self.refresh_conv_dir_cache_if_needed();

        // Also ensure prioritized IDs not yet seen in the cached dir listing are checked directly.
        let known_ids: HashSet<&str> = self
            .cached_conv_files
            .iter()
            .map(|(id, _)| id.as_str())
            .collect();
        let mut extra_paths: Vec<(String, PathBuf)> = Vec::new();
        for cid in must_include {
            if cid.len() >= 32 && !known_ids.contains(cid.as_str()) {
                let cand = self.paths.conversations_dir.join(format!("{cid}.db"));
                if cand.is_file() {
                    extra_paths.push((cid.clone(), cand));
                }
            }
        }
        if !extra_paths.is_empty() {
            self.cached_conv_files.extend(extra_paths);
        }

        let mut list: Vec<(String, PathBuf, DbStatMeta, f64)> = Vec::new();

        for (cid, path) in &self.cached_conv_files {
            if let Some(meta) = stat_db_metadata(path) {
                let mt = meta.effective_mtime_secs();
                if mt > 0.0 {
                    list.push((cid.clone(), path.clone(), meta, mt));
                }
            }
        }

        // Keep stable descending sort by mtime
        list.sort_by(|a, b| b.3.total_cmp(&a.3).then_with(|| a.0.cmp(&b.0)));

        let mut selected: Vec<(String, PathBuf, DbCacheKey)> = Vec::new();
        let mut selected_ids: HashSet<String> = HashSet::new();

        for (rank, (cid, path, meta, _)) in list.iter().take(limit).enumerate() {
            let key = self.resolve_db_cache_key(cid, path, meta, rank, wal_probe_ids, dirty_ids);
            selected_ids.insert(cid.clone());
            selected.push((cid.clone(), path.clone(), key));
        }

        for (offset, (cid, path, meta, _)) in list.iter().skip(limit).enumerate() {
            if must_include.contains(cid) && selected_ids.insert(cid.clone()) {
                let key = self.resolve_db_cache_key(
                    cid,
                    path,
                    meta,
                    limit + offset,
                    wal_probe_ids,
                    dirty_ids,
                );
                selected.push((cid.clone(), path.clone(), key));
            }
        }

        selected
    }

    fn resolve_db_cache_key(
        &self,
        cid: &str,
        path: &Path,
        meta: &DbStatMeta,
        rank: usize,
        wal_probe_ids: &HashSet<String>,
        dirty_ids: &HashSet<String>,
    ) -> DbCacheKey {
        if let Some(cached) = self.db_cache.get(cid) {
            let meta_matches = cached.cache_key.db_mtime == meta.db_mtime
                && cached.cache_key.db_size == meta.db_size
                && cached.cache_key.wal_mtime == meta.wal_mtime
                && cached.cache_key.wal_size == meta.wal_size;
            if can_reuse_cached_db_key(
                cfg!(windows),
                rank,
                wal_probe_ids.contains(cid),
                dirty_ids.contains(cid),
                cached.immediate_active_phase.is_some(),
                meta_matches,
            ) {
                return cached.cache_key.clone();
            }
        }
        DbCacheKey::from_meta_and_path(path, meta)
    }

    fn inspect_conversation_db(
        &mut self,
        conv_id: &str,
        db_path: &Path,
        cache_key: DbCacheKey,
    ) -> Option<DbCachedRecord> {
        if let Some(cached) = self.db_cache.get(conv_id) {
            if cached.cache_key == cache_key {
                return Some(cached.clone());
            }
        }

        let Some(conn) = open_sqlite_read_only(db_path) else {
            return self.db_cache.get(conv_id).cloned();
        };

        // 1. trajectory_metadata_blob
        let mut parent_id = String::new();
        let mut root_id = conv_id.to_string();
        let mut project_id = String::new();
        let mut workspace_name = String::new();
        let mut subagent_role = String::new();

        if let Some(blob) =
            query_single_blob(&conn, "SELECT data FROM trajectory_metadata_blob LIMIT 1")
        {
            let f = proto::decode(&blob);
            parent_id = proto::last_string(&f, 5);
            let r = proto::last_string(&f, 6);
            if !r.is_empty() {
                root_id = r;
            }
            project_id = proto::last_string(&f, 18);
            if project_id.is_empty() {
                project_id = proto::last_string(&f, 3);
            }

            let ws_uri = proto::last_string(&f, 7);
            if !ws_uri.is_empty() {
                workspace_name = workspace_name_from_uri(&ws_uri);
            }
            if let Some(sub_info) = proto::last_bytes(&f, 8) {
                let sf = proto::decode(sub_info);
                subagent_role = proto::last_string(&sf, 2);
            }
        }

        // 2. Latest model name from gen_metadata (fallback)
        let mut model_name = String::new();
        if let Some(gen_blob) = query_single_blob(
            &conn,
            "SELECT data FROM gen_metadata WHERE data IS NOT NULL ORDER BY idx DESC LIMIT 1",
        ) {
            let root = proto::decode(&gen_blob);
            if let Some(chat_raw) = proto::last_bytes(&root, 1) {
                let chat = proto::decode(chat_raw);
                model_name = proto::last_string(&chat, 19);
            }
        }

        // 3. Total step count
        let total_steps: i64 = conn
            .query_row("SELECT count(*) FROM steps;", [], |row| row.get(0))
            .unwrap_or(0);

        // 4. Latest USER_INPUT (step_type == 14)
        let mut has_user_step = false;
        let mut last_user_idx: i64 = -1;
        let mut last_user_prompt = String::new();
        let mut last_user_at: Option<DateTime<Utc>> = None;

        if let Ok(mut stmt) = conn.prepare(
            "SELECT idx, metadata, step_payload FROM steps WHERE step_type = 14 ORDER BY idx DESC LIMIT 1;",
        ) {
            if let Ok(mut rows) = stmt.query([]) {
                if let Ok(Some(row)) = rows.next() {
                    has_user_step = true;
                    last_user_idx = row.get::<_, i64>(0).unwrap_or(-1);
                    if let Some(meta_data) = col_blob(row, 1) {
                        let mf = proto::decode(&meta_data);
                        last_user_at = proto::parse_timestamp(proto::last_bytes(&mf, 1));
                    }
                    if let Some(payload_data) = col_blob(row, 2) {
                        let pf = proto::decode(&payload_data);
                        if let Some(u19) = proto::last_bytes(&pf, 19) {
                            let uf = proto::decode(u19);
                            last_user_prompt = clean_user_prompt(&proto::last_string(&uf, 2));
                        }
                    }
                }
            }
        }

        // 5. Walk steps chronologically since lastUserIdx (capped at last 600 steps)
        let scan_from_idx = if last_user_idx >= 0 {
            if total_steps - last_user_idx > MAX_STEP_SCAN_WINDOW {
                last_user_idx.max(total_steps - MAX_STEP_SCAN_WINDOW)
            } else {
                last_user_idx
            }
        } else {
            (total_steps - MAX_STEP_SCAN_WINDOW).max(0)
        };

        let turn_rows = read_step_rows(
            &conn,
            "SELECT idx, step_type, status, metadata, step_payload, COALESCE(length(permissions), 0) \
             FROM steps WHERE idx >= ?1 ORDER BY idx ASC;",
            Some(scan_from_idx),
        );

        let mut effective_turn_started_at = last_user_at;
        let mut effective_tail_row: Option<RawStepRow> = None;
        let mut tail_created_at: Option<DateTime<Utc>> = None;
        let mut tail_completed_at: Option<DateTime<Utc>> = None;
        let mut effective_active_rows: Vec<RawStepRow> = Vec::new();
        let mut turn_tool_count: u32 = 0;
        let mut category_counts: HashMap<&'static str, u32> = HashMap::new();
        let mut turn_finished = false;
        let mut in_restart_housekeeping = false;
        let mut ignored_server_restart_tail = false;
        let mut pending_ask_question = false;
        let mut last_step_time = last_user_at;

        for row in turn_rows {
            let mut row_created_at = None;
            let mut row_completed_at = None;
            if let Some(m) = row.meta.as_deref() {
                let mf = proto::decode(m);
                row_created_at = proto::parse_timestamp(proto::last_bytes(&mf, 1));
                row_completed_at = proto::parse_timestamp(proto::last_bytes(&mf, 8));
            }
            if effective_turn_started_at.is_none() {
                effective_turn_started_at = row_created_at;
            }

            if row.step_type == 14 {
                effective_turn_started_at = row_created_at.or(effective_turn_started_at);
                effective_tail_row = Some(row);
                tail_created_at = row_created_at;
                tail_completed_at = row_completed_at;
                effective_active_rows.clear();
                turn_tool_count = 0;
                category_counts.clear();
                turn_finished = false;
                in_restart_housekeeping = false;
                ignored_server_restart_tail = false;
                pending_ask_question = false;
                last_step_time = row_completed_at.or(row_created_at).or(last_step_time);
                continue;
            }

            if row.step_type == 101 {
                match classify_system_message_step(row.payload.as_deref(), conv_id) {
                    SystemMessageKind::ServerRestart => {
                        let gap = match (row_created_at, last_step_time) {
                            (Some(c), Some(prev)) => (c - prev).num_milliseconds() as f64 / 1000.0,
                            _ => 0.0,
                        };
                        if turn_finished || (gap > 600.0 && !pending_ask_question) {
                            in_restart_housekeeping = true;
                        }
                        ignored_server_restart_tail = true;
                        continue;
                    }
                    SystemMessageKind::TaskContinuation => {
                        if !in_restart_housekeeping {
                            turn_finished = false;
                            effective_tail_row = Some(row);
                            tail_created_at = row_created_at;
                            tail_completed_at = row_completed_at;
                            last_step_time = row_completed_at.or(row_created_at).or(last_step_time);
                        }
                        continue;
                    }
                    SystemMessageKind::Trigger => {
                        if turn_finished || in_restart_housekeeping {
                            in_restart_housekeeping = false;
                            ignored_server_restart_tail = false;
                            turn_finished = false;
                            pending_ask_question = false;
                            effective_turn_started_at =
                                row_created_at.or(effective_turn_started_at);
                            effective_active_rows.clear();
                            turn_tool_count = 0;
                            category_counts.clear();
                        }
                        effective_tail_row = Some(row);
                        tail_created_at = row_created_at;
                        tail_completed_at = row_completed_at;
                        last_step_time = row_completed_at.or(row_created_at).or(last_step_time);
                        continue;
                    }
                    SystemMessageKind::Passive => {
                        if !in_restart_housekeeping && !turn_finished {
                            effective_tail_row = Some(row);
                            tail_created_at = row_created_at;
                            tail_completed_at = row_completed_at;
                            last_step_time = row_completed_at.or(row_created_at).or(last_step_time);
                        }
                        continue;
                    }
                }
            }

            if in_restart_housekeeping {
                if row.step_type == 132 {
                    let t_info = decode_generic_tool_step(row.payload.as_deref());
                    if t_info.name == "ask_question" || row.perm_len > 0 || row.status == 9 {
                        in_restart_housekeeping = false;
                    } else {
                        ignored_server_restart_tail = true;
                        continue;
                    }
                } else {
                    ignored_server_restart_tail = true;
                    continue;
                }
            }

            ignored_server_restart_tail = false;
            tail_created_at = row_created_at;
            tail_completed_at = row_completed_at;
            last_step_time = row_completed_at.or(row_created_at).or(last_step_time);

            if matches!(row.status, 1 | 2 | 8 | 9) {
                effective_active_rows.push(row.clone());
            }

            if row.step_type == 132 {
                let t_info = decode_generic_tool_step(row.payload.as_deref());
                if last_user_idx < 0 || row.idx > last_user_idx {
                    turn_tool_count += 1;
                    let cat = match t_info.name.as_str() {
                        "write_file" | "edit_file" => "编辑",
                        "run_command" => "终端",
                        "read_file" => "读取",
                        "invoke_subagent" | "send_message" => "子代理",
                        "search_web" | "call_mcp_tool" => "检索",
                        _ => "工具",
                    };
                    *category_counts.entry(cat).or_insert(0) += 1;
                }
                pending_ask_question =
                    t_info.name == "ask_question" && matches!(row.status, 1 | 2 | 8 | 9);
                turn_finished = matches!(row.status, 5 | 7);
            } else if row.step_type == 15 {
                let p_info = decode_planner_step(row.payload.as_deref());
                if p_info.tool_call_count > 0 {
                    pending_ask_question = p_info.has_ask_question;
                    turn_finished = matches!(row.status, 5 | 7);
                } else {
                    pending_ask_question = false;
                    turn_finished = matches!(row.status, 3 | 5 | 7);
                }
            } else if row.step_type == 17 {
                pending_ask_question = false;
                turn_finished = true;
            }

            effective_tail_row = Some(row);
        }

        if effective_tail_row.is_none() {
            let fallback_rows = read_step_rows(
                &conn,
                "SELECT idx, step_type, status, metadata, step_payload, COALESCE(length(permissions), 0) \
                 FROM steps WHERE step_type != 101 ORDER BY idx DESC LIMIT 1;",
                None,
            );
            if let Some(fb) = fallback_rows.into_iter().next() {
                if let Some(m) = fb.meta.as_deref() {
                    let mf = proto::decode(m);
                    tail_created_at = proto::parse_timestamp(proto::last_bytes(&mf, 1));
                    tail_completed_at = proto::parse_timestamp(proto::last_bytes(&mf, 8));
                }
                effective_tail_row = Some(fb);
            }
        }

        let highest_idx = effective_tail_row.as_ref().map(|r| r.idx).unwrap_or(0);

        // Check active rows first (`status IN (1, 2, 8, 9)`)
        let mut immediate_active_phase = None;
        let mut immediate_active_detail = String::new();

        for row in effective_active_rows.iter().rev().take(4) {
            if row.step_type == 132 {
                let tool_info = decode_generic_tool_step(row.payload.as_deref());
                // Ignore backgrounded IsDaemon dev servers once conversation moved past them
                if tool_info.is_daemon && row.idx < highest_idx {
                    continue;
                }
                if tool_info.name == "ask_question" || row.perm_len > 0 || row.status == 9 {
                    immediate_active_phase = Some(SessionPhase::Waiting);
                    immediate_active_detail = if tool_info.name == "ask_question" {
                        "等待你回答确认选项…".to_string()
                    } else {
                        format!("等待批准权限: {}", tool_info.summary)
                    };
                    break;
                } else {
                    immediate_active_phase = Some(SessionPhase::RunningTool);
                    immediate_active_detail = if row.idx < highest_idx {
                        format!("后台执行: {}", tool_info.summary)
                    } else {
                        tool_info.summary
                    };
                    break;
                }
            } else if row.step_type == 15 {
                let planner_info = decode_planner_step(row.payload.as_deref());
                if planner_info.has_visible_text && planner_info.tool_call_count == 0 {
                    immediate_active_phase = Some(SessionPhase::Streaming);
                    immediate_active_detail = "正在流式输出最终回复…".to_string();
                } else {
                    immediate_active_phase = Some(SessionPhase::Thinking);
                    immediate_active_detail = "正在深度思考与规划…".to_string();
                }
                break;
            }
        }

        let ordered_cats = ["编辑", "终端", "子代理", "读取", "检索", "工具"];
        let mut ranked_cats: Vec<(&'static str, u32, usize)> = ordered_cats
            .iter()
            .enumerate()
            .filter_map(|(rank, &key)| {
                let count = *category_counts.get(key)?;
                (count > 0).then_some((key, count, rank))
            })
            .collect();
        ranked_cats.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
        let turn_tool_mix = ranked_cats
            .into_iter()
            .take(2)
            .map(|(k, c, _)| format!("{k} {c}"))
            .collect::<Vec<_>>()
            .join(" · ");

        let mut effective_tail_idx = -1;
        let mut tail_step_type = 0;
        let mut tail_status = 3;
        let mut tail_has_tool_calls = false;
        let mut tail_first_tool_summary = String::new();

        if let Some(first) = effective_tail_row {
            effective_tail_idx = first.idx;
            tail_step_type = first.step_type;
            tail_status = first.status;
            if first.step_type == 15 {
                let p_info = decode_planner_step(first.payload.as_deref());
                tail_has_tool_calls = p_info.tool_call_count > 0;
                tail_first_tool_summary = p_info.first_tool_summary;
            } else if first.step_type == 132 {
                let t_info = decode_generic_tool_step(first.payload.as_deref());
                tail_first_tool_summary = t_info.summary;
            }
        }

        let effective_mtime = cache_key.effective_mtime_secs();
        let record = DbCachedRecord {
            conv_id: conv_id.to_string(),
            cache_key,
            effective_mtime,
            parent_conversation_id: parent_id,
            root_conversation_id: root_id,
            project_id,
            workspace_name,
            subagent_role,
            model_name,
            has_user_step,
            last_user_prompt,
            last_user_at,
            effective_turn_started_at,
            total_steps: total_steps.max(0) as u32,
            turn_tool_count,
            turn_tool_mix,
            immediate_active_phase,
            immediate_active_detail,
            effective_tail_idx,
            ignored_server_restart_tail,
            tail_step_type,
            tail_status,
            tail_has_tool_calls,
            tail_first_tool_summary,
            tail_created_at,
            tail_completed_at,
        };
        self.db_cache.insert(conv_id.to_string(), record.clone());
        Some(record)
    }
}

fn evaluate_phase(
    rec: &DbCachedRecord,
    summary_entry: Option<&SummaryDbEntry>,
    hook_entry: Option<&Value>,
    active_children: &[ActiveSubagent],
    now: DateTime<Utc>,
) -> (SessionPhase, String) {
    // 1. Live active step inside SQLite (`status IN (1, 2, 8, 9)`) always wins immediately
    if let Some(active_phase) = rec.immediate_active_phase {
        return (active_phase, rec.immediate_active_detail.clone());
    }

    // 2. Active child subagent(s)
    if !active_children.is_empty() {
        if let Some(waiting_child) = active_children
            .iter()
            .find(|c| c.phase == SessionPhase::Waiting)
        {
            return (
                SessionPhase::Waiting,
                format!("子代理待确认: {}", waiting_child.role),
            );
        }
        let first = &active_children[0];
        if active_children.len() > 1 {
            return (
                SessionPhase::RunningTool,
                format!("{} 个子代理运行中 · {}", active_children.len(), first.role),
            );
        }
        return (
            SessionPhase::RunningTool,
            format!("子代理 ({}): {}", first.role, first.detail),
        );
    }

    let step_anchor_date = rec
        .tail_completed_at
        .or(rec.tail_created_at)
        .or(rec.effective_turn_started_at)
        .or(rec.last_user_at);
    let db_mtime_date = epoch_secs_to_datetime(rec.effective_mtime);

    // 2b. Authoritative idle signal from Antigravity's conversation_summaries.db
    if let Some(sum) = summary_entry {
        if sum.status == "CASCADE_RUN_STATUS_IDLE" && !sum.not_fully_idle {
            let age_since_write = (now - db_mtime_date).num_milliseconds() as f64 / 1000.0;
            let age_since_step = step_anchor_date
                .map(|d| (now - d).num_milliseconds() as f64 / 1000.0)
                .unwrap_or(age_since_write);
            if age_since_write > 1.5 || age_since_step > 3.0 || rec.ignored_server_restart_tail {
                if rec.tail_status == 5 {
                    return (SessionPhase::Canceled, "用户已中止执行".to_string());
                }
                if rec.tail_step_type == 17 || rec.tail_status == 7 {
                    return (SessionPhase::Error, "执行遇到错误".to_string());
                }
                if rec.tail_step_type == 15 && !rec.tail_has_tool_calls {
                    return (SessionPhase::Completed, "已完成本轮回复".to_string());
                }
                return (SessionPhase::Canceled, "已停止执行".to_string());
            }
        }
    }

    // 3. Lifecycle hook explicitly recorded `Stop` at or after last step
    let hook_event = hook_entry
        .and_then(|h| h.get("lastEvent"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let hook_date = hook_entry
        .and_then(|h| h.get("updatedAt"))
        .and_then(Value::as_str)
        .and_then(parse_iso);
    let ref_step_date = step_anchor_date.unwrap_or(db_mtime_date);

    if hook_event == "Stop" {
        if let Some(h_date) = hook_date {
            if h_date + chrono::Duration::seconds(2) >= ref_step_date {
                let reason = hook_entry
                    .and_then(|h| h.get("terminationReason"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_uppercase();
                if reason == "USER_CANCELED" {
                    return (SessionPhase::Canceled, "用户已中止执行".to_string());
                }
                if matches!(
                    reason.as_str(),
                    "ERROR" | "MAX_INVOCATIONS" | "MAX_TOKEN_BUDGET_EXCEEDED"
                ) {
                    return (SessionPhase::Error, format!("异常中止 ({reason})"));
                }
                return (SessionPhase::Completed, "已完成本轮回复".to_string());
            }
        }
    }

    let age = ((now - ref_step_date).num_milliseconds() as f64 / 1000.0).max(0.0);

    // 4. Evaluate SQLite tail step (`tail_status` in 3/4/5/6/7)
    if rec.tail_status == 5 {
        return (SessionPhase::Canceled, "用户已中止执行".to_string());
    }
    if rec.tail_step_type == 17 || (rec.tail_step_type == 15 && rec.tail_status == 7) {
        return (SessionPhase::Error, "执行遇到错误".to_string());
    }

    match rec.tail_step_type {
        15 => {
            // PLANNER_RESPONSE
            if rec.tail_has_tool_calls {
                if age < 30.0 {
                    let label = if rec.tail_first_tool_summary.is_empty() {
                        "准备执行工具…".to_string()
                    } else {
                        format!("准备执行: {}", rec.tail_first_tool_summary)
                    };
                    (SessionPhase::RunningTool, label)
                } else {
                    (SessionPhase::Canceled, "已停止执行".to_string())
                }
            } else {
                (SessionPhase::Completed, "已完成本轮回复".to_string())
            }
        }
        132 => {
            // GENERIC tool execution
            if rec.tail_status == 6 && age < 180.0 {
                let label = if rec.tail_first_tool_summary.is_empty() {
                    "后台任务运行中…".to_string()
                } else {
                    format!("后台任务: {}", rec.tail_first_tool_summary)
                };
                return (SessionPhase::RunningTool, label);
            }
            if age < 180.0 {
                let msg = if rec.tail_first_tool_summary.is_empty() {
                    "模型正在推理下一步…".to_string()
                } else {
                    format!("推理中 · {}", rec.tail_first_tool_summary)
                };
                return (SessionPhase::Thinking, msg);
            }
            if rec.tail_status == 7 {
                (SessionPhase::Error, "工具报错后已停止".to_string())
            } else {
                (SessionPhase::Canceled, "已停止执行".to_string())
            }
        }
        14 | 101 => {
            if age < 180.0 {
                let msg = if rec.tail_step_type == 101 && rec.turn_tool_count > 0 {
                    "收到任务回执 · 模型推理中…".to_string()
                } else {
                    "收到指令 · 模型正在思考中…".to_string()
                };
                (SessionPhase::Thinking, msg)
            } else {
                (SessionPhase::Canceled, "已停止执行".to_string())
            }
        }
        _ => (SessionPhase::Completed, "已完成本轮回复".to_string()),
    }
}

fn read_step_rows(conn: &Connection, sql: &str, bind_idx: Option<i64>) -> Vec<RawStepRow> {
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let rows_res = match bind_idx {
        Some(idx) => stmt.query([idx]),
        None => stmt.query([]),
    };
    let Ok(mut rows) = rows_res else {
        return Vec::new();
    };

    let mut out = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        out.push(RawStepRow {
            idx: row.get::<_, i64>(0).unwrap_or(0),
            step_type: row.get::<_, i64>(1).unwrap_or(0),
            status: row.get::<_, i64>(2).unwrap_or(0),
            meta: col_blob(row, 3),
            payload: col_blob(row, 4),
            perm_len: row.get::<_, i64>(5).unwrap_or(0),
        });
    }
    out
}

fn query_single_blob(conn: &Connection, sql: &str) -> Option<Vec<u8>> {
    let mut stmt = conn.prepare(sql).ok()?;
    let mut rows = stmt.query([]).ok()?;
    let row = rows.next().ok()??;
    col_blob(row, 0)
}

fn col_blob(row: &rusqlite::Row<'_>, idx: usize) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = row.get(idx).ok()?;
    if bytes.is_empty() {
        None
    } else {
        Some(bytes)
    }
}

fn col_string(row: &rusqlite::Row<'_>, idx: usize) -> String {
    row.get::<_, Option<String>>(idx)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn classify_system_message_step(payload: Option<&[u8]>, conv_id: &str) -> SystemMessageKind {
    let Some(payload) = payload else {
        return SystemMessageKind::Passive;
    };
    let pf = proto::decode(payload);
    let Some(b114) = proto::last_bytes(&pf, 114) else {
        return SystemMessageKind::Passive;
    };
    if b114.is_empty() {
        return SystemMessageKind::Passive;
    }
    let text = String::from_utf8_lossy(b114);
    if text.contains("stopped due to server restart") {
        return SystemMessageKind::ServerRestart;
    }
    if !conv_id.is_empty() && text.contains(&format!("sender={conv_id}/task-")) {
        return SystemMessageKind::TaskContinuation;
    }
    if text.contains("priority=MESSAGE_PRIORITY_LOW")
        || text.contains("[BROWSER_HOST_FACTS")
        || text.contains("[WEBVIEW_BROWSER_HUD]")
        || text.contains("<latest_browser_step_result")
    {
        return SystemMessageKind::Passive;
    }
    SystemMessageKind::Trigger
}

struct PlannerStepInfo {
    has_visible_text: bool,
    tool_call_count: usize,
    first_tool_summary: String,
    has_ask_question: bool,
}

fn decode_planner_step(payload: Option<&[u8]>) -> PlannerStepInfo {
    let empty = PlannerStepInfo {
        has_visible_text: false,
        tool_call_count: 0,
        first_tool_summary: String::new(),
        has_ask_question: false,
    };
    let Some(payload) = payload else {
        return empty;
    };
    let pf = proto::decode(payload);
    let Some(p20) = proto::last_bytes(&pf, 20) else {
        return empty;
    };
    let pr = proto::decode(p20);
    let has_visible_text = !proto::last_string(&pr, 1).is_empty();
    let calls = proto::all_bytes(&pr, 7);
    let mut first_tool_summary = String::new();
    let mut has_ask_question = false;

    for (idx, call_raw) in calls.iter().enumerate() {
        let cf = proto::decode(call_raw);
        let name = proto::last_string(&cf, 2);
        if name == "ask_question" {
            has_ask_question = true;
        }
        if idx == 0 {
            let args_json = proto::last_string(&cf, 3);
            first_tool_summary = format_tool_description(&name, &args_json).0;
        }
    }

    PlannerStepInfo {
        has_visible_text,
        tool_call_count: calls.len(),
        first_tool_summary,
        has_ask_question,
    }
}

struct GenericToolStepInfo {
    name: String,
    summary: String,
    is_daemon: bool,
}

fn decode_generic_tool_step(payload: Option<&[u8]>) -> GenericToolStepInfo {
    let fallback = || GenericToolStepInfo {
        name: String::new(),
        summary: "正在调用工具…".to_string(),
        is_daemon: false,
    };
    let Some(payload) = payload else {
        return fallback();
    };
    let pf = proto::decode(payload);
    let Some(p5) = proto::last_bytes(&pf, 5) else {
        return fallback();
    };
    let m5 = proto::decode(p5);
    let Some(tc_raw) = proto::last_bytes(&m5, 4) else {
        return fallback();
    };
    let tc = proto::decode(tc_raw);
    let name = proto::last_string(&tc, 2);
    let args_json = proto::last_string(&tc, 3);
    let (summary, is_daemon) = format_tool_description(&name, &args_json);
    GenericToolStepInfo {
        name,
        summary,
        is_daemon,
    }
}

fn format_tool_description(name: &str, args_json: &str) -> (String, bool) {
    let args = if !args_json.is_empty() {
        serde_json::from_str::<Value>(args_json)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    } else {
        serde_json::Map::new()
    };

    let is_daemon = args
        .get("IsDaemon")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let summary_field = args
        .get("toolSummary")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let path_str = args
        .get("Path")
        .or_else(|| args.get("TargetFile"))
        .or_else(|| args.get("ScriptPath"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let file_name = if path_str.is_empty() {
        String::new()
    } else {
        path_basename(path_str)
    };

    if name == "ask_question" {
        return ("等待你回答确认选项…".to_string(), false);
    }
    if !summary_field.is_empty() {
        return (summary_field.to_string(), is_daemon);
    }

    match name {
        "run_command" => {
            let cmd = args
                .get("CommandLine")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let desc = if cmd.is_empty() {
                "执行终端命令".to_string()
            } else {
                format!("终端: {}", cmd.chars().take(40).collect::<String>())
            };
            (desc, is_daemon)
        }
        "write_file" | "edit_file" => {
            let desc = if file_name.is_empty() {
                "编辑代码文件".to_string()
            } else {
                format!("编辑: {file_name}")
            };
            (desc, false)
        }
        "read_file" => {
            let desc = if file_name.is_empty() {
                "读取文件".to_string()
            } else {
                format!("读取: {file_name}")
            };
            (desc, false)
        }
        "invoke_subagent" => {
            let role = args
                .get("Role")
                .or_else(|| args.get("TypeName"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let desc = if role.is_empty() {
                "调用子代理".to_string()
            } else {
                format!("子代理: {role}")
            };
            (desc, false)
        }
        "search_web" => {
            let q = args.get("query").and_then(Value::as_str).unwrap_or("");
            let desc = if q.is_empty() {
                "搜索网页".to_string()
            } else {
                format!("搜索: {}", q.chars().take(34).collect::<String>())
            };
            (desc, false)
        }
        "call_mcp_tool" => {
            let srv = args.get("ServerName").and_then(Value::as_str).unwrap_or("");
            let tl = args.get("ToolName").and_then(Value::as_str).unwrap_or("");
            let desc = if tl.is_empty() {
                "调用 MCP 工具".to_string()
            } else if srv.is_empty() {
                format!("MCP: {tl}")
            } else {
                format!("MCP: {srv}/{tl}")
            };
            (desc, false)
        }
        _ => {
            let desc = if name.is_empty() {
                "调用工具中…".to_string()
            } else {
                format!("调用: {name}")
            };
            (desc, is_daemon)
        }
    }
}

pub fn clean_user_prompt(raw: &str) -> String {
    let mut text = raw.trim();
    if let Some(rest) = text.strip_prefix("@[Quote]") {
        text = rest.trim();
    }
    let lower = text.to_ascii_lowercase();
    if let Some(start_idx) = lower.find("<user_request>") {
        let after_open = start_idx + "<user_request>".len();
        if let Some(rel_end) = lower[after_open..].find("</user_request>") {
            text = &text[after_open..after_open + rel_end];
        }
    }
    let lower2 = text.to_ascii_lowercase();
    if let Some(meta_idx) = lower2.find("<additional_metadata>") {
        text = &text[..meta_idx];
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(120).collect()
}

/// Reads fallback conversation title from `annotations/<conv_id>.pbtxt`.
pub fn read_annotation_title(annotations_dir: &Path, conv_id: &str) -> String {
    let ann_path = annotations_dir.join(format!("{conv_id}.pbtxt"));
    let Ok(text) = fs::read_to_string(&ann_path) else {
        return String::new();
    };
    parse_pbtxt_title(&text)
}

pub fn parse_pbtxt_title(text: &str) -> String {
    let mut search_offset = 0usize;
    while let Some(rel) = text[search_offset..].find("title:") {
        let key_start = search_offset + rel;
        let valid_boundary = key_start == 0
            || text[..key_start]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_alphanumeric() && c != '_');
        let after_key = &text[key_start + "title:".len()..];
        if valid_boundary {
            let trimmed = after_key.trim_start_matches([' ', '\t']);
            if let Some(rest) = trimmed.strip_prefix('"') {
                let mut out = String::new();
                let mut escaped = false;
                for ch in rest.chars() {
                    if escaped {
                        match ch {
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            'n' => out.push('\n'),
                            't' => out.push('\t'),
                            other => {
                                out.push('\\');
                                out.push(other);
                            }
                        }
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        return out.trim().to_string();
                    } else {
                        out.push(ch);
                    }
                }
            }
        }
        search_offset = key_start + "title:".len();
    }
    String::new()
}

fn can_reuse_cached_db_key(
    is_windows: bool,
    rank: usize,
    in_wal_probe_set: bool,
    is_dirty: bool,
    is_cached_active: bool,
    meta_matches: bool,
) -> bool {
    if is_cached_active || !meta_matches {
        return false;
    }
    if is_windows {
        rank >= WINDOWS_HOT_WAL_PROBE_COUNT && !in_wal_probe_set
    } else {
        !is_dirty
    }
}

struct DbStatMeta {
    db_mtime: Option<SystemTime>,
    db_size: u64,
    wal_mtime: Option<SystemTime>,
    wal_size: u64,
}

impl DbStatMeta {
    fn effective_mtime_secs(&self) -> f64 {
        let db_secs = self.db_mtime.map(system_time_to_secs).unwrap_or(0.0);
        let wal_secs = self.wal_mtime.map(system_time_to_secs).unwrap_or(0.0);
        db_secs.max(wal_secs)
    }
}

fn stat_db_metadata(db_path: &Path) -> Option<DbStatMeta> {
    let db_meta = fs::metadata(db_path).ok()?;
    let db_mtime = db_meta.modified().ok();
    let db_size = db_meta.len();
    let wal_path = wal_path_for(db_path);
    let (wal_mtime, wal_size) = match fs::metadata(&wal_path) {
        Ok(m) => (m.modified().ok(), m.len()),
        Err(_) => (None, 0),
    };
    Some(DbStatMeta {
        db_mtime,
        db_size,
        wal_mtime,
        wal_size,
    })
}

fn cached_annotation_title(
    annotations_dir: &Path,
    conv_id: &str,
    cache: &mut HashMap<String, (Option<FileSignature>, String)>,
) -> String {
    let ann_path = annotations_dir.join(format!("{conv_id}.pbtxt"));
    let sig = FileSignature::from_path(&ann_path);
    if let Some((cached_sig, cached_title)) = cache.get(conv_id) {
        if *cached_sig == sig {
            return cached_title.clone();
        }
    }
    let title = if sig.is_some() {
        fs::read_to_string(&ann_path)
            .map(|text| parse_pbtxt_title(&text))
            .unwrap_or_default()
    } else {
        String::new()
    };
    if cache.len() >= MAX_ANNOTATION_CACHE_ENTRIES && !cache.contains_key(conv_id) {
        cache.clear();
    }
    cache.insert(conv_id.to_string(), (sig, title.clone()));
    title
}

fn refresh_cached_session_map(
    path: &Path,
    sig_slot: &mut Option<FileSignature>,
    map_slot: &mut HashMap<String, Value>,
) {
    let sig = FileSignature::from_path(path);
    if *sig_slot == sig {
        return;
    }
    *sig_slot = sig;
    if sig.is_none() {
        map_slot.clear();
        return;
    }
    *map_slot = read_session_map(path);
}

fn read_session_map(path: &Path) -> HashMap<String, Value> {
    let Ok(bytes) = fs::read(path) else {
        return HashMap::new();
    };
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return HashMap::new();
    };
    let Some(Value::Object(sessions)) = root.get("sessions") else {
        return HashMap::new();
    };
    sessions
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn parse_first_workspace_uri_json(ws_json: &str) -> String {
    if ws_json.is_empty() {
        return String::new();
    }
    let Ok(arr) = serde_json::from_str::<Vec<String>>(ws_json) else {
        return String::new();
    };
    let Some(first) = arr.first() else {
        return String::new();
    };
    workspace_name_from_uri(first)
}

fn workspace_name_from_uri(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_scheme = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let decoded = percent_decode(without_scheme);
    path_basename(&decoded)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn extract_workspace_name_from_hook(hook: Option<&Value>) -> String {
    let Some(obj) = hook.and_then(Value::as_object) else {
        return String::new();
    };
    if let Some(Value::Array(arr)) = obj.get("workspacePaths") {
        if let Some(first) = arr.first().and_then(Value::as_str) {
            if !first.trim().is_empty() {
                return path_basename(first);
            }
        }
    }
    if let Some(cwd) = obj.get("cwd").and_then(Value::as_str) {
        if !cwd.trim().is_empty() {
            return path_basename(cwd);
        }
    }
    String::new()
}

pub fn shorten_model_name(raw: &str) -> String {
    let mut s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if let Some(idx) = s.rfind('/') {
        s = &s[idx + 1..];
    }
    if let Some(idx) = s.find(':') {
        s = &s[..idx];
    }
    s.to_string()
}

fn first_non_empty(candidates: &[&str]) -> String {
    for c in candidates {
        let trimmed = c.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    String::new()
}

pub fn parse_iso(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("0001-") {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Some(space_idx) = trimmed.find(' ') {
        let mut normalized = trimmed.to_string();
        normalized.replace_range(space_idx..=space_idx, "T");
        if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
            return Some(dt.with_timezone(&Utc));
        }
    }
    None
}

fn max_date(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Builds the sidecar-compatible `helper_status.json` payload matching `AgyFloatingHud.swift`.
pub fn build_helper_status_json(snapshot: &HudEngineSnapshot, has_hardware_notch: bool) -> Value {
    let check_now = snapshot.generated_at;
    let serialized_sessions: Vec<Value> = snapshot
        .sessions
        .iter()
        .map(|s| {
            let mut obj = serde_json::Map::new();
            obj.insert("id".to_string(), json!(s.id));
            obj.insert("shortId".to_string(), json!(s.short_id));
            obj.insert("projectId".to_string(), json!(s.project_id));
            obj.insert("conversationTitle".to_string(), json!(s.conversation_title));
            obj.insert("workspaceName".to_string(), json!(s.workspace_name));
            obj.insert("displayTitle".to_string(), json!(s.display_title()));
            obj.insert("modelShortName".to_string(), json!(s.model_short_name));
            obj.insert("promptTitle".to_string(), json!(s.prompt_title));
            obj.insert("phase".to_string(), json!(s.phase.as_str()));
            obj.insert("stage".to_string(), json!(s.lifecycle_stage()));
            obj.insert(
                "progress".to_string(),
                json!((s.estimated_progress(check_now) * 100.0).round() as i64),
            );
            obj.insert("turnToolCount".to_string(), json!(s.turn_tool_count));
            obj.insert("turnToolMix".to_string(), json!(s.turn_tool_mix));
            obj.insert("detailText".to_string(), json!(s.detail_text));
            obj.insert("stepCount".to_string(), json!(s.step_count));
            obj.insert(
                "timeBadge".to_string(),
                json!(s.primary_time_badge(check_now)),
            );
            obj.insert(
                "updatedAt".to_string(),
                json!(s.updated_at.to_rfc3339_opts(SecondsFormat::Millis, true)),
            );
            if let Some(ts) = &s.task_stats {
                obj.insert("taskStats".to_string(), json!(ts));
            }
            Value::Object(obj)
        })
        .collect();

    let s = &snapshot.settings;
    json!({
        "pid": std::process::id(),
        "running": true,
        "visible": s.visible,
        "pinnedExpanded": s.pinned_expanded,
        "soundEnabled": s.sound_enabled,
        "autoDimIdle": s.auto_dim_idle,
        "opacity": s.clamped_opacity(),
        "positionPreset": s.position_preset,
        "styleMode": s.resolved_style_mode().as_str(),
        "theme": s.resolved_theme().as_str(),
        "collapsedStyle": s.resolved_collapsed_style_for(has_hardware_notch).as_str(),
        "hoverMorph": s.resolved_hover_morph().as_str(),
        "hoverDelay": s.resolved_hover_delay(),
        "activeCount": snapshot.active_count(),
        "totalTracked": snapshot.sessions.len(),
        "sessions": serialized_sessions,
        "updatedAt": check_now.to_rfc3339_opts(SecondsFormat::Millis, true),
    })
}

/// Deterministic fingerprint of `helper_status.json` excluding volatile wall-clock fields
/// (`updatedAt` / ticking `timeBadge`) so idle periods perform zero disk writes.
fn helper_status_fingerprint(snapshot: &HudEngineSnapshot, has_hardware_notch: bool) -> String {
    let s = &snapshot.settings;
    let sessions_key: Vec<Value> = snapshot
        .sessions
        .iter()
        .map(|sess| {
            json!({
                "id": sess.id,
                "projectId": sess.project_id,
                "title": sess.conversation_title,
                "ws": sess.workspace_name,
                "model": sess.model_short_name,
                "prompt": sess.prompt_title,
                "phase": sess.phase.as_str(),
                "detail": sess.detail_text,
                "steps": sess.step_count,
                "tools": sess.turn_tool_count,
                "mix": sess.turn_tool_mix,
                "taskStats": sess.task_stats,
                "updatedAt": sess.updated_at.timestamp_millis(),
                "completedAt": sess.completed_at.map(|d| d.timestamp_millis()),
            })
        })
        .collect();

    let key = json!({
        "visible": s.visible,
        "pinnedExpanded": s.pinned_expanded,
        "soundEnabled": s.sound_enabled,
        "autoDimIdle": s.auto_dim_idle,
        "opacity": (s.clamped_opacity() * 100.0).round() as i64,
        "positionPreset": s.position_preset,
        "styleMode": s.resolved_style_mode().as_str(),
        "theme": s.resolved_theme().as_str(),
        "collapsedStyle": s.resolved_collapsed_style_for(has_hardware_notch).as_str(),
        "hoverMorph": s.resolved_hover_morph().as_str(),
        "hoverDelay": (s.resolved_hover_delay() * 100.0).round() as i64,
        "sessions": sessions_key,
    });
    key.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::test_encode::{encode_timestamp, write_bytes_field, write_string_field};
    use tempfile::TempDir;

    const ROOT_CID: &str = "11111111-2222-3333-4444-555555555555";
    const SUB_CID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    fn encode_step_meta(created_secs: i64, completed_secs: Option<i64>) -> Vec<u8> {
        let mut buf = Vec::new();
        let ts1 = encode_timestamp(created_secs, 0);
        write_bytes_field(&mut buf, 1, &ts1);
        if let Some(c) = completed_secs {
            let ts8 = encode_timestamp(c, 0);
            write_bytes_field(&mut buf, 8, &ts8);
        }
        buf
    }

    fn encode_user_payload(prompt: &str) -> Vec<u8> {
        let mut inner = Vec::new();
        write_string_field(&mut inner, 2, prompt);
        let mut payload = Vec::new();
        write_bytes_field(&mut payload, 19, &inner);
        payload
    }

    fn encode_planner_payload(visible_text: &str, tool_calls: &[(&str, &str)]) -> Vec<u8> {
        let mut pr = Vec::new();
        if !visible_text.is_empty() {
            write_string_field(&mut pr, 1, visible_text);
        }
        for (name, args_json) in tool_calls {
            let mut tc = Vec::new();
            write_string_field(&mut tc, 2, name);
            write_string_field(&mut tc, 3, args_json);
            write_bytes_field(&mut pr, 7, &tc);
        }
        let mut payload = Vec::new();
        write_bytes_field(&mut payload, 20, &pr);
        payload
    }

    fn encode_tool_payload(name: &str, args_json: &str) -> Vec<u8> {
        let mut tc = Vec::new();
        write_string_field(&mut tc, 2, name);
        write_string_field(&mut tc, 3, args_json);
        let mut m5 = Vec::new();
        write_bytes_field(&mut m5, 4, &tc);
        let mut payload = Vec::new();
        write_bytes_field(&mut payload, 5, &m5);
        payload
    }

    fn encode_system_payload(text: &str) -> Vec<u8> {
        let mut payload = Vec::new();
        write_string_field(&mut payload, 114, text);
        payload
    }

    fn encode_trajectory_meta(
        parent_id: &str,
        root_id: &str,
        ws_uri: &str,
        project_id: &str,
        subagent_role: &str,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        if !parent_id.is_empty() {
            write_string_field(&mut buf, 5, parent_id);
        }
        if !root_id.is_empty() {
            write_string_field(&mut buf, 6, root_id);
        }
        if !ws_uri.is_empty() {
            write_string_field(&mut buf, 7, ws_uri);
        }
        if !project_id.is_empty() {
            write_string_field(&mut buf, 18, project_id);
        }
        if !subagent_role.is_empty() {
            let mut sub = Vec::new();
            write_string_field(&mut sub, 2, subagent_role);
            write_bytes_field(&mut buf, 8, &sub);
        }
        buf
    }

    fn create_conv_db(path: &Path, wal_mode: bool) -> Connection {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        if wal_mode {
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        }
        conn.execute_batch(
            "CREATE TABLE trajectory_metadata_blob (data BLOB);
             CREATE TABLE gen_metadata (idx INTEGER, data BLOB);
             CREATE TABLE steps (
                 idx INTEGER PRIMARY KEY,
                 step_type INTEGER,
                 status INTEGER,
                 metadata BLOB,
                 step_payload BLOB,
                 permissions BLOB
             );",
        )
        .unwrap();
        conn
    }

    fn create_summaries_db(path: &Path) -> Connection {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                 conversation_id TEXT PRIMARY KEY,
                 title TEXT,
                 preview TEXT,
                 status TEXT,
                 not_fully_idle INTEGER,
                 parent_conversation_id TEXT,
                 workspace_uris TEXT,
                 project_id TEXT,
                 last_modified_time TEXT,
                 last_user_input_time TEXT
             );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn sqlite_opens_strictly_read_only_and_builds_cross_platform_uris() {
        assert_eq!(
            build_sqlite_uri(Path::new("/tmp/a b/c#1?x%2.db"), "mode=ro"),
            "file:/tmp/a b/c%231%3Fx%252.db?mode=ro"
        );
        assert_eq!(
            build_sqlite_uri(Path::new("C:\\Users\\Alice\\conv.db"), "mode=ro"),
            "file:/C:/Users/Alice/conv.db?mode=ro"
        );

        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("ro.db");
        let rw = create_conv_db(&db_path, true);
        drop(rw);

        let ro = open_sqlite_read_only(&db_path).expect("should open read-only");
        // Verify PRAGMA query_only = ON prevents any writes
        let write_attempt = ro.execute("CREATE TABLE forbidden (x INT);", []);
        assert!(write_attempt.is_err());
    }

    #[test]
    fn windows_ntfs_wal_change_detected_even_when_mtime_is_frozen() {
        let tmp = TempDir::new().unwrap();
        let paths = HudPaths::from_dirs(tmp.path().join("app"), tmp.path().join("plugin"));
        let db_path = paths.conversations_dir.join(format!("{ROOT_CID}.db"));
        let wal_path = wal_path_for(&db_path);

        let base_ts = 1_766_700_000i64;
        let now = DateTime::from_timestamp(base_ts + 25, 0).unwrap();

        let rw = create_conv_db(&db_path, true);
        let traj = encode_trajectory_meta("", ROOT_CID, "file:///workspace/hud-rs", "proj-1", "");
        rw.execute(
            "INSERT INTO trajectory_metadata_blob (data) VALUES (?1);",
            [&traj],
        )
        .unwrap();
        rw.execute(
            "INSERT INTO steps (idx, step_type, status, metadata, step_payload, permissions) VALUES (0, 14, 3, ?1, ?2, NULL);",
            rusqlite::params![
                encode_step_meta(base_ts, Some(base_ts + 1)),
                encode_user_payload("<USER_REQUEST>Build Rust HUD</USER_REQUEST>")
            ],
        )
        .unwrap();

        let settings = HudSettings::default();
        let mut engine = HudEngine::new(paths.clone());

        // Initial seed: Thinking (no alerts emitted on initial seed)
        let snap1 = engine.refresh_at(&settings, now);
        assert_eq!(snap1.sessions.len(), 1);
        assert_eq!(snap1.sessions[0].phase, SessionPhase::Thinking);
        assert!(snap1.alerts.is_empty());

        // Snapshot exact mtimes of both .db and .db-wal before appending a WAL frame
        assert!(wal_path.is_file(), "WAL file must exist in WAL mode");
        let orig_db_mtime = fs::metadata(&db_path).unwrap().modified().unwrap();
        let orig_wal_mtime = fs::metadata(&wal_path).unwrap().modified().unwrap();
        let key_before = DbCacheKey::compute(&db_path).unwrap();

        // Append completed PLANNER_RESPONSE into WAL (wal_autocheckpoint=0 keeps it in -wal)
        rw.execute(
            "INSERT INTO steps (idx, step_type, status, metadata, step_payload, permissions) VALUES (1, 15, 3, ?1, ?2, NULL);",
            rusqlite::params![
                encode_step_meta(base_ts + 5, Some(base_ts + 20)),
                encode_planner_payload("Done implementing Rust HUD", &[])
            ],
        )
        .unwrap();

        // Explicitly freeze BOTH .db and .db-wal mtimes back to their original values (simulating Windows NTFS lag!)
        File::options()
            .write(true)
            .open(&db_path)
            .unwrap()
            .set_modified(orig_db_mtime)
            .unwrap();
        File::options()
            .write(true)
            .open(&wal_path)
            .unwrap()
            .set_modified(orig_wal_mtime)
            .unwrap();

        let key_after = DbCacheKey::compute(&db_path).unwrap();
        assert_eq!(key_before.db_mtime, key_after.db_mtime);
        assert_eq!(key_before.wal_mtime, key_after.wal_mtime);
        assert_ne!(
            key_before, key_after,
            "DbCacheKey must change when WAL size or 32-byte header changes even with identical mtime"
        );

        // Engine MUST re-read SQLite, observe Completed, and fire a Completed alert!
        let snap2 = engine.refresh_at(&settings, now);
        assert_eq!(snap2.sessions[0].phase, SessionPhase::Completed);
        assert_eq!(snap2.alerts.len(), 1);
        assert_eq!(snap2.alerts[0].sound, AlertSound::Completed);
        assert!(matches!(snap2.alerts[0].banner, FlashBanner::Completed(_)));

        // Also verify same-size 32-byte WAL header mutation (real SQLite RESTART checkpoint resets
        // WAL salts/frames in place without truncating wal_size) with frozen mtimes!
        rw.execute_batch("PRAGMA wal_checkpoint(RESTART);").unwrap();
        rw.execute(
            "INSERT INTO steps (idx, step_type, status, metadata, step_payload, permissions) VALUES (2, 14, 3, ?1, ?2, NULL);",
            rusqlite::params![
                encode_step_meta(base_ts + 22, Some(base_ts + 23)),
                encode_user_payload("<USER_REQUEST>Follow-up task</USER_REQUEST>")
            ],
        )
        .unwrap();
        File::options()
            .write(true)
            .open(&db_path)
            .unwrap()
            .set_modified(orig_db_mtime)
            .unwrap();
        File::options()
            .write(true)
            .open(&wal_path)
            .unwrap()
            .set_modified(orig_wal_mtime)
            .unwrap();

        let key_restarted = DbCacheKey::compute(&db_path).unwrap();
        assert_eq!(key_restarted.db_mtime, key_after.db_mtime);
        assert_eq!(key_restarted.wal_mtime, key_after.wal_mtime);
        assert_eq!(key_restarted.wal_size, key_after.wal_size);
        assert_ne!(
            key_restarted.wal_header, key_after.wal_header,
            "SQLite WAL RESTART must rotate the 32-byte WAL header"
        );
        assert_ne!(key_restarted, key_after);

        let snap3 = engine.refresh_at(&settings, now);
        assert_eq!(snap3.sessions[0].phase, SessionPhase::Thinking);
        assert_eq!(snap3.sessions[0].prompt_title, "Follow-up task");
    }

    #[test]
    fn active_steps_is_daemon_skip_subagents_and_restart_housekeeping() {
        let tmp = TempDir::new().unwrap();
        let paths = HudPaths::from_dirs(tmp.path().join("app"), tmp.path().join("plugin"));
        let base_ts = 1_766_700_000i64;
        let now = DateTime::from_timestamp(base_ts + 30, 0).unwrap();

        // Fallback title in annotations/<id>.pbtxt
        fs::create_dir_all(&paths.annotations_dir).unwrap();
        fs::write(
            paths.annotations_dir.join(format!("{ROOT_CID}.pbtxt")),
            "title: \"Annotated \\\"HUD\\\" Task\"\n",
        )
        .unwrap();

        // Root conversation: USER_INPUT -> background IsDaemon run_command (still status 2!) -> edit_file (done) -> PLANNER_RESPONSE (done)
        let root_db_path = paths.conversations_dir.join(format!("{ROOT_CID}.db"));
        let root_rw = create_conv_db(&root_db_path, true);
        let root_traj = encode_trajectory_meta("", ROOT_CID, "file:///repo/agy", "proj-9", "");
        root_rw
            .execute(
                "INSERT INTO trajectory_metadata_blob (data) VALUES (?1);",
                [&root_traj],
            )
            .unwrap();
        root_rw
            .execute(
                "INSERT INTO steps VALUES (0, 14, 3, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts, Some(base_ts + 1)),
                    encode_user_payload("Start dev server and finish")
                ],
            )
            .unwrap();
        root_rw
            .execute(
                "INSERT INTO steps VALUES (1, 132, 2, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts + 2, None),
                    encode_tool_payload(
                        "run_command",
                        r#"{"CommandLine":"npm run dev","IsDaemon":true}"#
                    )
                ],
            )
            .unwrap();
        root_rw
            .execute(
                "INSERT INTO steps VALUES (2, 132, 3, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts + 3, Some(base_ts + 4)),
                    encode_tool_payload("edit_file", r#"{"TargetFile":"/repo/agy/lib.rs"}"#)
                ],
            )
            .unwrap();
        root_rw
            .execute(
                "INSERT INTO steps VALUES (3, 15, 3, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts + 5, Some(base_ts + 10)),
                    encode_planner_payload("All set!", &[])
                ],
            )
            .unwrap();

        let settings = HudSettings::default();
        let mut engine = HudEngine::new(paths.clone());

        // Because step 1 has IsDaemon=true and idx < highest_idx(3), root must be Completed (not stuck RunningTool)
        let snap1 = engine.refresh_at(&settings, now);
        assert_eq!(snap1.sessions.len(), 1);
        assert_eq!(snap1.sessions[0].phase, SessionPhase::Completed);
        assert_eq!(
            snap1.sessions[0].conversation_title,
            "Annotated \"HUD\" Task"
        );
        assert_eq!(snap1.sessions[0].turn_tool_count, 2);
        assert!(snap1.sessions[0].turn_tool_mix.contains("编辑 1"));

        // Now spawn an active child subagent linked via rootConversationId waiting on ask_question
        let sub_db_path = paths.conversations_dir.join(format!("{SUB_CID}.db"));
        let sub_rw = create_conv_db(&sub_db_path, true);
        let sub_traj = encode_trajectory_meta(ROOT_CID, ROOT_CID, "", "proj-9", "verifier");
        sub_rw
            .execute(
                "INSERT INTO trajectory_metadata_blob (data) VALUES (?1);",
                [&sub_traj],
            )
            .unwrap();
        sub_rw
            .execute(
                "INSERT INTO steps VALUES (0, 132, 9, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts + 15, None),
                    encode_tool_payload("ask_question", "{}")
                ],
            )
            .unwrap();

        engine.mark_conversations_dir_dirty();
        let snap2 = engine.refresh_at(&settings, now);
        // Subagent is NOT listed separately; it elevates parent to Waiting and increments turn_tool_count
        assert_eq!(snap2.sessions.len(), 1);
        assert_eq!(snap2.sessions[0].id, ROOT_CID);
        assert_eq!(snap2.sessions[0].phase, SessionPhase::Waiting);
        assert!(snap2.sessions[0].detail_text.contains("verifier"));
        assert_eq!(snap2.sessions[0].turn_tool_count, 3);

        // Complete the subagent and inject unsolicited server-restart housekeeping into root DB
        sub_rw
            .execute("UPDATE steps SET status = 3 WHERE idx = 0;", [])
            .unwrap();
        sub_rw
            .execute(
                "INSERT INTO steps VALUES (1, 15, 3, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts + 18, Some(base_ts + 19)),
                    encode_planner_payload("Subagent done", &[])
                ],
            )
            .unwrap();

        let restart_ts = base_ts + 86_400;
        root_rw
            .execute(
                "INSERT INTO steps VALUES (4, 101, 3, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(restart_ts, Some(restart_ts)),
                    encode_system_payload(
                        "All your background tasks have been stopped due to server restart."
                    )
                ],
            )
            .unwrap();
        root_rw
            .execute(
                "INSERT INTO steps VALUES (5, 132, 2, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(restart_ts + 2, None),
                    encode_tool_payload("run_command", r#"{"CommandLine":"echo check"}"#)
                ],
            )
            .unwrap();

        let snap3 = engine.refresh_at(
            &settings,
            DateTime::from_timestamp(restart_ts + 5, 0).unwrap(),
        );
        assert_eq!(snap3.sessions.len(), 1);
        assert_eq!(snap3.sessions[0].phase, SessionPhase::Completed);
        assert_eq!(
            snap3.sessions[0].completed_at,
            Some(DateTime::from_timestamp(base_ts + 10, 0).unwrap())
        );
    }

    #[test]
    fn summaries_idle_override_clear_dismiss_and_change_only_helper_status() {
        let tmp = TempDir::new().unwrap();
        let paths = HudPaths::from_dirs(tmp.path().join("app"), tmp.path().join("plugin"));
        let base_ts = 1_766_700_000i64;
        let now = DateTime::from_timestamp(base_ts + 20, 0).unwrap();

        let db_path = paths.conversations_dir.join(format!("{ROOT_CID}.db"));
        let rw = create_conv_db(&db_path, false);
        rw.execute(
            "INSERT INTO steps VALUES (0, 14, 3, ?1, ?2, NULL);",
            rusqlite::params![
                encode_step_meta(base_ts, Some(base_ts + 1)),
                encode_user_payload("Check summary idle override")
            ],
        )
        .unwrap();
        drop(rw);

        // Summary DB says CASCADE_RUN_STATUS_IDLE with not_fully_idle=0 -> overrides Thinking to Canceled
        let sum_rw = create_summaries_db(&paths.summaries_db);
        sum_rw
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, 'Summary Title', '', 'CASCADE_RUN_STATUS_IDLE', 0, '', '[\"file:///ws/demo%20app\"]', 'p-1', '2025-12-26T00:00:00Z', '2025-12-26T00:00:00Z');",
                [ROOT_CID],
            )
            .unwrap();
        drop(sum_rw);

        let mut settings = HudSettings::default();
        let mut engine = HudEngine::new(paths.clone());

        let snap = engine.refresh_at(&settings, now);
        assert_eq!(snap.sessions.len(), 1);
        assert_eq!(snap.sessions[0].conversation_title, "Summary Title");
        assert_eq!(snap.sessions[0].workspace_name, "demo app");
        assert_eq!(snap.sessions[0].phase, SessionPhase::Canceled);

        // Change-only helper_status.json: writes once on first call, skips while idle even after 60s
        let t0 = Instant::now();
        assert!(engine.write_helper_status_if_needed(&snap, false, t0));
        assert!(!engine.write_helper_status_if_needed(&snap, false, t0 + Duration::from_secs(60)));
        assert!(paths.helper_status_file.is_file());

        // Active heartbeat: when active, skips at +10s and writes at +30s
        let mut active_snap = snap.clone();
        active_snap.sessions[0].phase = SessionPhase::Thinking;
        assert!(engine.write_helper_status_if_needed(
            &active_snap,
            false,
            t0 + Duration::from_secs(61)
        ));
        assert!(!engine.write_helper_status_if_needed(
            &active_snap,
            false,
            t0 + Duration::from_secs(71)
        ));
        assert!(engine.write_helper_status_if_needed(
            &active_snap,
            false,
            t0 + Duration::from_secs(92)
        ));

        // cleared_completed_before hides finished session
        crate::settings::clear_completed_sessions(&mut settings, &snap.sessions, now);
        let snap_cleared = engine.refresh_at(&settings, now);
        assert!(snap_cleared.sessions.is_empty());
    }

    #[test]
    fn can_reuse_cached_db_key_windows_and_unix_policies() {
        // Common guards: active cached DB or mismatched metadata must never reuse
        assert!(!can_reuse_cached_db_key(true, 10, false, false, true, true));
        assert!(!can_reuse_cached_db_key(
            true, 10, false, false, false, false
        ));
        assert!(!can_reuse_cached_db_key(
            false, 10, false, false, true, true
        ));
        assert!(!can_reuse_cached_db_key(
            false, 10, false, false, false, false
        ));

        // Windows: probes top 4 hot DBs and anything in wal_probe_set; skips cold unchanged idle DBs
        assert!(!can_reuse_cached_db_key(true, 0, false, false, false, true));
        assert!(!can_reuse_cached_db_key(true, 3, false, false, false, true));
        assert!(can_reuse_cached_db_key(true, 4, false, false, false, true));
        assert!(!can_reuse_cached_db_key(true, 12, true, false, false, true));

        // Non-Windows: skips unchanged idle DBs unless explicitly marked dirty
        assert!(can_reuse_cached_db_key(false, 0, true, false, false, true));
        assert!(!can_reuse_cached_db_key(false, 0, true, true, false, true));
    }

    #[test]
    fn dirty_older_db_surfaces_and_annotation_cache_skips_when_summary_present() {
        let tmp = TempDir::new().unwrap();
        let paths = HudPaths::from_dirs(tmp.path().join("app"), tmp.path().join("plugin"));
        let base_ts = 1_766_700_000i64;
        let now = DateTime::from_timestamp(base_ts + 20, 0).unwrap();

        let sum_rw = create_summaries_db(&paths.summaries_db);
        let oldest_cid = "00000000-0000-0000-0000-000000000099";

        for i in 0..45usize {
            let cid = format!("11111111-1111-1111-1111-{i:012}");
            let db_path = paths.conversations_dir.join(format!("{cid}.db"));
            let rw = create_conv_db(&db_path, false);
            rw.execute(
                "INSERT INTO steps VALUES (0, 14, 3, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts + i as i64, Some(base_ts + i as i64 + 1)),
                    encode_user_payload("Newer session")
                ],
            )
            .unwrap();
            rw.execute(
                "INSERT INTO steps VALUES (1, 15, 3, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts + i as i64 + 1, Some(base_ts + i as i64 + 2)),
                    encode_planner_payload("Done", &[])
                ],
            )
            .unwrap();
            drop(rw);
            sum_rw
                .execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, '', 'CASCADE_RUN_STATUS_IDLE', 0, '', '', 'p-1', '2025-12-26T00:00:00Z', '2025-12-26T00:00:00Z');",
                    rusqlite::params![cid, format!("Session {i}")],
                )
                .unwrap();
        }

        // Create an older DB beyond RECENT_DB_LIMIT (40) that starts out cold
        let old_db_path = paths.conversations_dir.join(format!("{oldest_cid}.db"));
        let old_rw = create_conv_db(&old_db_path, false);
        old_rw
            .execute(
                "INSERT INTO steps VALUES (0, 14, 3, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts - 1000, Some(base_ts - 999)),
                    encode_user_payload("Old dirty session")
                ],
            )
            .unwrap();
        old_rw
            .execute(
                "INSERT INTO steps VALUES (1, 132, 2, ?1, ?2, NULL);",
                rusqlite::params![
                    encode_step_meta(base_ts - 998, None),
                    encode_tool_payload("run_command", r#"{"CommandLine":"echo alive"}"#)
                ],
            )
            .unwrap();
        drop(old_rw);
        sum_rw
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, 'Old Summary Title', '', 'CASCADE_RUN_STATUS_RUNNING', 1, '', '', 'p-1', '2025-12-25T00:00:00Z', '2025-12-25T00:00:00Z');",
                [oldest_cid],
            )
            .unwrap();
        drop(sum_rw);

        // Push oldest_cid's mtime behind the 45 newer DBs
        let old_time = SystemTime::UNIX_EPOCH + Duration::from_secs((base_ts - 10_000) as u64);
        std::fs::File::options()
            .write(true)
            .open(&old_db_path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        let settings = HudSettings::default();
        let mut engine = HudEngine::new(paths);

        // Initial refresh: oldest_cid is outside RECENT_DB_LIMIT and not in top-25 summaries_ordered_ids
        let snap1 = engine.refresh_at(&settings, now);
        assert!(snap1.sessions.iter().all(|s| s.id != oldest_cid));
        // Summary titles are present, so annotation_title_cache must remain empty
        assert!(engine.annotation_title_cache.is_empty());

        // Marking oldest_cid dirty prioritizes it on the next refresh and retains it because it is running
        engine.mark_conversation_dirty(oldest_cid);
        let snap2 = engine.refresh_at(&settings, now);
        let found = snap2
            .sessions
            .iter()
            .find(|s| s.id == oldest_cid)
            .expect("dirty older running DB should surface in snapshot");
        assert_eq!(found.conversation_title, "Old Summary Title");
        assert!(engine.annotation_title_cache.is_empty());
    }
}
