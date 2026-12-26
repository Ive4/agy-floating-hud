//! Shared platform-independent HUD state machine (`HudController`) driving
//! `HudRenderer`, `HoverMorphState`, `FrameScheduler`, `HitMap` dispatch,
//! `MenuCommand` execution, drag/notch persistence, fast-jump bridge, flash banner
//! auto-clear (`4.8s`), and sound alert debounce (`2.0s`).

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use hud_core::{
    clear_completed_sessions, dismiss_session, AlertSound, DisplayMetrics, EngineHandle,
    FastBridgeClient, FlashBanner, HudCollapsedStyle, HudEngineSnapshot, HudPaths, HudSettings,
    RectF, SessionSnapshot,
};
use hud_render::{
    FrameScheduleInput, FrameScheduler, HitTarget, HoverMorphState, HudRenderer, RenderFrame,
    RenderInput,
};

use crate::menu::MenuCommand;
use crate::positioning::{
    clear_custom_anchors, commit_user_window_drag, compute_canvas_origin, compute_panel_alpha,
    is_all_idle_for_long, tight_window_rect, CanvasPlacement, IDLE_DIM_THRESHOLD_SECS,
};

/// Pointer drag initiation threshold in logical pixels (matches `AgyFloatingHud.swift:6626`).
pub const DRAG_THRESHOLD_PX: f32 = 4.5;

/// Auto-dismiss duration for transient phase-transition flash banners (`AgyFloatingHud.swift:1995`).
pub const FLASH_BANNER_DURATION: Duration = Duration::from_millis(4800);

/// Minimum interval between alert chimes (`AgyFloatingHud.swift:2000`).
pub const SOUND_DEBOUNCE: Duration = Duration::from_secs(2);

/// Duration of the `"跳转中…"` feedback highlight on a clicked session (`AgyFloatingHud.swift:1471`).
pub const JUMP_INDICATOR_DURATION: Duration = Duration::from_millis(900);

/// Short collapse delay after clicking a session while unpinned (`AgyFloatingHud.swift:1481`).
pub const COLLAPSE_AFTER_JUMP_DELAY: Duration = Duration::from_millis(120);

/// Time to retain the mid-morph expanded pixmap cache after collapsing to idle.
pub const MORPH_CACHE_IDLE_TTL: Duration = Duration::from_secs(10);

/// Side effects emitted by [`HudController`] methods for the thin OS shell to perform.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ControllerEffects {
    pub needs_present: bool,
    pub visibility_changed: bool,
    pub window_moved: bool,
    pub menu_changed: bool,
    pub timer_changed: bool,
    pub sound_to_play: Option<AlertSound>,
    pub focus_antigravity: bool,
    pub quit: bool,
    pub persist_settings: Option<HudSettings>,
    pub clear_completed: bool,
    pub dismiss_session: Option<String>,
    pub hardware_notch_changed: Option<bool>,
}

impl ControllerEffects {
    pub fn merge(&mut self, other: Self) {
        self.needs_present |= other.needs_present;
        self.visibility_changed |= other.visibility_changed;
        self.window_moved |= other.window_moved;
        self.menu_changed |= other.menu_changed;
        self.timer_changed |= other.timer_changed;
        if other.sound_to_play.is_some() {
            self.sound_to_play = other.sound_to_play;
        }
        self.focus_antigravity |= other.focus_antigravity;
        self.quit |= other.quit;
        if other.persist_settings.is_some() {
            self.persist_settings = other.persist_settings;
        }
        self.clear_completed |= other.clear_completed;
        if other.dismiss_session.is_some() {
            self.dismiss_session = other.dismiss_session;
        }
        if other.hardware_notch_changed.is_some() {
            self.hardware_notch_changed = other.hardware_notch_changed;
        }
    }

    pub fn has_any_effect(&self) -> bool {
        self.needs_present
            || self.visibility_changed
            || self.window_moved
            || self.menu_changed
            || self.timer_changed
            || self.sound_to_play.is_some()
            || self.focus_antigravity
            || self.quit
            || self.persist_settings.is_some()
            || self.clear_completed
            || self.dismiss_session.is_some()
            || self.hardware_notch_changed.is_some()
    }

