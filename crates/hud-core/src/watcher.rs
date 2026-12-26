use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::Utc;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::model::{HudEngineSnapshot, HudSettings, SessionSnapshot};
use crate::paths::{FileSignature, HudPaths};
use crate::settings::{
    clear_completed_sessions, dismiss_session, load_settings, load_settings_if_changed,
    save_settings,
};
use crate::sqlite_engine::HudEngine;

pub const EVENT_DEBOUNCE: Duration = Duration::from_millis(250);
pub const ACTIVE_FALLBACK_INTERVAL: Duration = Duration::from_secs(1);
pub const IDLE_FALLBACK_INTERVAL: Duration = Duration::from_secs(5);

/// Returns the adaptive fallback polling interval (`1.0s` while active, `5.0s` while idle).
pub const fn adaptive_fallback_interval(active_count: usize) -> Duration {
    if active_count > 0 {
        ACTIVE_FALLBACK_INTERVAL
    } else {
        IDLE_FALLBACK_INTERVAL
    }
}

/// Commands sent from the UI/platform loop to the background engine thread.
#[derive(Debug, Clone)]
pub enum EngineCommand {
    ForceRefresh,
    UpdateSettings(Box<HudSettings>),
    ClearCompleted,
    DismissSession(String),
    SetHardwareNotch(bool),
    Shutdown,
}

/// State updates emitted by the background engine thread ONLY when state actually changed.
#[derive(Debug, Clone)]
pub enum EngineUpdate {
    Snapshot(HudEngineSnapshot),
}

/// Optional callback invoked after an `EngineUpdate` is queued so OS UI loops wake immediately.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

enum WorkerEvent {
    Fs {
        plugin_dir_changed: bool,
        conv_dir_structure_changed: bool,
        dirty_conv_ids: Vec<String>,
    },
    Command(EngineCommand),
}

/// Handle to control the dedicated background engine & filesystem watcher thread.
pub struct EngineHandle {
    tx: Sender<WorkerEvent>,
    join_handle: Option<JoinHandle<()>>,
}

