pub mod bridge;
pub mod checklist;
pub mod hook;
pub mod model;
pub mod paths;
pub mod proto;
pub mod settings;
pub mod sqlite_engine;
pub mod watcher;

pub use bridge::{FastBridgeClient, JumpDispatchResult, NavJumpRequest};
pub use checklist::{parse_task_checklist_uncached, parse_task_markdown, ChecklistCache};
pub use chrono::{DateTime, Utc};
pub use hook::{
    clean_user_input, compute_phase_and_detail, derive_workspace_name,
    is_unsolicited_server_restart_turn, process_hook_payload, run_hook_cli, run_hook_io,
    summarize_tool, MAX_STDIN_BYTES, MAX_TRACKED_SESSIONS,
};
pub use model::{
    AlertSound, DisplayMetrics, EngineAlert, FlashBanner, HorizontalZone, HudCanvasMetrics,
    HudCollapsedStyle, HudEngineSnapshot, HudHoverMorph, HudSettings, HudStyleMode, HudTheme,
    NotchScreenMetrics, RectF, SessionPhase, SessionSnapshot, TaskChecklistStats,
};
pub use paths::{atomic_write_bytes, FileSignature, HudPaths};
pub use settings::{
    clear_completed_sessions, dismiss_session, load_settings, load_settings_if_changed,
    save_settings,
};
pub use sqlite_engine::{
    build_helper_status_json, build_sqlite_uri, open_sqlite_read_only, wal_path_for, DbCacheKey,
    HudEngine,
};
pub use watcher::{
    adaptive_fallback_interval, snapshot_once, spawn_engine_watcher, EngineCommand, EngineHandle,
    EngineUpdate, WakeCallback, ACTIVE_FALLBACK_INTERVAL, EVENT_DEBOUNCE, IDLE_FALLBACK_INTERVAL,
};