    /// Forwards background engine mutations (`settings`, `clear`, `dismiss`, `notch`) to `EngineHandle`.
    pub fn dispatch_to_engine(&self, engine: &EngineHandle) {
        if let Some(notch) = self.hardware_notch_changed {
            engine.set_hardware_notch(notch);
        }
        if self.clear_completed {
            engine.clear_completed();
        } else if let Some(ref sid) = self.dismiss_session {
            engine.dismiss_session(sid.clone());
        } else if let Some(ref settings) = self.persist_settings {
            engine.update_settings(settings.clone());
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PointerPressState {
    press_screen: (f32, f32),
    drag_start_canvas_origin: (f32, f32),
    is_dragging: bool,
}

/// Shared HUD state machine driving all three OS window shells.
pub struct HudController {
    renderer: HudRenderer,
    morph: HoverMorphState,
    snapshot: HudEngineSnapshot,
    displays: Vec<DisplayMetrics>,
    current_display_idx: usize,
    canvas_origin: (f32, f32),
    elevate_for_notch: bool,
    last_frame: Option<RenderFrame>,
    flash_banner: Option<FlashBanner>,
    flash_banner_expires_at: Option<Instant>,
    jumping_session_id: Option<String>,
    jumping_expires_at: Option<Instant>,
    collapse_after_jump_at: Option<Instant>,
    last_chime_at: Option<Instant>,
    prev_clearable_count: usize,
    hovered_target: Option<HitTarget>,
    pointer_down: Option<PointerPressState>,
    started_at: Instant,
    last_step_at: Instant,
    last_anim_frame_at: Instant,
    last_idle_dim_state: bool,
    gpu_star_offload: bool,
    collapsed_since: Option<Instant>,
    dirty: bool,
    should_quit: bool,
    bridge: FastBridgeClient,
}

impl HudController {
    pub fn new(
        paths: &HudPaths,
        initial_snapshot: HudEngineSnapshot,
        displays: Vec<DisplayMetrics>,
        now: Instant,
    ) -> Self {
        let displays = if displays.is_empty() {
            vec![DisplayMetrics::default()]
        } else {
            displays
        };
        let pinned = initial_snapshot.settings.pinned_expanded;
        let prev_clearable_count = initial_snapshot.clearable_count();
        let placement = compute_canvas_origin(&initial_snapshot.settings, &displays, 0);

        Self {
            renderer: HudRenderer::new(),
            morph: HoverMorphState::new(pinned),
            snapshot: initial_snapshot,
            displays,
            current_display_idx: placement.display_index,
            canvas_origin: (placement.origin_x, placement.origin_y),
            elevate_for_notch: placement.elevate_for_notch,
            last_frame: None,
            flash_banner: None,
            flash_banner_expires_at: None,
            jumping_session_id: None,
            jumping_expires_at: None,
            collapse_after_jump_at: None,
            last_chime_at: None,
            prev_clearable_count,
            hovered_target: None,
            pointer_down: None,
            started_at: now,
            last_step_at: now,
            last_anim_frame_at: now,
            last_idle_dim_state: false,
            gpu_star_offload: false,
            collapsed_since: if pinned { None } else { Some(now) },
            dirty: true,
            should_quit: false,
            bridge: FastBridgeClient::from_paths(paths),
        }
    }

    pub fn settings(&self) -> &HudSettings {
        &self.snapshot.settings
    }

    pub fn snapshot(&self) -> &HudEngineSnapshot {
        &self.snapshot
    }

    pub fn displays(&self) -> &[DisplayMetrics] {
        &self.displays
    }

    pub fn current_display_index(&self) -> usize {
        self.current_display_idx
            .min(self.displays.len().saturating_sub(1))
    }

    pub fn active_display(&self) -> DisplayMetrics {
        self.displays
            .get(self.current_display_index())
            .copied()
            .unwrap_or_default()
    }

    pub fn has_hardware_notch(&self) -> bool {
        self.displays.iter().any(|d| d.has_hardware_notch())
    }

    pub fn canvas_origin(&self) -> (f32, f32) {
        self.canvas_origin
    }

    pub fn elevate_for_notch(&self) -> bool {
        self.elevate_for_notch
    }

    pub fn is_dragging(&self) -> bool {
        self.pointer_down.is_some_and(|p| p.is_dragging)
    }

    pub fn is_pointer_pressed(&self) -> bool {
        self.pointer_down.is_some()
    }

    pub fn is_pointer_engaged(&self) -> bool {
        self.pointer_down.is_some()
            || self.morph.pointer_inside
            || self.morph.is_hover_arming
            || self.morph.is_hovered
            || self.hovered_target.is_some()
    }

    pub fn is_expanded(&self) -> bool {
        self.morph.is_expanded()
    }

    pub fn is_spring_in_motion(&self) -> bool {
        self.morph.is_spring_in_motion()
    }

    pub fn set_gpu_star_offload(&mut self, enabled: bool) {
        self.gpu_star_offload = enabled;
        self.dirty = true;
    }

    pub fn has_pending_interaction_timer(&self) -> bool {
        self.morph.next_timer_deadline().is_some()
            || self.jumping_expires_at.is_some()
            || self.collapse_after_jump_at.is_some()
    }

    pub fn is_visible(&self) -> bool {
        self.snapshot.settings.visible
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn flash_banner(&self) -> Option<&FlashBanner> {
        self.flash_banner.as_ref()
    }

    pub fn jumping_session_id(&self) -> Option<&str> {
        self.jumping_session_id.as_deref()
    }

    pub fn last_frame(&self) -> Option<&RenderFrame> {
        self.last_frame.as_ref()
    }

    /// Tight window rectangle in top-down logical screen coordinates for Windows/Linux shells.
    pub fn tight_window_rect(&self) -> Option<RectF> {
        self.last_frame
            .as_ref()
            .map(|frame| tight_window_rect(self.canvas_origin, frame.logical_bounds))
    }

    /// Computes effective panel alpha (`syncPanelAlpha` parity) for diagnostics & testing.
    pub fn effective_panel_alpha(&self, utc_now: DateTime<Utc>) -> f64 {
        let idle = is_all_idle_for_long(
            &self.snapshot.settings,
            self.snapshot.primary_session(),
            utc_now,
            self.flash_banner.is_some(),
            self.morph.is_expanded(),
        );
        compute_panel_alpha(
            &self.snapshot.settings,
            self.has_hardware_notch(),
            self.flash_banner.is_some(),
            idle,
            self.morph.is_expanded(),
        )
    }

    /// Builds the complete menu tree reflecting current settings & notch status.
    pub fn build_menu_model(&self) -> crate::menu::MenuModel {
        crate::menu::MenuModel::build(&self.snapshot.settings, self.has_hardware_notch())
    }

    /// Returns `true` if top-down logical screen coordinate `(screen_x, screen_y)` falls inside
    /// the padded active HUD hit region (matching `AgyFloatingHud.swift:evaluateMouseHover`).
    pub fn is_screen_point_in_hit_zone(&self, screen_x: f32, screen_y: f32) -> bool {
        if !self.snapshot.settings.visible {
            return false;
        }
        let Some(frame) = &self.last_frame else {
            return false;
        };
        let cx = screen_x - self.canvas_origin.0;
        let cy = screen_y - self.canvas_origin.1;
        let pad = if self.morph.is_expanded() { 8.0 } else { 4.5 };
        frame.active_rect.inset(-pad, -pad).contains(cx, cy)
    }

    /// Ingests a new snapshot emitted by `hud_core::watcher`.
    pub fn apply_engine_snapshot(
        &mut self,
        snapshot: HudEngineSnapshot,
        now: Instant,
    ) -> ControllerEffects {
        let mut effects = ControllerEffects::default();
        let old_visible = self.snapshot.settings.visible;
        let old_settings = self.snapshot.settings.clone();
        let has_notch = self.has_hardware_notch();
        let was_spring = self.morph.is_spring_in_motion();
        let was_timer = self.morph.next_timer_deadline();
        let was_active = self.snapshot.active_count() > 0;

        let new_clearable = snapshot.clearable_count();
        if new_clearable > self.prev_clearable_count {
            self.morph.trigger_done_pop(now);
        }
        self.prev_clearable_count = new_clearable;

        for alert in &snapshot.alerts {
            self.flash_banner = Some(alert.banner.clone());
            self.flash_banner_expires_at = Some(now + FLASH_BANNER_DURATION);

            if snapshot.settings.sound_enabled {
                let allow_chime = self
                    .last_chime_at
                    .is_none_or(|last| now.saturating_duration_since(last) > SOUND_DEBOUNCE);
                if allow_chime {
                    self.last_chime_at = Some(now);
                    effects.sound_to_play = Some(alert.sound);
                }
            }
        }

        self.snapshot = snapshot;
        self.morph.set_pinned(
            self.snapshot.settings.pinned_expanded,
            &self.snapshot.settings,
            has_notch,
        );
        self.sync_animation_clock(was_spring, was_active, now);
        if was_spring != self.morph.is_spring_in_motion()
            || was_timer != self.morph.next_timer_deadline()
            || was_active != (self.snapshot.active_count() > 0)
        {
            effects.timer_changed = true;
        }

        if old_visible != self.snapshot.settings.visible {
            effects.visibility_changed = true;
        }
        if old_settings != self.snapshot.settings {
            effects.menu_changed = true;
        }

        if !self.is_dragging() {
            let moved = self.recompute_placement();
            effects.window_moved |= moved;
        }

        self.dirty = true;
        effects.needs_present = true;
        effects
    }

    /// Updates monitor topology (e.g., on display connect/disconnect or DPI change).
    pub fn update_displays(&mut self, displays: Vec<DisplayMetrics>) -> ControllerEffects {
        let mut effects = ControllerEffects::default();
        let old_notch = self.has_hardware_notch();
        self.displays = if displays.is_empty() {
            vec![DisplayMetrics::default()]
        } else {
            displays
        };
        let new_notch = self.has_hardware_notch();
        if old_notch != new_notch {
            effects.hardware_notch_changed = Some(new_notch);
            effects.menu_changed = true;
        }
        if !self.is_dragging() {
            let moved = self.recompute_placement();
            effects.window_moved |= moved;
        }
        self.dirty = true;
        effects.needs_present = true;
        effects
    }

    /// Records mouse press in top-down logical screen coordinates.
    pub fn on_pointer_down(&mut self, screen_x: f32, screen_y: f32) -> ControllerEffects {
        self.pointer_down = Some(PointerPressState {
            press_screen: (screen_x, screen_y),
            drag_start_canvas_origin: self.canvas_origin,
            is_dragging: false,
        });
        ControllerEffects::default()
    }

    /// Handles pointer motion / drag in top-down logical screen coordinates.
    pub fn on_pointer_move(
        &mut self,
        screen_x: f32,
        screen_y: f32,
        now: Instant,
    ) -> ControllerEffects {
        let mut effects = ControllerEffects::default();
        let was_spring = self.morph.is_spring_in_motion();
        let was_timer = self.morph.next_timer_deadline();
        let was_active = self.snapshot.active_count() > 0;

        if let Some(mut press) = self.pointer_down {
            let dx = screen_x - press.press_screen.0;
            let dy = screen_y - press.press_screen.1;
            if !press.is_dragging && dx.hypot(dy) > DRAG_THRESHOLD_PX {
                press.is_dragging = true;
                self.morph.cancel_pending_hover_for_drag();
                self.sync_animation_clock(was_spring, was_active, now);
                if was_spring != self.morph.is_spring_in_motion()
                    || was_timer != self.morph.next_timer_deadline()
                {
                    effects.timer_changed = true;
                }
                self.dirty = true;
                effects.needs_present = true;
            }
            self.pointer_down = Some(press);

            if press.is_dragging {
                let next_origin = (
                    (press.drag_start_canvas_origin.0 + dx).round(),
                    (press.drag_start_canvas_origin.1 + dy).round(),
                );
                if next_origin != self.canvas_origin {
                    self.canvas_origin = next_origin;
                    effects.window_moved = true;
                }
                return effects;
            }
        }

        if !self.snapshot.settings.visible {
            return effects;
        }

        let inside = self.is_screen_point_in_hit_zone(screen_x, screen_y);
        let was_arming = self.morph.is_hover_arming;
        let was_hovered = self.morph.is_hovered;
        let has_notch = self.has_hardware_notch();

        self.morph
            .set_hovering(inside, now, &self.snapshot.settings, has_notch);
        self.sync_animation_clock(was_spring, was_active, now);
        if was_spring != self.morph.is_spring_in_motion()
            || was_timer != self.morph.next_timer_deadline()
        {
            effects.timer_changed = true;
        }

        let next_hovered = if inside {
            let cx = screen_x - self.canvas_origin.0;
            let cy = screen_y - self.canvas_origin.1;
            self.last_frame
                .as_ref()
                .and_then(|f| f.hit_map.hit_test(cx, cy).cloned())
        } else {
            None
        };

        if next_hovered != self.hovered_target
            || was_arming != self.morph.is_hover_arming
            || was_hovered != self.morph.is_hovered
        {
            self.hovered_target = next_hovered;
            self.dirty = true;
            effects.needs_present = true;
        }

        effects
    }

    /// Handles pointer exiting the HUD window.
    pub fn on_pointer_leave(&mut self, now: Instant) -> ControllerEffects {
        let mut effects = ControllerEffects::default();
        if self.is_dragging() {
            return effects;
        }
        let was_spring = self.morph.is_spring_in_motion();
        let was_timer = self.morph.next_timer_deadline();
        let was_active = self.snapshot.active_count() > 0;
        let was_arming = self.morph.is_hover_arming;
        let has_notch = self.has_hardware_notch();
        self.morph
            .set_hovering(false, now, &self.snapshot.settings, has_notch);
        self.sync_animation_clock(was_spring, was_active, now);
        if was_spring != self.morph.is_spring_in_motion()
            || was_timer != self.morph.next_timer_deadline()
        {
            effects.timer_changed = true;
        }

        if self.hovered_target.is_some() || was_arming != self.morph.is_hover_arming {
            self.hovered_target = None;
            self.dirty = true;
            effects.needs_present = true;
        }
        effects
    }

    /// Handles left-button release in top-down logical screen coordinates:
    /// commits window drag if dragging, otherwise dispatches the analytical `HitMap` target.
    pub fn on_pointer_up(
        &mut self,
        screen_x: f32,
        screen_y: f32,
        now: Instant,
    ) -> ControllerEffects {
        let mut effects = ControllerEffects::default();
        let press = self.pointer_down.take();

        if press.is_some_and(|p| p.is_dragging) {
            let active_rect = self
                .last_frame
                .as_ref()
                .map(|f| f.active_rect)
                .unwrap_or_else(|| RectF::new(100.0, 18.0, 200.0, 36.0));
            let committed = commit_user_window_drag(
                &self.snapshot.settings,
                self.canvas_origin,
                active_rect,
                (screen_x, screen_y),
                &self.displays,
                self.current_display_idx,
            );
            let mut next_settings = committed.settings;
            next_settings.normalize(self.has_hardware_notch());
            self.snapshot.settings = next_settings.clone();
            self.current_display_idx = committed.drop_display_index;
            self.recompute_placement();

            effects.persist_settings = Some(next_settings);
            effects.window_moved = true;
            effects.menu_changed = true;
            self.dirty = true;
            effects.needs_present = true;

            // Re-evaluate hover state at release point
            let hover_fx = self.on_pointer_move(screen_x, screen_y, now);
            effects.merge(hover_fx);
            return effects;
        }

        let cx = screen_x - self.canvas_origin.0;
        let cy = screen_y - self.canvas_origin.1;
        let target = self
            .last_frame
            .as_ref()
            .and_then(|f| f.hit_map.hit_test(cx, cy).cloned());

        if let Some(hit) = target {
            effects.merge(self.dispatch_hit_target(hit, now));
        }

        effects
    }

    fn dispatch_hit_target(&mut self, target: HitTarget, now: Instant) -> ControllerEffects {
        let mut effects = ControllerEffects::default();
        let has_notch = self.has_hardware_notch();

        match target {
            HitTarget::JumpSession(session_id) => {
                if let Some(session) = self
                    .snapshot
                    .sessions
                    .iter()
                    .find(|s| s.id == session_id)
                    .cloned()
                {
                    effects.merge(self.trigger_jump(&session, now));
                } else {
                    effects.focus_antigravity = true;
                }
            }
            HitTarget::DismissSession(session_id) => {
                if let Some(session) = self
                    .snapshot
                    .sessions
                    .iter()
                    .find(|s| s.id == session_id)
                    .cloned()
                {
                    dismiss_session(&mut self.snapshot.settings, &session, Utc::now());
                    self.snapshot.sessions.retain(|s| s.id != session_id);
                    self.prev_clearable_count = self.snapshot.clearable_count();
                    effects.dismiss_session = Some(session_id);
                    effects.persist_settings = Some(self.snapshot.settings.clone());
                    self.dirty = true;
                    effects.needs_present = true;
                }
            }
            HitTarget::ClearCompleted => {
                effects.merge(self.perform_clear_completed());
            }
            HitTarget::CycleStyle => {
                let next_style = self.snapshot.settings.resolved_style_mode().next_style();
                self.snapshot.settings.style_mode = Some(next_style.as_str().to_string());
                effects.merge(self.finalize_settings_mutation(now));
            }
            HitTarget::CycleTheme => {
                let next_theme = self.snapshot.settings.resolved_theme().next_theme();
                self.snapshot.settings.theme = Some(next_theme.as_str().to_string());
                effects.merge(self.finalize_settings_mutation(now));
            }
            HitTarget::CycleCollapsed => {
                let next_cs = self
                    .snapshot
                    .settings
                    .resolved_collapsed_style_for(has_notch)
                    .next_style();
                self.snapshot.settings.collapsed_style = Some(next_cs.as_str().to_string());
                effects.merge(self.finalize_settings_mutation(now));
            }
            HitTarget::TogglePin => {
                effects.merge(self.execute_menu_command(MenuCommand::TogglePinned, now));
            }
            HitTarget::HideHud => {
                self.snapshot.settings.visible = false;
                let mut fx = self.finalize_settings_mutation(now);
                fx.visibility_changed = true;
                effects.merge(fx);
            }
            HitTarget::TapCollapsed => {
                if let Some(primary) = self.snapshot.primary_session().cloned() {
                    effects.merge(self.trigger_jump(&primary, now));
                } else {
                    effects.focus_antigravity = true;
                }
            }
            HitTarget::DragRegion => {}
        }

        effects
    }

    fn trigger_jump(&mut self, session: &SessionSnapshot, now: Instant) -> ControllerEffects {
        self.bridge.jump_to_session_async(session);

        self.jumping_session_id = Some(session.id.clone());
        self.jumping_expires_at = Some(now + JUMP_INDICATOR_DURATION);

        if !self.snapshot.settings.pinned_expanded && self.morph.is_hovered {
            self.collapse_after_jump_at = Some(now + COLLAPSE_AFTER_JUMP_DELAY);
        }

        self.dirty = true;
        ControllerEffects {
            needs_present: true,
            timer_changed: true,
            focus_antigravity: true,
            ..ControllerEffects::default()
        }
    }

    fn perform_clear_completed(&mut self) -> ControllerEffects {
        clear_completed_sessions(
            &mut self.snapshot.settings,
            &self.snapshot.sessions,
            Utc::now(),
        );
        self.snapshot.sessions.retain(|s| s.phase.is_active());
        self.prev_clearable_count = 0;
        self.dirty = true;
        ControllerEffects {
            needs_present: true,
            clear_completed: true,
            persist_settings: Some(self.snapshot.settings.clone()),
            ..ControllerEffects::default()
        }
    }

    fn finalize_settings_mutation(&mut self, now: Instant) -> ControllerEffects {
        let has_notch = self.has_hardware_notch();
        let was_spring = self.morph.is_spring_in_motion();
        let was_timer = self.morph.next_timer_deadline();
        let was_active = self.snapshot.active_count() > 0;
        self.snapshot.settings.normalize(has_notch);
        self.morph.set_pinned(
            self.snapshot.settings.pinned_expanded,
            &self.snapshot.settings,
            has_notch,
        );
        self.sync_animation_clock(was_spring, was_active, now);
        let timer_changed = was_spring != self.morph.is_spring_in_motion()
            || was_timer != self.morph.next_timer_deadline()
            || was_active != (self.snapshot.active_count() > 0);
        let moved = if !self.is_dragging() {
            self.recompute_placement()
        } else {
            false
        };
        self.dirty = true;
        ControllerEffects {
            needs_present: true,
            window_moved: moved,
            menu_changed: true,
            timer_changed,
            persist_settings: Some(self.snapshot.settings.clone()),
            ..ControllerEffects::default()
        }
    }

    /// Executes any command triggered from the right-click context menu or system tray menu.
    pub fn execute_menu_command(&mut self, cmd: MenuCommand, now: Instant) -> ControllerEffects {
        match cmd {
            MenuCommand::ToggleVisible => {
                self.snapshot.settings.visible = !self.snapshot.settings.visible;
                let mut fx = self.finalize_settings_mutation(now);
                fx.visibility_changed = true;
                fx
            }
            MenuCommand::TogglePinned => {
                self.snapshot.settings.pinned_expanded = !self.snapshot.settings.pinned_expanded;
                self.finalize_settings_mutation(now)
            }
            MenuCommand::ToggleSound => {
                self.snapshot.settings.sound_enabled = !self.snapshot.settings.sound_enabled;
                self.finalize_settings_mutation(now)
            }
            MenuCommand::ToggleAutoDim => {
                self.snapshot.settings.auto_dim_idle = !self.snapshot.settings.auto_dim_idle;
                self.finalize_settings_mutation(now)
            }
            MenuCommand::SelectStyleMode(style) => {
                self.snapshot.settings.style_mode = Some(style.as_str().to_string());
                self.finalize_settings_mutation(now)
            }
            MenuCommand::SelectTheme(theme) => {
                self.snapshot.settings.theme = Some(theme.as_str().to_string());
                self.finalize_settings_mutation(now)
            }
            MenuCommand::SelectCollapsedStyle(cs) => {
                self.snapshot.settings.collapsed_style = Some(cs.as_str().to_string());
                self.finalize_settings_mutation(now)
            }
            MenuCommand::SelectHoverMorph(morph) => {
                self.snapshot.settings.hover_morph = Some(morph.as_str().to_string());
                self.finalize_settings_mutation(now)
            }
            MenuCommand::SelectHoverDelayMs(ms) => {
                self.snapshot.settings.hover_delay = Some(f64::from(ms) / 1000.0);
                self.finalize_settings_mutation(now)
            }
            MenuCommand::SelectPositionPreset(preset) => {
                self.snapshot.settings.position_preset = preset.as_str().to_string();
                clear_custom_anchors(&mut self.snapshot.settings);
                self.finalize_settings_mutation(now)
            }
            MenuCommand::SelectOpacityPct(pct) => {
                self.snapshot.settings.opacity = f64::from(pct) / 100.0;
                self.finalize_settings_mutation(now)
            }
            MenuCommand::ClearCompleted => self.perform_clear_completed(),
            MenuCommand::FocusAntigravity => ControllerEffects {
                focus_antigravity: true,
                ..ControllerEffects::default()
            },
            MenuCommand::Quit => {
                self.should_quit = true;
                ControllerEffects {
                    quit: true,
                    ..ControllerEffects::default()
                }
            }
        }
    }

    /// Advances springs, expires timed state (flash banner, jump badge, collapse-after-jump),
    /// and marks dirty when active animations or idle-dim transitions occur.
    pub fn tick(&mut self, now: Instant, utc_now: DateTime<Utc>) -> ControllerEffects {
        let mut effects = ControllerEffects::default();
        let dt = now
            .saturating_duration_since(self.last_step_at)
            .as_secs_f64();
        self.last_step_at = now;

        let schedule_before = self.build_schedule_input(now, utc_now);
        let periodic_due = self.snapshot.settings.visible
            && self.snapshot.active_count() > 0
            && FrameScheduler::periodic_interval(&schedule_before)
                .is_some_and(|interval| now >= self.last_anim_frame_at + interval);

        if let Some(expires) = self.flash_banner_expires_at {
            if now >= expires {
                self.flash_banner = None;
                self.flash_banner_expires_at = None;
                self.dirty = true;
            }
        }

        if let Some(expires) = self.jumping_expires_at {
            if now >= expires {
                self.jumping_session_id = None;
                self.jumping_expires_at = None;
                self.dirty = true;
            }
        }

        if let Some(collapse_at) = self.collapse_after_jump_at {
            if now >= collapse_at {
                self.collapse_after_jump_at = None;
                self.morph.collapse_after_jump(&self.snapshot.settings);
                self.dirty = true;
            }
        }

        let spring_changed = self.morph.step(now, dt, &self.snapshot.settings);
        if spring_changed {
            self.dirty = true;
        }

        if self.morph.is_fully_collapsed() {
            let since = *self.collapsed_since.get_or_insert(now);
            if self.renderer.has_morph_cache() && now >= since + MORPH_CACHE_IDLE_TTL {
                self.renderer.clear_morph_cache();
            }
        } else {
            self.collapsed_since = None;
        }

        let idle_dim = is_all_idle_for_long(
            &self.snapshot.settings,
            self.snapshot.primary_session(),
            utc_now,
            self.flash_banner.is_some(),
            self.morph.is_expanded(),
        );
        if idle_dim != self.last_idle_dim_state {
            self.last_idle_dim_state = idle_dim;
            self.dirty = true;
        }

        if periodic_due {
            self.dirty = true;
        }

        if spring_changed || periodic_due {
            self.last_anim_frame_at = now;
        }

        if self.dirty {
            effects.needs_present = true;
        }
        effects
    }

    fn sync_animation_clock(&mut self, was_spring: bool, was_active: bool, now: Instant) {
        if !was_spring && self.morph.is_spring_in_motion() {
            self.last_step_at = now;
            self.last_anim_frame_at = now;
        }
        if !was_active && self.snapshot.active_count() > 0 {
            self.last_anim_frame_at = now;
        }
    }

    fn build_schedule_input(&self, now: Instant, utc_now: DateTime<Utc>) -> FrameScheduleInput {
        let has_notch = self.has_hardware_notch();
        let collapsed_style = self
            .snapshot
            .settings
            .resolved_collapsed_style_for(has_notch);
        let style_mode = self.snapshot.settings.resolved_style_mode();
        let is_expanded = self.morph.is_expanded();
        let active_count = self.snapshot.active_count();
        let waiting_count = self.snapshot.waiting_count();

        let cpu_static_active = !is_expanded
            && !self.morph.is_spring_in_motion()
            && collapsed_style == HudCollapsedStyle::E05
            && (waiting_count > 0 || self.gpu_star_offload);
        let timer_only_active = !is_expanded
            && (matches!(
                collapsed_style,
                HudCollapsedStyle::E06 | HudCollapsedStyle::Capsule
            ) || (collapsed_style == HudCollapsedStyle::E01
                && (waiting_count > 0 || self.gpu_star_offload)));

        let mut next_state_timer = [
            self.morph.next_timer_deadline(),
            self.jumping_expires_at,
            self.collapse_after_jump_at,
        ]
        .into_iter()
        .flatten()
        .min();

        if self.morph.is_fully_collapsed() && self.renderer.has_morph_cache() {
            let evict_at = self.collapsed_since.unwrap_or(now) + MORPH_CACHE_IDLE_TTL;
            next_state_timer = Some(match next_state_timer {
                Some(cur) => cur.min(evict_at),
                None => evict_at,
            });
        }

        // Schedule a single one-shot wake if auto-dim will kick in after 180s of idle
        if self.snapshot.settings.visible
            && self.snapshot.settings.auto_dim_idle
            && !is_expanded
            && active_count == 0
            && self.flash_banner.is_none()
        {
            if let Some(primary) = self.snapshot.primary_session() {
                if !primary.phase.is_active() {
                    let elapsed = (utc_now - primary.updated_at).num_milliseconds() as f64 / 1000.0;
                    if elapsed <= IDLE_DIM_THRESHOLD_SECS {
                        let remain = (IDLE_DIM_THRESHOLD_SECS - elapsed).max(0.05) + 0.1;
                        let dim_at = now + Duration::from_secs_f64(remain);
                        next_state_timer = Some(match next_state_timer {
                            Some(cur) => cur.min(dim_at),
                            None => dim_at,
                        });
                    }
                }
            }
        }

        FrameScheduleInput {
            visible: self.snapshot.settings.visible,
            active_count,
            timer_only_active,
            cpu_static_active,
            is_expanded,
            style_mode,
            collapsed_style,
            spring_in_motion: self.morph.is_spring_in_motion(),
            has_flash_banner: self.flash_banner.is_some(),
            flash_banner_expires_at: self.flash_banner_expires_at,
            next_state_timer,
        }
    }

    /// Computes the exact next wake-up deadline via `FrameScheduler::next_frame_deadline_anchored`.
    /// Returns `None` (**0 fps idle**) when hidden or completely idle with settled springs.
    pub fn next_frame_deadline(&self, now: Instant, utc_now: DateTime<Utc>) -> Option<Instant> {
        let input = self.build_schedule_input(now, utc_now);
        FrameScheduler::next_frame_deadline_anchored(now, self.last_anim_frame_at, &input)
    }

    /// Re-renders the HUD frame only when dirty (or no frame exists yet), returning the frame.
    pub fn render_if_needed(
        &mut self,
        now: Instant,
        utc_now: DateTime<Utc>,
    ) -> Option<&RenderFrame> {
        if !self.dirty && self.last_frame.is_some() {
            return None;
        }
        let anim_time_secs = now.saturating_duration_since(self.started_at).as_secs_f64();
        let pulse_tick = ((anim_time_secs * 2.0) as u64).is_multiple_of(2);
        let idle_dim = is_all_idle_for_long(
            &self.snapshot.settings,
            self.snapshot.primary_session(),
            utc_now,
            self.flash_banner.is_some(),
            self.morph.is_expanded(),
        );
        self.last_idle_dim_state = idle_dim;

        if self.morph.is_fully_collapsed() {
            self.collapsed_since.get_or_insert(now);
        } else {
            self.collapsed_since = None;
        }

        let input = RenderInput {
            snapshot: &self.snapshot,
            display: self.active_display(),
            now: utc_now,
            anim_time_secs,
            pulse_tick,
            width_progress: self.morph.width_progress(),
            height_progress: self.morph.height_progress(),
            done_pop_scale: self.morph.done_pop_scale(),
            is_hover_arming: self.morph.is_hover_arming,
            is_expanded: self.morph.is_expanded(),
            flash_banner: self.flash_banner.as_ref(),
            jumping_session_id: self.jumping_session_id.as_deref(),
            hovered_target: self.hovered_target.as_ref(),
            is_all_idle_for_long: idle_dim,
            offload_collapsed_active_star: self.gpu_star_offload,
        };

        let frame = self.renderer.render(&input);
        self.last_frame = Some(frame);
        self.dirty = false;
        self.last_frame.as_ref()
    }

    fn recompute_placement(&mut self) -> bool {
        let placement: CanvasPlacement = compute_canvas_origin(
            &self.snapshot.settings,
            &self.displays,
            self.current_display_idx,
        );
        let next_origin = (placement.origin_x, placement.origin_y);
        let changed = next_origin != self.canvas_origin
            || placement.display_index != self.current_display_idx
            || placement.elevate_for_notch != self.elevate_for_notch;
        self.canvas_origin = next_origin;
        self.current_display_idx = placement.display_index;
        self.elevate_for_notch = placement.elevate_for_notch;
        changed
    }
}

#[cfg(test)]
mod tests {
    use hud_core::{EngineAlert, HudStyleMode, HudTheme, SessionPhase};
    use hud_render::sample_gallery_snapshot;
    use tempfile::TempDir;

    use super::*;
    use crate::menu::PositionPreset;

    fn make_test_controller(tmp: &TempDir) -> (HudController, Instant, DateTime<Utc>) {
        let paths = HudPaths::from_dirs(tmp.path().join("app"), tmp.path().join("plugin"));
        let utc_now = DateTime::from_timestamp(1_766_700_000, 0).unwrap();
        let now = Instant::now();
        let mut snap = sample_gallery_snapshot(utc_now);
        snap.settings.collapsed_style = Some("e01".to_string());
        snap.settings.pinned_expanded = true;
        let ctrl = HudController::new(&paths, snap, vec![DisplayMetrics::default()], now);
        (ctrl, now, utc_now)
    }

    #[test]
    fn hit_map_dispatch_covers_buttons_jump_dismiss_clear_and_drag_threshold() {
        let tmp = TempDir::new().unwrap();
        let (mut ctrl, now, utc_now) = make_test_controller(&tmp);

        // Render expanded frame so HitMap is populated
        let frame = ctrl.render_if_needed(now, utc_now).expect("initial render");
        assert!(frame.expanded_rendered);
        let origin = ctrl.canvas_origin();

        let center_of = |target: &HitTarget, c: &HudController| -> (f32, f32) {
            let f = c.last_frame().unwrap();
            let reg = f
                .hit_map
                .regions
                .iter()
                .find(|r| &r.target == target)
                .unwrap_or_else(|| panic!("missing target {target:?}"));
            (origin.0 + reg.rect.mid_x(), origin.1 + reg.rect.mid_y())
        };

        // 1. CycleTheme click (while in Classic mode where theme swatch is shown)
        let (tx, ty) = center_of(&HitTarget::CycleTheme, &ctrl);
        ctrl.on_pointer_down(tx, ty);
        let theme_fx = ctrl.on_pointer_up(tx, ty, now);
        assert_eq!(ctrl.settings().resolved_theme(), HudTheme::Bamboo);
        assert!(theme_fx.persist_settings.is_some());
        assert!(theme_fx.menu_changed);

        // 2. CycleStyle click (Classic -> Aurora)
        ctrl.render_if_needed(now, utc_now);
        let (sx, sy) = center_of(&HitTarget::CycleStyle, &ctrl);
        ctrl.on_pointer_down(sx, sy);
        let fx = ctrl.on_pointer_up(sx, sy, now);
        assert_eq!(ctrl.settings().resolved_style_mode(), HudStyleMode::Aurora);
        assert!(fx.persist_settings.is_some());
        assert!(fx.menu_changed);

        // 3. Drag > 4.5px moves window and MUST NOT fire click action on release
        let style_before = ctrl.settings().resolved_style_mode();
        ctrl.render_if_needed(now, utc_now);
        let (dx0, dy0) = center_of(&HitTarget::CycleStyle, &ctrl);
        ctrl.on_pointer_down(dx0, dy0);
        let move_fx = ctrl.on_pointer_move(dx0 - 20.0, dy0 + 18.0, now);
        assert!(ctrl.is_dragging());
        assert!(move_fx.window_moved);
        let up_fx = ctrl.on_pointer_up(dx0 - 20.0, dy0 + 18.0, now);
        assert!(!ctrl.is_dragging());
        assert_eq!(ctrl.settings().resolved_style_mode(), style_before);
        assert_eq!(ctrl.settings().position_preset, "custom");
        assert!(up_fx.persist_settings.is_some());

        // 4. JumpSession triggers focus + jumping_session_id (cleared after 0.9s)
        ctrl.render_if_needed(now, utc_now);
        let origin2 = ctrl.canvas_origin();
        let jump_reg = ctrl
            .last_frame()
            .unwrap()
            .hit_map
            .regions
            .iter()
            .find(|r| r.target == HitTarget::JumpSession("conv-active-rust".to_string()))
            .unwrap()
            .rect;
        let (jx, jy) = (origin2.0 + jump_reg.mid_x(), origin2.1 + jump_reg.mid_y());
        ctrl.on_pointer_down(jx, jy);
        let jump_fx = ctrl.on_pointer_up(jx, jy, now);
        assert!(jump_fx.focus_antigravity);
        assert_eq!(ctrl.jumping_session_id(), Some("conv-active-rust"));
        ctrl.tick(now + Duration::from_millis(950), utc_now);
        assert_eq!(ctrl.jumping_session_id(), None);

        // 5. DismissSession removes finished session
        let dismiss_reg = ctrl
            .last_frame()
            .unwrap()
            .hit_map
            .regions
            .iter()
            .find(|r| r.target == HitTarget::DismissSession("conv-done-core".to_string()))
            .unwrap()
            .rect;
        let (rx, ry) = (
            origin2.0 + dismiss_reg.mid_x(),
            origin2.1 + dismiss_reg.mid_y(),
        );
        ctrl.on_pointer_down(rx, ry);
        let dis_fx = ctrl.on_pointer_up(rx, ry, now);
        assert_eq!(dis_fx.dismiss_session.as_deref(), Some("conv-done-core"));
        assert!(!ctrl
            .snapshot()
            .sessions
            .iter()
            .any(|s| s.id == "conv-done-core"));

        // 6. ClearCompleted removes remaining finished sessions
        let clr_fx = ctrl.execute_menu_command(MenuCommand::ClearCompleted, now);
        assert!(clr_fx.clear_completed);
        assert!(ctrl.snapshot().sessions.iter().all(|s| s.phase.is_active()));
    }

    #[test]
    fn flash_banner_auto_clears_at_4_8s_and_sound_debounces_2s() {
        let tmp = TempDir::new().unwrap();
        let (mut ctrl, t0, utc_now) = make_test_controller(&tmp);

        let mut snap1 = ctrl.snapshot().clone();
        snap1.alerts = vec![EngineAlert {
            session_id: "s1".into(),
            banner: FlashBanner::Completed("Task A".into()),
            sound: AlertSound::Completed,
        }];
        let fx1 = ctrl.apply_engine_snapshot(snap1.clone(), t0);
        assert_eq!(fx1.sound_to_play, Some(AlertSound::Completed));
        assert!(ctrl.flash_banner().is_some());

        // Second alert 1.0s later -> banner updates, sound is debounced!
        let mut snap2 = snap1.clone();
        snap2.alerts = vec![EngineAlert {
            session_id: "s2".into(),
            banner: FlashBanner::Waiting("Task B".into()),
            sound: AlertSound::Waiting,
        }];
        let fx2 = ctrl.apply_engine_snapshot(snap2.clone(), t0 + Duration::from_secs(1));
        assert_eq!(fx2.sound_to_play, None);
        assert_eq!(
            ctrl.flash_banner(),
            Some(&FlashBanner::Waiting("Task B".into()))
        );

        // Third alert 2.5s after first -> sound fires again!
        let fx3 = ctrl.apply_engine_snapshot(snap2, t0 + Duration::from_millis(2500));
        assert_eq!(fx3.sound_to_play, Some(AlertSound::Waiting));

        // Still present at +4.7s, cleared at +4.9s
        ctrl.tick(t0 + Duration::from_millis(2500 + 4700), utc_now);
        assert!(ctrl.flash_banner().is_some());
        ctrl.tick(t0 + Duration::from_millis(2500 + 4900), utc_now);
        assert!(ctrl.flash_banner().is_none());
    }

    #[test]
    fn menu_commands_and_zero_fps_idle_schedule() {
        let tmp = TempDir::new().unwrap();
        let (mut ctrl, now, utc_now) = make_test_controller(&tmp);

        // Clear all sessions and unpin -> completely idle!
        let mut idle_snap = ctrl.snapshot().clone();
        idle_snap.sessions.clear();
        idle_snap.settings.pinned_expanded = false;
        ctrl.apply_engine_snapshot(idle_snap, now);

        // Settle collapse spring
        let mut t = now;
        for _ in 0..180 {
            t += Duration::from_millis(16);
            ctrl.tick(t, utc_now);
        }
        assert_eq!(
            ctrl.next_frame_deadline(t, utc_now),
            None,
            "idle collapsed HUD must schedule 0 fps (None)"
        );

        // Menu commands update settings properly
        ctrl.execute_menu_command(
            MenuCommand::SelectPositionPreset(PositionPreset::BottomRight),
            t,
        );
        assert_eq!(ctrl.settings().position_preset, "bottom_right");
        assert!(ctrl.settings().custom_anchor_x.is_none());

        ctrl.execute_menu_command(MenuCommand::SelectOpacityPct(55), t);
        assert!((ctrl.settings().clamped_opacity() - 0.55).abs() < 1e-6);

        let vis_fx = ctrl.execute_menu_command(MenuCommand::ToggleVisible, t);
        assert!(vis_fx.visibility_changed);
        assert!(!ctrl.is_visible());

        // Hidden HUD must return None even with active sessions
        let mut active_snap = ctrl.snapshot().clone();
        active_snap.sessions = sample_gallery_snapshot(utc_now)
            .sessions
            .into_iter()
            .filter(|s| s.phase == SessionPhase::RunningTool)
            .collect();
        ctrl.apply_engine_snapshot(active_snap, t);
        assert_eq!(ctrl.next_frame_deadline(t, utc_now), None);

        let quit_fx = ctrl.execute_menu_command(MenuCommand::Quit, t);
        assert!(quit_fx.quit);
        assert!(ctrl.should_quit());
    }

    #[test]
    fn pointer_motion_does_not_starve_deadline_or_teleport_after_idle() {
        let tmp = TempDir::new().unwrap();
        let (mut ctrl, t0, utc_now) = make_test_controller(&tmp);

        // Start collapsed and completely idle
        let mut snap = ctrl.snapshot().clone();
        snap.sessions.clear();
        snap.settings.pinned_expanded = false;
        ctrl.apply_engine_snapshot(snap, t0);

        let mut t = t0;
        for _ in 0..180 {
            t += Duration::from_millis(16);
            ctrl.tick(t, utc_now);
        }
        ctrl.render_if_needed(t, utc_now);
        assert_eq!(ctrl.next_frame_deadline(t, utc_now), None);

        // Sit completely idle for 5 seconds, then hover into the collapsed beacon
        let hover_t = t + Duration::from_secs(5);
        let origin = ctrl.canvas_origin();
        let active = ctrl.last_frame().unwrap().active_rect;
        let (hx, hy) = (origin.0 + active.mid_x(), origin.1 + active.mid_y());

        let enter_fx = ctrl.on_pointer_move(hx, hy, hover_t);
        assert!(enter_fx.timer_changed);
        let deadline_0 = ctrl
            .next_frame_deadline(hover_t, utc_now)
            .expect("hover arming must schedule frame");

        // Moving pointer repeatedly within the beacon MUST NOT push the deadline forward
        let move_t1 = hover_t + Duration::from_millis(4);
        ctrl.on_pointer_move(hx + 2.0, hy + 1.0, move_t1);
        let move_t2 = hover_t + Duration::from_millis(8);
        ctrl.on_pointer_move(hx - 1.0, hy + 2.0, move_t2);
        assert_eq!(
            ctrl.next_frame_deadline(move_t2, utc_now),
            Some(deadline_0),
            "pointer moves must not push spring deadline forward"
        );

        // First tick 16ms after hover must integrate ~16ms (smooth), NOT a 250ms idle teleport!
        let tick_t = hover_t + Duration::from_millis(16);
        ctrl.tick(tick_t, utc_now);
        assert!(
            ctrl.morph.width_progress() > 0.0 && ctrl.morph.width_progress() < 0.12,
            "expected smooth first step after 5s idle, got width_progress={}",
            ctrl.morph.width_progress()
        );
    }

    #[test]
    fn early_tick_with_active_session_does_not_force_redraw() {
        let tmp = TempDir::new().unwrap();
        let (mut ctrl, t0, utc_now) = make_test_controller(&tmp);

        // Unpin so springs settle cleanly, keep 1 active session
        let mut snap = ctrl.snapshot().clone();
        snap.settings.pinned_expanded = false;
        snap.settings.collapsed_style = Some("e01".to_string());
        snap.sessions
            .retain(|s| s.phase == SessionPhase::RunningTool);
        ctrl.apply_engine_snapshot(snap, t0);

        let mut t = t0;
        for _ in 0..180 {
            t += Duration::from_millis(16);
            ctrl.tick(t, utc_now);
        }
        // Perform the active render at `t`
        ctrl.render_if_needed(t, utc_now);
        assert!(!ctrl.morph.is_spring_in_motion());

        // Calling tick 1ms later (well before 15fps interval) MUST NOT set needs_present
        let early_fx = ctrl.tick(t + Duration::from_millis(1), utc_now);
        assert!(
            !early_fx.needs_present,
            "early tick while active_count > 0 must not repaint before interval elapses"
        );

        // Calling tick after 15fps interval (~70ms) MUST trigger repaint
        let due_fx = ctrl.tick(t + Duration::from_millis(70), utc_now);
        assert!(due_fx.needs_present);
    }

    #[test]
    fn gpu_star_offload_parks_e05_at_zero_fps_and_evicts_morph_cache_after_ttl() {
        let tmp = TempDir::new().unwrap();
        let (mut ctrl, t0, utc_now) = make_test_controller(&tmp);
        ctrl.set_gpu_star_offload(true);

        // Configure collapsed E05 with active non-waiting session
        let mut snap = ctrl.snapshot().clone();
        snap.settings.pinned_expanded = false;
        snap.settings.collapsed_style = Some("e05".to_string());
        snap.sessions
            .retain(|s| s.phase == SessionPhase::RunningTool);
        ctrl.apply_engine_snapshot(snap, t0);

        // Drive mid-morph so morph cache is populated
        let mut t = t0;
        for _ in 0..4 {
            t += Duration::from_millis(16);
            ctrl.tick(t, utc_now);
            ctrl.render_if_needed(t, utc_now);
        }
        assert!(ctrl.renderer.has_morph_cache());

        // Settle collapse fully
        for _ in 0..180 {
            t += Duration::from_millis(16);
            ctrl.tick(t, utc_now);
        }
        ctrl.render_if_needed(t, utc_now);
        assert!(ctrl.morph.is_fully_collapsed());
        assert!(ctrl.last_frame().unwrap().gpu_star_overlay.is_some());

        // Before TTL expires: only the single cache-eviction deadline is scheduled
        let evict_deadline = ctrl
            .next_frame_deadline(t, utc_now)
            .expect("expected single morph cache TTL wake");
        assert!(evict_deadline > t + Duration::from_secs(5));

        // After 10s TTL: cache is cleared and scheduler parks at 0 fps (None)
        let after_ttl = t + MORPH_CACHE_IDLE_TTL + Duration::from_millis(50);
        ctrl.tick(after_ttl, utc_now);
        assert!(!ctrl.renderer.has_morph_cache());
        assert_eq!(ctrl.next_frame_deadline(after_ttl, utc_now), None);
    }
}
