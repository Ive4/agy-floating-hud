//! Exact 1:1 port of `syncPanelVisibilityAndFrame`, `commitUserWindowDrag`, multi-monitor clamping,
//! hardware-notch magnetic snap (`e05` <-> `island`), panel alpha dimming (`syncPanelAlpha`),
//! and cross-platform Antigravity window-focus matching predicates.
//!
//! All coordinates in this module use unified **top-down logical screen coordinates** matching
//! `hud_core::DisplayMetrics` and `hud_render`'s `500x600` virtual canvas.

use chrono::{DateTime, Utc};
use hud_core::{
    DisplayMetrics, HudCanvasMetrics, HudCollapsedStyle, HudSettings, RectF, SessionSnapshot,
};

pub const SCREEN_MARGIN: f32 = 14.0;
pub const TOP_CENTER_MARGIN: f32 = 6.0;
pub const NOTCH_SNAP_X_THRESHOLD: f32 = 120.0;
pub const NOTCH_SNAP_TOP_THRESHOLD: f32 = 46.0;
pub const HORIZONTAL_ANCHOR_DEADZONE: f32 = 110.0;
pub const BOTTOM_ANCHOR_FRACTION: f32 = 0.32;
pub const IDLE_DIM_THRESHOLD_SECS: f64 = 180.0;

/// Resolved placement of the `500x600` virtual HUD canvas on the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasPlacement {
    /// Top-left logical coordinate of the `500x600` virtual canvas.
    pub origin_x: f32,
    pub origin_y: f32,
    /// Index into `displays` of the monitor owning this placement.
    pub display_index: usize,
    /// Whether the HUD should use elevated notch window level (`e05` mode).
    pub elevate_for_notch: bool,
}

/// Result of committing a user drag gesture.
#[derive(Debug, Clone, PartialEq)]
pub struct DragCommitResult {
    pub settings: HudSettings,
    pub snapped_to_notch: bool,
    pub detached_from_notch: bool,
    pub drop_display_index: usize,
}

