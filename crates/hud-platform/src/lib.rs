//! Cross-platform native desktop HUD shells (`windows`, `macos`, `linux`) and
//! shared platform-independent `menu`, `positioning`, `controller`, and `singleton` modules.

pub mod controller;
pub mod menu;
pub mod positioning;
pub mod singleton;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

pub use controller::{
    ControllerEffects, HudController, COLLAPSE_AFTER_JUMP_DELAY, DRAG_THRESHOLD_PX,
    FLASH_BANNER_DURATION, JUMP_INDICATOR_DURATION, SOUND_DEBOUNCE,
};
pub use menu::{
    MenuCommand, MenuEntry, MenuModel, PositionPreset, HOVER_DELAY_PRESETS, OPACITY_PRESETS,
};
pub use positioning::{
    clear_custom_anchors, commit_user_window_drag, compute_canvas_origin, compute_panel_alpha,
    is_all_idle_for_long, matches_antigravity_linux_wm_class, matches_antigravity_windows_exe,
    tight_window_rect, CanvasPlacement, DragCommitResult,
};
pub use singleton::SingletonGuard;

/// Launches the native Floating HUD for the current operating system.
pub fn run_hud() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        linux::run()
    }
    #[cfg(target_os = "windows")]
    {
        windows::run()
    }
    #[cfg(target_os = "macos")]
    {
        macos::run()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Err("unsupported operating system for agy-floating-hud".to_string())
    }
}
