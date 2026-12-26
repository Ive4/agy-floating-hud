use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolved filesystem paths for Antigravity Desktop data and AGY Floating HUD state files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HudPaths {
    pub app_data_dir: PathBuf,
    pub summaries_db: PathBuf,
    pub conversations_dir: PathBuf,
    pub annotations_dir: PathBuf,
    pub brain_dir: PathBuf,
    pub plugin_data_dir: PathBuf,
    pub settings_file: PathBuf,
    pub hud_state_file: PathBuf,
    pub helper_status_file: PathBuf,
    pub nav_request_file: PathBuf,
    pub fast_bridge_file: PathBuf,
    pub sibling_status_file: PathBuf,
    pub lock_file: PathBuf,
}

impl HudPaths {
    /// Resolves paths from current process environment variables and OS home directory.
    pub fn resolve() -> Self {
        let agy_desktop_data_dir = std::env::var("AGY_DESKTOP_DATA_DIR").ok();
        let antigravity_exec_data_dir = std::env::var("ANTIGRAVITY_EXECUTABLE_DATA_DIR").ok();
        let plugin_data = std::env::var("PLUGIN_DATA").ok();
        let home = dirs::home_dir();
        Self::resolve_with_env(
            agy_desktop_data_dir.as_deref(),
            antigravity_exec_data_dir.as_deref(),
            plugin_data.as_deref(),
            home.as_deref(),
        )
    }

    /// Pure deterministic path resolver suitable for unit tests.
    ///
    /// Antigravity app data resolution order:
    /// 1. `AGY_DESKTOP_DATA_DIR` if non-empty
    /// 2. Parent of `sidecar_data` ancestor found by walking up `ANTIGRAVITY_EXECUTABLE_DATA_DIR`
    /// 3. `<home>/.gemini/antigravity`
    ///
    /// Plugin data resolution order:
    /// 1. `PLUGIN_DATA` if non-empty
    /// 2. `<app_data_dir>/plugin_data/agy-floating-hud`
    pub fn resolve_with_env(
        agy_desktop_data_dir: Option<&str>,
        antigravity_exec_data_dir: Option<&str>,
        plugin_data: Option<&str>,
        home_dir: Option<&Path>,
    ) -> Self {
        let app_data_dir = resolve_app_data_dir_with_env(
            agy_desktop_data_dir,
            antigravity_exec_data_dir,
            home_dir,
        );
        let plugin_data_dir = resolve_plugin_data_dir_with_env(&app_data_dir, plugin_data);
        Self::from_dirs(app_data_dir, plugin_data_dir)
    }

    pub fn from_dirs(app_data_dir: PathBuf, plugin_data_dir: PathBuf) -> Self {
        let summaries_db = app_data_dir.join("conversation_summaries.db");
        let conversations_dir = app_data_dir.join("conversations");
        let annotations_dir = app_data_dir.join("annotations");
        let brain_dir = app_data_dir.join("brain");
        let settings_file = plugin_data_dir.join("settings.json");
        let hud_state_file = plugin_data_dir.join("hud_state.json");
        let helper_status_file = plugin_data_dir.join("helper_status.json");
        let nav_request_file = plugin_data_dir.join("nav_request.json");
        let fast_bridge_file = plugin_data_dir.join("fast_bridge.json");
        let sibling_status_file = app_data_dir
            .join("plugin_data")
            .join("agy-desktop-status")
            .join("active_session.json");
        let lock_file = plugin_data_dir.join("hud.lock");

        Self {
            app_data_dir,
            summaries_db,
            conversations_dir,
            annotations_dir,
            brain_dir,
            plugin_data_dir,
            settings_file,
            hud_state_file,
            helper_status_file,
            nav_request_file,
            fast_bridge_file,
            sibling_status_file,
            lock_file,
        }
    }

    pub fn ensure_plugin_data_dir(&self) -> io::Result<()> {
        fs::create_dir_all(&self.plugin_data_dir)
    }
}

pub fn resolve_app_data_dir() -> PathBuf {
    let agy_desktop_data_dir = std::env::var("AGY_DESKTOP_DATA_DIR").ok();
    let antigravity_exec_data_dir = std::env::var("ANTIGRAVITY_EXECUTABLE_DATA_DIR").ok();
    let home = dirs::home_dir();
    resolve_app_data_dir_with_env(
        agy_desktop_data_dir.as_deref(),
        antigravity_exec_data_dir.as_deref(),
        home.as_deref(),
    )
}