/// Computes the exact `500x600` virtual canvas origin for `settings` across `displays`,
/// matching `AgyFloatingHud.swift:syncPanelVisibilityAndFrame` 1:1.
pub fn compute_canvas_origin(
    settings: &HudSettings,
    displays: &[DisplayMetrics],
    current_display_idx: usize,
) -> CanvasPlacement {
    let fallback_display = DisplayMetrics::default();
    let any_hardware_notch = displays.iter().any(|d| d.has_hardware_notch());
    let collapsed_style = settings.resolved_collapsed_style_for(any_hardware_notch);

    let canvas_w = HudCanvasMetrics::WIDTH;
    let canvas_h = HudCanvasMetrics::HEIGHT;
    let h_pad = HudCanvasMetrics::H_PAD;
    let v_pad = HudCanvasMetrics::V_PAD;

    // 1. Hardware-Notch / Top-Edge Fused Dynamic Island (`e05`)
    if collapsed_style == HudCollapsedStyle::E05 {
        let (target_idx, target) = displays
            .iter()
            .enumerate()
            .find(|(_, d)| d.has_hardware_notch())
            .or_else(|| {
                displays
                    .get(current_display_idx)
                    .map(|d| (current_display_idx, d))
            })
            .or_else(|| displays.first().map(|d| (0, d)))
            .unwrap_or((0, &fallback_display));

        let notch = target.notch;
        let top_edge = if notch.has_hardware_notch {
            target.full_frame.y
        } else {
            target.work_area.y
        };
        let center_x = if notch.has_hardware_notch {
            notch.notch_center_x
        } else {
            target.full_frame.mid_x()
        };
        return CanvasPlacement {
            origin_x: (center_x - canvas_w * 0.5).round(),
            origin_y: top_edge.round(),
            display_index: target_idx,
            elevate_for_notch: true,
        };
    }

    let primary_idx = current_display_idx.min(displays.len().saturating_sub(1));
    let primary_display = displays.get(primary_idx).unwrap_or(&fallback_display);

    match settings.position_preset.as_str() {
        "top_center" => {
            let vis = primary_display.work_area;
            CanvasPlacement {
                origin_x: (vis.mid_x() - canvas_w * 0.5).round(),
                origin_y: (vis.y + TOP_CENTER_MARGIN - v_pad).round(),
                display_index: primary_idx,
                elevate_for_notch: false,
            }
        }
        "bottom_right" => {
            let vis = primary_display.work_area;
            CanvasPlacement {
                origin_x: (vis.max_x() - SCREEN_MARGIN + h_pad - canvas_w).round(),
                origin_y: (vis.max_y() - SCREEN_MARGIN + v_pad - canvas_h).round(),
                display_index: primary_idx,
                elevate_for_notch: false,
            }
        }
        "bottom_left" => {
            let vis = primary_display.work_area;
            CanvasPlacement {
                origin_x: (vis.x + SCREEN_MARGIN - h_pad).round(),
                origin_y: (vis.max_y() - SCREEN_MARGIN + v_pad - canvas_h).round(),
                display_index: primary_idx,
                elevate_for_notch: false,
            }
        }
        "custom" => {
            let probe_x = settings
                .custom_anchor_x
                .or(settings.custom_top_center_x)
                .unwrap_or(800.0) as f32;
            let probe_y = settings
                .custom_bottom_y
                .or(settings.custom_top_y)
                .unwrap_or(100.0) as f32;

            let (custom_idx, custom_display) = displays
                .iter()
                .enumerate()
                .find(|(_, d)| d.full_frame.inset(-80.0, -80.0).contains(probe_x, probe_y))
                .or_else(|| {
                    displays
                        .get(current_display_idx)
                        .map(|d| (current_display_idx, d))
                })
                .or_else(|| displays.first().map(|d| (0, d)))
                .unwrap_or((0, &fallback_display));

            let vis = custom_display.work_area;

            let origin_y = if settings.is_bottom_anchored(any_hardware_notch) {
                let raw_bottom_y = settings
                    .custom_bottom_y
                    .map(|v| v as f32)
                    .unwrap_or(vis.max_y() - SCREEN_MARGIN);
                let min_b = vis.y + 36.0;
                let max_b = (vis.max_y() - 2.0).max(min_b);
                let clamped_bottom_y = raw_bottom_y.clamp(min_b, max_b);
                (clamped_bottom_y + v_pad - canvas_h).round()
            } else {
                let raw_top_y = settings
                    .custom_top_y
                    .map(|v| v as f32)
                    .unwrap_or(vis.y + SCREEN_MARGIN);
                let min_t = vis.y + 2.0;
                let max_t = (vis.max_y() - 36.0).max(min_t);
                let clamped_top_y = raw_top_y.clamp(min_t, max_t);
                (clamped_top_y - v_pad).round()
            };

            let mode = settings.custom_anchor_mode.as_deref().unwrap_or("right");
            let origin_x = if mode == "right" {
                if let Some(ax) = settings.custom_anchor_x {
                    let min_r = vis.x + 60.0;
                    let max_r = (vis.max_x() - 2.0).max(min_r);
                    let clamped_right = (ax as f32).clamp(min_r, max_r);
                    (clamped_right + h_pad - canvas_w).round()
                } else {
                    (vis.max_x() - SCREEN_MARGIN + h_pad - canvas_w).round()
                }
            } else if mode == "left" {
                if let Some(ax) = settings.custom_anchor_x {
                    let min_l = vis.x + 2.0;
                    let max_l = (vis.max_x() - 60.0).max(min_l);
                    let clamped_left = (ax as f32).clamp(min_l, max_l);
                    (clamped_left - h_pad).round()
                } else {
                    (vis.x + SCREEN_MARGIN - h_pad).round()
                }
            } else if let Some(cx) = settings.custom_top_center_x {
                let min_c = vis.x + 48.0;
                let max_c = (vis.max_x() - 48.0).max(min_c);
                let clamped_center = (cx as f32).clamp(min_c, max_c);
                (clamped_center - canvas_w * 0.5).round()
            } else {
                (vis.max_x() - SCREEN_MARGIN + h_pad - canvas_w).round()
            };

            CanvasPlacement {
                origin_x,
                origin_y,
                display_index: custom_idx,
                elevate_for_notch: false,
            }
        }
        _ => {
            // Default: "top_right" (auto-centers when floating Dynamic Island `.island` is selected)
            let vis = primary_display.work_area;
            if collapsed_style == HudCollapsedStyle::Island {
                CanvasPlacement {
                    origin_x: (vis.mid_x() - canvas_w * 0.5).round(),
                    origin_y: (vis.y + TOP_CENTER_MARGIN - v_pad).round(),
                    display_index: primary_idx,
                    elevate_for_notch: false,
                }
            } else {
                CanvasPlacement {
                    origin_x: (vis.max_x() - SCREEN_MARGIN + h_pad - canvas_w).round(),
                    origin_y: (vis.y + SCREEN_MARGIN - v_pad).round(),
                    display_index: primary_idx,
                    elevate_for_notch: false,
                }
            }
        }
    }
}

