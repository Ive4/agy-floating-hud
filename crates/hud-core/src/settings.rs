use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use chrono::{DateTime, Utc};

use crate::model::{HudSettings, SessionSnapshot};
use crate::paths::{atomic_write_bytes, FileSignature};

/// Loads `settings.json`, migrating `pine -> bamboo`, clamping numeric bounds,
/// and applying the platform-aware default `collapsedStyle` when omitted.
pub fn load_settings(path: &Path, has_hardware_notch: bool) -> HudSettings {
    let mut settings = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<HudSettings>(&bytes).unwrap_or_default(),
        Err(_) => HudSettings::default(),
    };
    settings.normalize(has_hardware_notch);
    settings
}

/// Reloads `settings.json` only if its `(mtime, size)` signature has changed since `last_sig`.
pub fn load_settings_if_changed(
    path: &Path,
    has_hardware_notch: bool,
    last_sig: &mut Option<FileSignature>,
) -> Option<HudSettings> {
    let sig = FileSignature::from_path(path)?;
    if *last_sig == Some(sig) {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let mut settings = serde_json::from_slice::<HudSettings>(&bytes).ok()?;
    settings.normalize(has_hardware_notch);
    *last_sig = Some(sig);
    Some(settings)
}

/// Normalizes and atomically writes `settings.json` with pretty-printed JSON.
pub fn save_settings(
    path: &Path,
    settings: &HudSettings,
    has_hardware_notch: bool,
) -> io::Result<()> {
    let mut normalized = settings.clone();
    normalized.normalize(has_hardware_notch);
    let data = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    atomic_write_bytes(path, &data)
}

/// Marks all currently finished sessions as cleared by advancing `cleared_completed_before`.
pub fn clear_completed_sessions(
    settings: &mut HudSettings,
    sessions: &[SessionSnapshot],
    now: DateTime<Utc>,
) {
    let now_ts = datetime_to_epoch_secs(now);
    let max_inactive = sessions
        .iter()
        .filter(|s| !s.phase.is_active())
        .map(|s| datetime_to_epoch_secs(s.updated_at))
        .fold(now_ts, f64::max);
    settings.cleared_completed_before = Some(max_inactive);
    settings.dismissed_sessions = None;
}

/// Dismisses a single finished session until a newer turn updates it.
pub fn dismiss_session(settings: &mut HudSettings, session: &SessionSnapshot, now: DateTime<Utc>) {
    let cutoff = datetime_to_epoch_secs(now).max(datetime_to_epoch_secs(session.updated_at));
    let mut map = settings.dismissed_sessions.take().unwrap_or_default();
    map.insert(session.id.clone(), cutoff);
    if map.len() > 60 {
        let mut entries: Vec<(String, f64)> = map.into_iter().collect();
        entries.sort_by(|a, b| b.1.total_cmp(&a.1));
        entries.truncate(40);
        map = entries.into_iter().collect::<HashMap<_, _>>();
    }
    settings.dismissed_sessions = Some(map);
}

pub fn datetime_to_epoch_secs(dt: DateTime<Utc>) -> f64 {
    dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1_000_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{HudCollapsedStyle, HudTheme, SessionPhase};
    use chrono::Duration;
    use tempfile::TempDir;

    #[test]
    fn migrates_pine_clamps_values_and_applies_platform_default_collapsed_style() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.json");

        // Omitted collapsedStyle, legacy "pine" theme, out-of-range numbers
        fs::write(
            &path,
            r#"{
                "theme": "pine",
                "opacity": 0.05,
                "hoverDelay": 9.5,
                "maxSessionsShown": 99,
                "positionPreset": "invalid_preset"
            }"#,
        )
        .unwrap();

        let loaded = load_settings(&path, false);
        assert_eq!(loaded.resolved_theme(), HudTheme::Bamboo);
        assert_eq!(loaded.theme.as_deref(), Some("bamboo"));
        assert!((loaded.opacity - 0.20).abs() < 1e-6);
        assert_eq!(loaded.hover_delay, Some(1.20));
        assert_eq!(loaded.max_sessions_shown, 8);
        assert_eq!(loaded.position_preset, "top_right");
        assert_eq!(
            loaded.resolved_collapsed_style_for(false),
            HudCollapsedStyle::Island
        );

        // On macOS with notch -> e05; on Linux/Windows -> island
        let loaded_notch = load_settings(&path, true);
        let expected_notch = HudCollapsedStyle::default_for_platform(true);
        assert_eq!(
            loaded_notch.resolved_collapsed_style_for(true),
            expected_notch
        );

        // Save and reload cleanly
        save_settings(&path, &loaded, false).unwrap();
        let mut sig = None;
        assert!(load_settings_if_changed(&path, false, &mut sig).is_some());
        assert!(load_settings_if_changed(&path, false, &mut sig).is_none());
    }

    #[test]
    fn clear_completed_and_dismiss_session_pruning() {
        let now = DateTime::from_timestamp(1_766_700_000, 0).unwrap();
        let mut settings = HudSettings::default();
        let snap = SessionSnapshot {
            id: "sess-a".to_string(),
            short_id: "sess-a".to_string(),
            project_id: String::new(),
            conversation_title: "Done".to_string(),
            workspace_name: String::new(),
            model_short_name: String::new(),
            prompt_title: String::new(),
            phase: SessionPhase::Completed,
            detail_text: String::new(),
            step_count: 2,
            turn_tool_count: 0,
            turn_tool_mix: String::new(),
            task_stats: None,
            turn_started_at: now - Duration::seconds(20),
            updated_at: now + Duration::seconds(5),
            completed_at: Some(now + Duration::seconds(5)),
        };

        for i in 0..65 {
            let mut s = snap.clone();
            s.id = format!("sess-{i}");
            dismiss_session(&mut settings, &s, now + Duration::seconds(i));
        }
        assert!(settings.dismissed_sessions.as_ref().unwrap().len() <= 60);

        clear_completed_sessions(&mut settings, &[snap], now);
        assert!(settings.dismissed_sessions.is_none());
        assert!(
            settings.cleared_completed_before.unwrap()
                >= datetime_to_epoch_secs(now + Duration::seconds(5))
        );
    }
}