pub fn resolve_app_data_dir_with_env(
    agy_desktop_data_dir: Option<&str>,
    antigravity_exec_data_dir: Option<&str>,
    home_dir: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = agy_desktop_data_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(dir);
    }

    if let Some(raw) = antigravity_exec_data_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut cursor = Path::new(raw);
        loop {
            if cursor
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name == "sidecar_data")
            {
                if let Some(parent) = cursor.parent() {
                    if !parent.as_os_str().is_empty() {
                        return parent.to_path_buf();
                    }
                }
            }
            match cursor.parent() {
                Some(parent) if parent != cursor => cursor = parent,
                _ => break,
            }
        }
    }

    home_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
        .join("antigravity")
}

pub fn resolve_plugin_data_dir_with_env(app_data_dir: &Path, plugin_data: Option<&str>) -> PathBuf {
    if let Some(dir) = plugin_data.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    app_data_dir.join("plugin_data").join("agy-floating-hud")
}

/// Lightweight file change signature combining modification time and byte length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSignature {
    pub modified: Option<SystemTime>,
    pub size: u64,
}

impl FileSignature {
    pub fn from_path(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            modified: meta.modified().ok(),
            size: meta.len(),
        })
    }
}

/// Atomically writes `data` to `target` using a sibling temp file + rename.
pub fn atomic_write_bytes(target: &Path, data: &[u8]) -> io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let stem = target.file_name().and_then(|s| s.to_str()).unwrap_or("hud");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp_name = format!(".{stem}.{}.{seq}.{nanos}.tmp", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(data)?;
        f.flush()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    // Retry briefly on Windows if another reader transiently holds a share lock during replace.
    let mut last_err = None;
    for attempt in 0..4 {
        match fs::rename(&tmp_path, target) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if cfg!(windows) && attempt < 3 {
                    std::thread::sleep(Duration::from_millis(8 * (attempt + 1)));
                    continue;
                }
                break;
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(last_err.unwrap_or_else(|| io::Error::other("atomic rename failed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn path_resolution_precedence_and_sidecar_walk() {
        let home = PathBuf::from("/Users/alice");

        // 1. AGY_DESKTOP_DATA_DIR wins over everything
        let p1 = HudPaths::resolve_with_env(
            Some("/custom/agy"),
            Some("/other/sidecar_data/plugin/foo"),
            None,
            Some(&home),
        );
        assert_eq!(p1.app_data_dir, PathBuf::from("/custom/agy"));
        assert_eq!(
            p1.plugin_data_dir,
            PathBuf::from("/custom/agy/plugin_data/agy-floating-hud")
        );

        // 2. Walk up ANTIGRAVITY_EXECUTABLE_DATA_DIR for sidecar_data parent
        let p2 = HudPaths::resolve_with_env(
            None,
            Some("/srv/agy-data/sidecar_data/agy-floating-hud/runtime"),
            None,
            Some(&home),
        );
        assert_eq!(p2.app_data_dir, PathBuf::from("/srv/agy-data"));
        assert_eq!(
            p2.summaries_db,
            PathBuf::from("/srv/agy-data/conversation_summaries.db")
        );

        // 3. Fallback to <home>/.gemini/antigravity + explicit PLUGIN_DATA override
        let p3 = HudPaths::resolve_with_env(None, None, Some("/tmp/plugin-override"), Some(&home));
        assert_eq!(
            p3.app_data_dir,
            PathBuf::from("/Users/alice/.gemini/antigravity")
        );
        assert_eq!(p3.plugin_data_dir, PathBuf::from("/tmp/plugin-override"));
        assert_eq!(
            p3.settings_file,
            PathBuf::from("/tmp/plugin-override/settings.json")
        );
    }

    #[test]
    fn atomic_write_creates_parents_and_replaces_cleanly() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("nested").join("state.json");
        atomic_write_bytes(&target, b"{\"v\":1}").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":1}");

        atomic_write_bytes(&target, b"{\"v\":2}").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":2}");

        let leftover_tmps: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmps.is_empty());
    }
}