/// Computes the exact tight window rectangle in logical screen coordinates for Windows/Linux
/// presentation given the virtual `500x600` canvas origin and the frame's `logical_bounds`.
pub fn tight_window_rect(canvas_origin: (f32, f32), logical_bounds: RectF) -> RectF {
    RectF::new(
        (canvas_origin.0 + logical_bounds.x).round(),
        (canvas_origin.1 + logical_bounds.y).round(),
        logical_bounds.width,
        logical_bounds.height,
    )
}

/// Exact 1:1 port of `AgyFloatingHud.swift:commitUserWindowDrag`:
/// - Magnetic snap onto hardware camera notch when dragging `e05` or `island` near the notch
/// - Automatic detach morph `e05 -> island` when dragged away from the top bezel
/// - Multi-monitor drop detection + smart `left` / `center` / `right` and `top` / `bottom` (32%) anchoring
pub fn commit_user_window_drag(
    settings: &HudSettings,
    canvas_origin: (f32, f32),
    active_rect: RectF,
    mouse_screen: (f32, f32),
    displays: &[DisplayMetrics],
    current_display_idx: usize,
) -> DragCommitResult {
    let fallback_display = DisplayMetrics::default();
    let any_hardware_notch = displays.iter().any(|d| d.has_hardware_notch());
    let current_style = settings.resolved_collapsed_style_for(any_hardware_notch);

    let vis_left_x = canvas_origin.0 + active_rect.x;
    let vis_right_x = canvas_origin.0 + active_rect.max_x();
    let vis_mid_x = canvas_origin.0 + active_rect.mid_x();
    let vis_top_y = canvas_origin.1 + active_rect.y;
    let vis_bottom_y = canvas_origin.1 + active_rect.max_y();
    let vis_mid_y = (vis_top_y + vis_bottom_y) * 0.5;

    // 1. Hardware-notch magnetic snap for Dynamic Island styles (`e05` / `island`)
    if matches!(
        current_style,
        HudCollapsedStyle::E05 | HudCollapsedStyle::Island
    ) {
        if let Some((notch_idx, notch_display)) = displays
            .iter()
            .enumerate()
            .find(|(_, d)| d.has_hardware_notch())
        {
            let notch = notch_display.notch;
            let near_notch_x = (vis_mid_x - notch.notch_center_x).abs() < NOTCH_SNAP_X_THRESHOLD
                || (mouse_screen.0 - notch.notch_center_x).abs() < NOTCH_SNAP_X_THRESHOLD;
            let near_notch_top = vis_top_y <= notch_display.full_frame.y + NOTCH_SNAP_TOP_THRESHOLD
                || mouse_screen.1 <= notch_display.full_frame.y + NOTCH_SNAP_TOP_THRESHOLD;

            if near_notch_x && near_notch_top {
                let mut next = settings.clone();
                next.collapsed_style = Some(HudCollapsedStyle::E05.as_str().to_string());
                next.position_preset = "top_center".to_string();
                clear_custom_anchors(&mut next);
                return DragCommitResult {
                    settings: next,
                    snapped_to_notch: true,
                    detached_from_notch: false,
                    drop_display_index: notch_idx,
                };
            }
        }
    }

    // 2. Find drop monitor across all screens (60pt border tolerance)
    let (drop_idx, drop_display) = displays
        .iter()
        .enumerate()
        .find(|(_, d)| {
            d.full_frame
                .inset(-60.0, -60.0)
                .contains(vis_mid_x, vis_mid_y)
        })
        .or_else(|| {
            displays
                .get(current_display_idx)
                .map(|d| (current_display_idx, d))
        })
        .or_else(|| displays.first().map(|d| (0, d)))
        .unwrap_or((0, &fallback_display));

    let vis = drop_display.work_area;
    let mut next = settings.clone();

    // Dragging `e05` away from the notch morphs seamlessly into floating `island`!
    let detached_from_notch = current_style == HudCollapsedStyle::E05;
    if detached_from_notch {
        next.collapsed_style = Some(HudCollapsedStyle::Island.as_str().to_string());
    }

    next.position_preset = "custom".to_string();
    next.custom_top_center_x = Some(f64::from(vis_mid_x));

    if detached_from_notch {
        next.custom_anchor_mode = Some("center".to_string());
        next.custom_anchor_x = Some(f64::from(vis_mid_x));
    } else if vis_mid_x > vis.mid_x() + HORIZONTAL_ANCHOR_DEADZONE {
        next.custom_anchor_mode = Some("right".to_string());
        next.custom_anchor_x = Some(f64::from(vis_right_x));
    } else if vis_mid_x < vis.mid_x() - HORIZONTAL_ANCHOR_DEADZONE {
        next.custom_anchor_mode = Some("left".to_string());
        next.custom_anchor_x = Some(f64::from(vis_left_x));
    } else {
        next.custom_anchor_mode = Some("center".to_string());
        next.custom_anchor_x = Some(f64::from(vis_mid_x));
    }

    // Bottom 32% of work area switches to bottom-anchored expansion (expands upward)
    let bottom_zone_start_y = vis.max_y() - vis.height * BOTTOM_ANCHOR_FRACTION;
    if !detached_from_notch && vis_mid_y > bottom_zone_start_y {
        next.custom_vertical_mode = Some("bottom".to_string());
        next.custom_bottom_y = Some(f64::from(vis_bottom_y));
        next.custom_top_y = Some(f64::from(vis_top_y));
    } else {
        next.custom_vertical_mode = Some("top".to_string());
        next.custom_top_y = Some(f64::from(vis_top_y));
        next.custom_bottom_y = None;
    }

    DragCommitResult {
        settings: next,
        snapped_to_notch: false,
        detached_from_notch,
        drop_display_index: drop_idx,
    }
}