impl EngineHandle {
    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.tx.send(WorkerEvent::Command(cmd));
    }

    pub fn force_refresh(&self) {
        self.send(EngineCommand::ForceRefresh);
    }

    pub fn update_settings(&self, settings: HudSettings) {
        self.send(EngineCommand::UpdateSettings(Box::new(settings)));
    }

    pub fn clear_completed(&self) {
        self.send(EngineCommand::ClearCompleted);
    }

    pub fn dismiss_session(&self, session_id: impl Into<String>) {
        self.send(EngineCommand::DismissSession(session_id.into()));
    }

    pub fn set_hardware_notch(&self, has_hardware_notch: bool) {
        self.send(EngineCommand::SetHardwareNotch(has_hardware_notch));
    }

    /// Gracefully stops the background engine thread and waits for it to exit.
    pub fn shutdown(mut self) {
        let _ = self.tx.send(WorkerEvent::Command(EngineCommand::Shutdown));
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(WorkerEvent::Command(EngineCommand::Shutdown));
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Spawns the dedicated background engine + `notify` filesystem watcher thread.
///
/// Never blocks the UI loop. Uses `notify` with 80ms debounce, adaptive fallback
/// (`1.0s` active / `5.0s` idle), cached `conversations/` directory scans (every 15s or on dir change),
/// and change-only `helper_status.json` writes (with 30s active heartbeat).
pub fn spawn_engine_watcher(
    paths: HudPaths,
    has_hardware_notch: bool,
    on_wake: Option<WakeCallback>,
) -> (EngineHandle, Receiver<EngineUpdate>) {
    let (worker_tx, worker_rx) = mpsc::channel::<WorkerEvent>();
    let (update_tx, update_rx) = mpsc::channel::<EngineUpdate>();

    let fs_tx = worker_tx.clone();
    let join_handle = thread::Builder::new()
        .name("agy-hud-engine".to_string())
        .spawn(move || {
            run_engine_loop(
                paths,
                has_hardware_notch,
                fs_tx,
                worker_rx,
                update_tx,
                on_wake,
            );
        })
        .expect("failed to spawn agy-hud-engine thread");

    (
        EngineHandle {
            tx: worker_tx,
            join_handle: Some(join_handle),
        },
        update_rx,
    )
}

fn run_engine_loop(
    paths: HudPaths,
    mut has_hardware_notch: bool,
    fs_tx: Sender<WorkerEvent>,
    worker_rx: Receiver<WorkerEvent>,
    update_tx: Sender<EngineUpdate>,
    on_wake: Option<WakeCallback>,
) {
    let _ = paths.ensure_plugin_data_dir();

    let mut settings = if paths.settings_file.is_file() {
        load_settings(&paths.settings_file, has_hardware_notch)
    } else {
        let defaults = HudSettings::default_for_platform(has_hardware_notch);
        let _ = save_settings(&paths.settings_file, &defaults, has_hardware_notch);
        defaults
    };
    let mut last_settings_sig = FileSignature::from_path(&paths.settings_file);

    let mut engine = HudEngine::new(paths.clone());

    let mut watcher_state = WatcherHandles::setup(&paths, fs_tx);

    // Initial refresh + emit immediately on startup
    let initial = engine.refresh(&settings);
    let mut active_count = initial.active_count();
    engine.write_helper_status_if_needed(&initial, has_hardware_notch, Instant::now());
    let mut last_emitted_sessions = Some(initial.sessions.clone());
    let mut last_emitted_settings = Some(initial.settings.clone());
    if update_tx.send(EngineUpdate::Snapshot(initial)).is_ok() {
        if let Some(wake) = &on_wake {
            wake();
        }
    }

    let mut last_refresh_at = Instant::now();
    let mut debounce_deadline: Option<Instant> = None;
    let mut pending_plugin_check = false;

    loop {
        let now = Instant::now();
        let fallback_interval = adaptive_fallback_interval(active_count);
        let next_fallback = last_refresh_at + fallback_interval;
        let next_deadline = match debounce_deadline {
            Some(deb) => deb.min(next_fallback),
            None => next_fallback,
        };
        let timeout = next_deadline.saturating_duration_since(now);

        match worker_rx.recv_timeout(timeout) {
            Ok(WorkerEvent::Command(cmd)) => match cmd {
                EngineCommand::Shutdown => break,
                EngineCommand::ForceRefresh => {
                    debounce_deadline = None;
                    pending_plugin_check = false;
                    if let Some(updated) = load_settings_if_changed(
                        &paths.settings_file,
                        has_hardware_notch,
                        &mut last_settings_sig,
                    ) {
                        settings = updated;
                    }
                    engine.mark_conversations_dir_dirty();
                    active_count = perform_refresh_and_emit(
                        &mut engine,
                        &settings,
                        has_hardware_notch,
                        &mut last_emitted_sessions,
                        &mut last_emitted_settings,
                        &update_tx,
                        &on_wake,
                    );
                    last_refresh_at = Instant::now();
                }
                EngineCommand::UpdateSettings(next_settings_box) => {
                    let mut next_settings = *next_settings_box;
                    next_settings.normalize(has_hardware_notch);
                    let _ = save_settings(&paths.settings_file, &next_settings, has_hardware_notch);
                    last_settings_sig = FileSignature::from_path(&paths.settings_file);
                    settings = next_settings;
                    active_count = perform_refresh_and_emit(
                        &mut engine,
                        &settings,
                        has_hardware_notch,
                        &mut last_emitted_sessions,
                        &mut last_emitted_settings,
                        &update_tx,
                        &on_wake,
                    );
                    last_refresh_at = Instant::now();
                }
                EngineCommand::ClearCompleted => {
                    let current_sessions = last_emitted_sessions.as_deref().unwrap_or(&[]);
                    clear_completed_sessions(&mut settings, current_sessions, Utc::now());
                    let _ = save_settings(&paths.settings_file, &settings, has_hardware_notch);
                    last_settings_sig = FileSignature::from_path(&paths.settings_file);
                    active_count = perform_refresh_and_emit(
                        &mut engine,
                        &settings,
                        has_hardware_notch,
                        &mut last_emitted_sessions,
                        &mut last_emitted_settings,
                        &update_tx,
                        &on_wake,
                    );
                    last_refresh_at = Instant::now();
                }
                EngineCommand::DismissSession(session_id) => {
                    if let Some(sess) = last_emitted_sessions
                        .as_deref()
                        .and_then(|list| list.iter().find(|s| s.id == session_id))
                    {
                        dismiss_session(&mut settings, sess, Utc::now());
                        let _ = save_settings(&paths.settings_file, &settings, has_hardware_notch);
                        last_settings_sig = FileSignature::from_path(&paths.settings_file);
                        active_count = perform_refresh_and_emit(
                            &mut engine,
                            &settings,
                            has_hardware_notch,
                            &mut last_emitted_sessions,
                            &mut last_emitted_settings,
                            &update_tx,
                            &on_wake,
                        );
                        last_refresh_at = Instant::now();
                    }
                }
                EngineCommand::SetHardwareNotch(notch) => {
                    if has_hardware_notch != notch {
                        has_hardware_notch = notch;
                        active_count = perform_refresh_and_emit(
                            &mut engine,
                            &settings,
                            has_hardware_notch,
                            &mut last_emitted_sessions,
                            &mut last_emitted_settings,
                            &update_tx,
                            &on_wake,
                        );
                        last_refresh_at = Instant::now();
                    }
                }
            },
            Ok(WorkerEvent::Fs {
                plugin_dir_changed,
                conv_dir_structure_changed,
                dirty_conv_ids,
            }) => {
                if plugin_dir_changed {
                    pending_plugin_check = true;
                }
                if conv_dir_structure_changed {
                    engine.mark_conversations_dir_dirty();
                }
                for cid in dirty_conv_ids {
                    engine.mark_conversation_dirty(&cid);
                }
                if debounce_deadline.is_none() {
                    debounce_deadline = Some(Instant::now() + EVENT_DEBOUNCE);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                debounce_deadline = None;
                watcher_state.ensure_conversations_watched(&paths);

                if pending_plugin_check || last_refresh_at.elapsed() >= fallback_interval {
                    pending_plugin_check = false;
                    if let Some(updated) = load_settings_if_changed(
                        &paths.settings_file,
                        has_hardware_notch,
                        &mut last_settings_sig,
                    ) {
                        settings = updated;
                    }
                }

                active_count = perform_refresh_and_emit(
                    &mut engine,
                    &settings,
                    has_hardware_notch,
                    &mut last_emitted_sessions,
                    &mut last_emitted_settings,
                    &update_tx,
                    &on_wake,
                );
                last_refresh_at = Instant::now();
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn perform_refresh_and_emit(
    engine: &mut HudEngine,
    settings: &HudSettings,
    has_hardware_notch: bool,
    last_emitted_sessions: &mut Option<Vec<SessionSnapshot>>,
    last_emitted_settings: &mut Option<HudSettings>,
    update_tx: &Sender<EngineUpdate>,
    on_wake: &Option<WakeCallback>,
) -> usize {
    let snapshot = engine.refresh(settings);
    let active_count = snapshot.active_count();
    engine.write_helper_status_if_needed(&snapshot, has_hardware_notch, Instant::now());

    let sessions_changed = last_emitted_sessions.as_ref() != Some(&snapshot.sessions);
    let settings_changed = last_emitted_settings.as_ref() != Some(&snapshot.settings);
    let has_alerts = !snapshot.alerts.is_empty();

    if sessions_changed || settings_changed || has_alerts {
        *last_emitted_sessions = Some(snapshot.sessions.clone());
        *last_emitted_settings = Some(snapshot.settings.clone());
        if update_tx.send(EngineUpdate::Snapshot(snapshot)).is_ok() {
            if let Some(wake) = on_wake {
                wake();
            }
        }
    }
    active_count
}

struct WatcherHandles {
    watcher: Option<RecommendedWatcher>,
    conversations_watched: bool,
}

impl WatcherHandles {
    fn setup(paths: &HudPaths, fs_tx: Sender<WorkerEvent>) -> Self {
        let plugin_dir = paths.plugin_data_dir.clone();
        let conv_dir = paths.conversations_dir.clone();
        let app_dir = paths.app_data_dir.clone();

        let watcher_res = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if let Some(worker_event) = classify_fs_event(&event, &plugin_dir, &conv_dir, &app_dir)
            {
                let _ = fs_tx.send(worker_event);
            }
        });

        let Ok(mut watcher) = watcher_res else {
            return Self {
                watcher: None,
                conversations_watched: false,
            };
        };

        if paths.plugin_data_dir.is_dir() {
            let _ = watcher.watch(&paths.plugin_data_dir, RecursiveMode::NonRecursive);
        }
        let mut conversations_watched = false;
        if paths.conversations_dir.is_dir() {
            conversations_watched = watcher
                .watch(&paths.conversations_dir, RecursiveMode::NonRecursive)
                .is_ok();
        }
        if paths.app_data_dir.is_dir() {
            let _ = watcher.watch(&paths.app_data_dir, RecursiveMode::NonRecursive);
        } else if paths.summaries_db.is_file() {
            let _ = watcher.watch(&paths.summaries_db, RecursiveMode::NonRecursive);
        }

        Self {
            watcher: Some(watcher),
            conversations_watched,
        }
    }

    fn ensure_conversations_watched(&mut self, paths: &HudPaths) {
        if self.conversations_watched {
            return;
        }
        if let Some(watcher) = self.watcher.as_mut() {
            if paths.conversations_dir.is_dir() {
                self.conversations_watched = watcher
                    .watch(&paths.conversations_dir, RecursiveMode::NonRecursive)
                    .is_ok();
            }
        }
    }
}

fn extract_conv_id_from_filename(file_name: &str) -> Option<&str> {
    if file_name.starts_with('.') {
        return None;
    }
    let stem = file_name
        .strip_suffix(".db-wal")
        .or_else(|| file_name.strip_suffix(".db-shm"))
        .or_else(|| file_name.strip_suffix(".db"))?;
    if stem.len() >= 32 {
        Some(stem)
    } else {
        None
    }
}

fn classify_fs_event(
    event: &Event,
    plugin_dir: &Path,
    conv_dir: &Path,
    app_dir: &Path,
) -> Option<WorkerEvent> {
    if matches!(event.kind, EventKind::Access(_)) {
        return None;
    }

    let mut relevant = false;
    let mut plugin_dir_changed = false;
    let mut conv_dir_structure_changed = false;
    let mut dirty_conv_ids: Vec<String> = Vec::new();

    for path in &event.paths {
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if file_name.ends_with(".tmp") {
            continue;
        }

        if path.parent() == Some(plugin_dir) || path == plugin_dir {
            // Ignore self-written helper_status.json / nav_request.json / hud.lock to prevent feedback loops.
            if matches!(file_name, "settings.json" | "hud_state.json" | "") {
                relevant = true;
                plugin_dir_changed = true;
            }
            continue;
        }

        if path.parent() == Some(conv_dir) || path == conv_dir {
            relevant = true;
            if let Some(cid) = extract_conv_id_from_filename(file_name) {
                if !dirty_conv_ids.iter().any(|existing| existing == cid) {
                    dirty_conv_ids.push(cid.to_string());
                }
            }
            if matches!(event.kind, EventKind::Create(_) | EventKind::Remove(_))
                || matches!(
                    event.kind,
                    EventKind::Modify(notify::event::ModifyKind::Name(_))
                )
            {
                conv_dir_structure_changed = true;
            }
            continue;
        }

        if path.parent() == Some(app_dir) {
            if file_name.starts_with("conversation_summaries.db") {
                relevant = true;
            } else if file_name == "conversations" {
                relevant = true;
                conv_dir_structure_changed = true;
            }
            continue;
        }

        // Direct watch fallback on conversation_summaries.db
        if file_name.starts_with("conversation_summaries.db") {
            relevant = true;
        }
    }

    if !relevant {
        return None;
    }

    Some(WorkerEvent::Fs {
        plugin_dir_changed,
        conv_dir_structure_changed,
        dirty_conv_ids,
    })
}

/// Convenience helper for diagnostic CLI (`agy-floating-hud status`).
pub fn snapshot_once(paths: &HudPaths, has_hardware_notch: bool) -> HudEngineSnapshot {
    let settings = load_settings(&paths.settings_file, has_hardware_notch);
    let mut engine = HudEngine::new(paths.clone());
    engine.refresh(&settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    #[test]
    fn adaptive_fallback_intervals_and_debounce_constants() {
        assert_eq!(EVENT_DEBOUNCE, Duration::from_millis(250));
        assert_eq!(adaptive_fallback_interval(0), Duration::from_secs(5));
        assert_eq!(adaptive_fallback_interval(1), Duration::from_secs(1));
        assert_eq!(adaptive_fallback_interval(3), Duration::from_secs(1));
    }

    #[test]
    fn classify_fs_event_extracts_dirty_conv_ids_and_deduplicates() {
        let app_dir = Path::new("/tmp/app");
        let plugin_dir = Path::new("/tmp/plugin");
        let conv_dir = Path::new("/tmp/app/conversations");
        let cid = "11111111-2222-3333-4444-555555555555";

        assert_eq!(
            extract_conv_id_from_filename(&format!("{cid}.db")),
            Some(cid)
        );
        assert_eq!(
            extract_conv_id_from_filename(&format!("{cid}.db-wal")),
            Some(cid)
        );
        assert_eq!(
            extract_conv_id_from_filename(&format!("{cid}.db-shm")),
            Some(cid)
        );
        assert_eq!(extract_conv_id_from_filename(&format!(".{cid}.db")), None);
        assert_eq!(extract_conv_id_from_filename("short.db"), None);

        let ev = Event {
            kind: EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Content,
            )),
            paths: vec![
                conv_dir.join(format!("{cid}.db")),
                conv_dir.join(format!("{cid}.db-wal")),
                conv_dir.join("ignored.tmp"),
            ],
            attrs: Default::default(),
        };
        match classify_fs_event(&ev, plugin_dir, conv_dir, app_dir) {
            Some(WorkerEvent::Fs {
                plugin_dir_changed,
                conv_dir_structure_changed,
                dirty_conv_ids,
            }) => {
                assert!(!plugin_dir_changed);
                assert!(!conv_dir_structure_changed);
                assert_eq!(dirty_conv_ids, vec![cid.to_string()]);
            }
            _ => panic!("expected WorkerEvent::Fs"),
        }
    }

    #[test]
    fn watcher_emits_initial_snapshot_handles_commands_and_external_settings_change() {
        let tmp = TempDir::new().unwrap();
        let paths = HudPaths::from_dirs(tmp.path().join("app"), tmp.path().join("plugin"));
        std::fs::create_dir_all(&paths.conversations_dir).unwrap();

        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);
        let wake_cb: WakeCallback = Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::SeqCst);
        });

        let (handle, rx) = spawn_engine_watcher(paths.clone(), false, Some(wake_cb));

        // 1. Initial snapshot emitted on startup
        let EngineUpdate::Snapshot(init_snap) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(init_snap.sessions.is_empty());
        assert!(paths.settings_file.is_file());
        assert!(paths.helper_status_file.is_file());
        assert!(wakes.load(Ordering::SeqCst) >= 1);

        // 2. UpdateSettings command persists and emits updated snapshot
        let mut next = init_snap.settings.clone();
        next.theme = Some("sapphire".to_string());
        handle.update_settings(next);

        let EngineUpdate::Snapshot(updated_snap) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(updated_snap.settings.theme.as_deref(), Some("sapphire"));

        // 3. External file modification to settings.json triggers debounced notify reload
        let mut ext = updated_snap.settings.clone();
        ext.theme = Some("pewter".to_string());
        save_settings(&paths.settings_file, &ext, false).unwrap();

        let EngineUpdate::Snapshot(ext_snap) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(ext_snap.settings.theme.as_deref(), Some("pewter"));

        handle.shutdown();
    }
}