/// Clears all persisted custom drag anchor fields (used on preset selection or notch snap).
pub fn clear_custom_anchors(settings: &mut HudSettings) {
    settings.custom_top_center_x = None;
    settings.custom_top_y = None;
    settings.custom_bottom_y = None;
    settings.custom_vertical_mode = None;
    settings.custom_anchor_mode = None;
    settings.custom_anchor_x = None;
}

/// Exact 1:1 port of `HudViewModel.isAllIdleForLong` in `AgyFloatingHud.swift`.
pub fn is_all_idle_for_long(
    settings: &HudSettings,
    primary_session: Option<&SessionSnapshot>,
    now: DateTime<Utc>,
    has_flash_banner: bool,
    is_expanded: bool,
) -> bool {
    if !settings.auto_dim_idle || has_flash_banner || is_expanded {
        return false;
    }
    let Some(primary) = primary_session else {
        return true;
    };
    if primary.phase.is_active() {
        return false;
    }
    let elapsed_secs = (now - primary.updated_at).num_milliseconds() as f64 / 1000.0;
    elapsed_secs > IDLE_DIM_THRESHOLD_SECS
}

/// Exact 1:1 port of `AppDelegate.syncPanelAlpha` in `AgyFloatingHud.swift`.
pub fn compute_panel_alpha(
    settings: &HudSettings,
    has_hardware_notch: bool,
    has_flash_banner: bool,
    all_idle_for_long: bool,
    is_expanded: bool,
) -> f64 {
    let cs = settings.resolved_collapsed_style_for(has_hardware_notch);
    if cs == HudCollapsedStyle::E05 {
        return 1.0;
    }
    let base = settings.clamped_opacity();
    if cs == HudCollapsedStyle::Island {
        base.max(0.95)
    } else if has_flash_banner {
        base.max(0.92)
    } else if all_idle_for_long && !is_expanded {
        if cs == HudCollapsedStyle::Capsule {
            (base * 0.65).max(0.32)
        } else {
            (base * 0.92).max(0.85)
        }
    } else {
        base
    }
}

/// Returns `true` iff a Windows full executable path belongs to Antigravity Desktop
/// (`antigravity.exe` basename, case-insensitive) and is not a browser or terminal.
pub fn matches_antigravity_windows_exe(full_path: &str) -> bool {
    let trimmed = full_path.trim().trim_end_matches(['\\', '/']);
    let basename = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if basename.is_empty() {
        return false;
    }
    const EXCLUDED: &[&str] = &[
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "windowsterminal.exe",
        "wt.exe",
        "code.exe",
        "cmd.exe",
        "powershell.exe",
        "pwsh.exe",
    ];
    if EXCLUDED.contains(&basename.as_str()) {
        return false;
    }
    basename == "antigravity.exe"
}

/// Returns `true` iff an X11 `WM_CLASS` property string (`instance\0Class\0`) identifies
/// Antigravity Desktop while explicitly excluding browsers, terminals, and other editors.
pub fn matches_antigravity_linux_wm_class(wm_class: &str) -> bool {
    let lower = wm_class.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split('\0')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return false;
    }

    const EXCLUDED_SUBSTRINGS: &[&str] = &[
        "chrome",
        "chromium",
        "firefox",
        "navigator",
        "brave",
        "msedge",
        "microsoft-edge",
        "opera",
        "vivaldi",
        "zen-browser",
        "kitty",
        "alacritty",
        "wezterm",
        "gnome-terminal",
        "konsole",
        "xterm",
        "urxvt",
        "rxvt",
        "foot",
        "tilix",
        "terminator",
        "ghostty",
        "vscode",
        "code-oss",
    ];

    for token in &tokens {
        if *token == "code"
            || *token == "edge"
            || EXCLUDED_SUBSTRINGS.iter().any(|ex| token.contains(ex))
        {
            return false;
        }
    }

    tokens.iter().any(|token| token.contains("antigravity"))
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use hud_core::{NotchScreenMetrics, SessionPhase};

    use super::*;

    fn macbook_notch_display() -> DisplayMetrics {
        let full = RectF::new(0.0, 0.0, 1512.0, 982.0);
        let work = RectF::new(0.0, 38.0, 1512.0, 944.0);
        DisplayMetrics {
            full_frame: full,
            work_area: work,
            scale_factor: 2.0,
            notch: NotchScreenMetrics {
                has_hardware_notch: true,
                notch_width: 186.0,
                notch_height: 34.0,
                notch_center_x: 756.0,
                menu_bar_height: 38.0,
                screen_frame: full,
                visible_frame: work,
            },
        }
    }

    fn external_right_display() -> DisplayMetrics {
        let full = RectF::new(1512.0, 0.0, 1920.0, 1080.0);
        let work = RectF::new(1512.0, 28.0, 1920.0, 1012.0);
        DisplayMetrics {
            full_frame: full,
            work_area: work,
            scale_factor: 1.0,
            notch: NotchScreenMetrics {
                has_hardware_notch: false,
                notch_width: 0.0,
                notch_height: 0.0,
                notch_center_x: full.mid_x(),
                menu_bar_height: 28.0,
                screen_frame: full,
                visible_frame: work,
            },
        }
    }

    #[test]
    fn preset_positions_match_canvas_anchoring_invariants() {
        let d = external_right_display();
        let displays = [d];

        // 1. top_right with e01 beacon -> right edge at work.max_x - 14, top at work.y + 14
        let mut s = HudSettings {
            collapsed_style: Some("e01".to_string()),
            position_preset: "top_right".to_string(),
            ..HudSettings::default()
        };
        let p = compute_canvas_origin(&s, &displays, 0);
        assert_eq!(
            p.origin_x + HudCanvasMetrics::WIDTH - HudCanvasMetrics::H_PAD,
            d.work_area.max_x() - SCREEN_MARGIN
        );
        assert_eq!(
            p.origin_y + HudCanvasMetrics::V_PAD,
            d.work_area.y + SCREEN_MARGIN
        );
        assert!(!p.elevate_for_notch);

        // 2. top_right with island auto-centers at top (work.y + 6)
        s.collapsed_style = Some("island".to_string());
        let p_island = compute_canvas_origin(&s, &displays, 0);
        assert_eq!(
            p_island.origin_x + HudCanvasMetrics::WIDTH * 0.5,
            d.work_area.mid_x()
        );
        assert_eq!(
            p_island.origin_y + HudCanvasMetrics::V_PAD,
            d.work_area.y + TOP_CENTER_MARGIN
        );

        // 3. bottom_left -> left edge at work.x + 14, bottom at work.max_y - 14
        s.position_preset = "bottom_left".to_string();
        let p_bl = compute_canvas_origin(&s, &displays, 0);
        assert_eq!(
            p_bl.origin_x + HudCanvasMetrics::H_PAD,
            d.work_area.x + SCREEN_MARGIN
        );
        assert_eq!(
            p_bl.origin_y + HudCanvasMetrics::HEIGHT - HudCanvasMetrics::V_PAD,
            d.work_area.max_y() - SCREEN_MARGIN
        );

        // 4. bottom_right -> right edge at work.max_x - 14, bottom at work.max_y - 14
        s.position_preset = "bottom_right".to_string();
        let p_br = compute_canvas_origin(&s, &displays, 0);
        assert_eq!(
            p_br.origin_x + HudCanvasMetrics::WIDTH - HudCanvasMetrics::H_PAD,
            d.work_area.max_x() - SCREEN_MARGIN
        );
        assert_eq!(
            p_br.origin_y + HudCanvasMetrics::HEIGHT - HudCanvasMetrics::V_PAD,
            d.work_area.max_y() - SCREEN_MARGIN
        );
    }

    #[test]
    fn notch_e05_detach_to_island_and_magnetic_snap_back() {
        let displays = [macbook_notch_display(), external_right_display()];

        // E05 locks to hardware notch center and full_frame.y (0)
        let s = HudSettings {
            collapsed_style: Some("e05".to_string()),
            ..HudSettings::default()
        };
        let p0 = compute_canvas_origin(&s, &displays, 1);
        assert_eq!(p0.display_index, 0);
        assert!(p0.elevate_for_notch);
        assert_eq!(p0.origin_x, 756.0 - 250.0);
        assert_eq!(p0.origin_y, 0.0);

        // Dragging E05 down & right onto the secondary display detaches to `island`
        let active_rect = RectF::new(100.0, 0.0, 300.0, 34.0);
        let detached = commit_user_window_drag(
            &s,
            (2200.0, 240.0),
            active_rect,
            (2450.0, 260.0),
            &displays,
            0,
        );
        assert!(detached.detached_from_notch);
        assert!(!detached.snapped_to_notch);
        assert_eq!(detached.drop_display_index, 1);
        assert_eq!(detached.settings.collapsed_style.as_deref(), Some("island"));
        assert_eq!(detached.settings.position_preset, "custom");
        assert_eq!(
            detached.settings.custom_anchor_mode.as_deref(),
            Some("center")
        );
        assert_eq!(
            detached.settings.custom_vertical_mode.as_deref(),
            Some("top")
        );

        // Dragging `island` back near the MacBook notch magnetically snaps back to `e05`
        let snapped = commit_user_window_drag(
            &detached.settings,
            (530.0, 12.0),
            RectF::new(160.0, 18.0, 180.0, 34.0),
            (740.0, 24.0),
            &displays,
            1,
        );
        assert!(snapped.snapped_to_notch);
        assert!(!snapped.detached_from_notch);
        assert_eq!(snapped.drop_display_index, 0);
        assert_eq!(snapped.settings.collapsed_style.as_deref(), Some("e05"));
        assert_eq!(snapped.settings.position_preset, "top_center");
        assert!(snapped.settings.custom_top_center_x.is_none());
        assert!(snapped.settings.custom_anchor_x.is_none());
    }

    #[test]
    fn custom_drag_multi_monitor_clamping_and_bottom_anchor_detection() {
        let displays = [macbook_notch_display(), external_right_display()];
        let s = HudSettings {
            collapsed_style: Some("e01".to_string()),
            ..HudSettings::default()
        };

        // Drop in bottom-right 32% of secondary monitor
        let active_rect = RectF::new(350.0, 500.0, 126.0, 40.0);
        let res = commit_user_window_drag(
            &s,
            (2800.0, 420.0),
            active_rect,
            (3210.0, 940.0),
            &displays,
            0,
        );
        assert_eq!(res.drop_display_index, 1);
        assert_eq!(res.settings.position_preset, "custom");
        assert_eq!(res.settings.custom_anchor_mode.as_deref(), Some("right"));
        assert_eq!(res.settings.custom_vertical_mode.as_deref(), Some("bottom"));
        assert!(res.settings.custom_bottom_y.is_some());

        // Clamping test: anchor dragged over monitor 2's bottom taskbar/right bezel clamps inside work_area
        let mut out_of_bounds = res.settings.clone();
        out_of_bounds.custom_anchor_x = Some(3440.0); // past monitor 2 max_x (3432), within 80pt probe margin
        out_of_bounds.custom_bottom_y = Some(1075.0); // past monitor 2 work_area.max_y (1040), inside full_frame
        let placed = compute_canvas_origin(&out_of_bounds, &displays, 0);
        assert_eq!(placed.display_index, 1);
        let vis = displays[1].work_area;
        let resolved_right = placed.origin_x + HudCanvasMetrics::WIDTH - HudCanvasMetrics::H_PAD;
        let resolved_bottom = placed.origin_y + HudCanvasMetrics::HEIGHT - HudCanvasMetrics::V_PAD;
        assert!(resolved_right <= vis.max_x() - 2.0);
        assert!(resolved_bottom <= vis.max_y() - 2.0);
        assert!(resolved_bottom >= vis.y + 36.0);
    }

    #[test]
    fn panel_alpha_and_idle_dim_match_swift_rules() {
        let now = DateTime::from_timestamp(1_766_700_000, 0).unwrap();
        let mut s = HudSettings {
            opacity: 0.70,
            auto_dim_idle: true,
            collapsed_style: Some("e05".to_string()),
            ..HudSettings::default()
        };

        // E05 is always 1.0 opaque
        assert_eq!(compute_panel_alpha(&s, true, false, true, false), 1.0);

        // Island floors at 0.95
        s.collapsed_style = Some("island".to_string());
        assert!((compute_panel_alpha(&s, false, false, true, false) - 0.95).abs() < 1e-6);

        // Flash banner boosts to at least 0.92
        s.collapsed_style = Some("capsule".to_string());
        assert!((compute_panel_alpha(&s, false, true, false, false) - 0.92).abs() < 1e-6);

        // Idle dim on capsule vs non-capsule beacon
        assert!((compute_panel_alpha(&s, false, false, true, false) - 0.455).abs() < 1e-6);
        s.collapsed_style = Some("e01".to_string());
        assert!((compute_panel_alpha(&s, false, false, true, false) - 0.85).abs() < 1e-6);

        // is_all_idle_for_long checks 180s cutoff, active phase, expanded, flash, auto_dim_idle
        let mut sess = SessionSnapshot {
            id: "s1".into(),
            short_id: "s1".into(),
            project_id: String::new(),
            conversation_title: "Demo".into(),
            workspace_name: String::new(),
            model_short_name: String::new(),
            prompt_title: String::new(),
            phase: SessionPhase::Completed,
            detail_text: String::new(),
            step_count: 1,
            turn_tool_count: 0,
            turn_tool_mix: String::new(),
            task_stats: None,
            turn_started_at: now - Duration::seconds(240),
            updated_at: now - Duration::seconds(185),
            completed_at: Some(now - Duration::seconds(185)),
        };
        assert!(is_all_idle_for_long(&s, Some(&sess), now, false, false));
        assert!(!is_all_idle_for_long(&s, Some(&sess), now, true, false));
        assert!(!is_all_idle_for_long(&s, Some(&sess), now, false, true));

        sess.updated_at = now - Duration::seconds(120);
        assert!(!is_all_idle_for_long(&s, Some(&sess), now, false, false));

        sess.phase = SessionPhase::Thinking;
        sess.updated_at = now - Duration::seconds(300);
        assert!(!is_all_idle_for_long(&s, Some(&sess), now, false, false));
    }

    #[test]
    fn focus_matching_excludes_browsers_and_terminals() {
        assert!(matches_antigravity_windows_exe(
            r"C:\Users\dev\AppData\Local\Antigravity\Antigravity.exe"
        ));
        assert!(!matches_antigravity_windows_exe(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        ));
        assert!(!matches_antigravity_windows_exe(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        ));
        assert!(!matches_antigravity_windows_exe(
            r"C:\Users\dev\AppData\Local\Programs\Microsoft VS Code\Code.exe"
        ));

        assert!(matches_antigravity_linux_wm_class(
            "antigravity\0Antigravity\0"
        ));
        assert!(matches_antigravity_linux_wm_class(
            "antigravity-desktop\0Antigravity"
        ));
        assert!(!matches_antigravity_linux_wm_class(
            "google-chrome\0Google-chrome\0"
        ));
        assert!(!matches_antigravity_linux_wm_class(
            "antigravity-tab\0firefox\0"
        ));
        assert!(!matches_antigravity_linux_wm_class(
            "gnome-terminal-server\0Gnome-terminal\0"
        ));
        assert!(!matches_antigravity_linux_wm_class("code\0Code\0"));
    }
}
