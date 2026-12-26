//! Dual-axis harmonic spring integrator (`m1`–`m4`, hover arming, dwell, exit grace,
//! done-pop bounce) and event-driven 0-fps idle `FrameScheduler`.

use std::f64::consts::PI;
use std::time::{Duration, Instant};

use hud_core::{HudCollapsedStyle, HudHoverMorph, HudSettings, HudStyleMode};

const SETTLE_POS_EPS: f64 = 0.001;
const SETTLE_VEL_EPS: f64 = 0.001;

/// Exact analytical damped harmonic oscillator matching SwiftUI `Animation.spring(response, dampingFraction)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring1D {
    pub position: f64,
    pub velocity: f64,
    pub target: f64,
    pub response: f64,
    pub damping_fraction: f64,
}

impl Spring1D {
    pub fn settled_at(value: f64) -> Self {
        Self {
            position: value,
            velocity: 0.0,
            target: value,
            response: 0.36,
            damping_fraction: 0.89,
        }
    }

    /// Updates the spring target and tuning parameters without losing current momentum (velocity handoff).
    pub fn retarget(&mut self, target: f64, response: f64, damping_fraction: f64) {
        self.target = target;
        self.response = response.max(0.02);
        self.damping_fraction = damping_fraction.max(0.05);
        if (self.position - self.target).abs() < SETTLE_POS_EPS
            && self.velocity.abs() < SETTLE_VEL_EPS
        {
            self.position = self.target;
            self.velocity = 0.0;
        }
    }

    pub fn snap_to(&mut self, value: f64) {
        self.position = value;
        self.target = value;
        self.velocity = 0.0;
    }

    pub fn is_settled(&self) -> bool {
        (self.position - self.target).abs() < SETTLE_POS_EPS && self.velocity.abs() < SETTLE_VEL_EPS
    }

    /// Advances the harmonic oscillator by `dt_secs` using the exact closed-form analytical solution.
    /// Automatically snaps to `target` with zero velocity once within `0.001` epsilon.
    pub fn step(&mut self, dt_secs: f64) -> bool {
        if self.is_settled() {
            if self.position != self.target || self.velocity != 0.0 {
                self.position = self.target;
                self.velocity = 0.0;
            }
            return false;
        }
        let dt = dt_secs.clamp(0.0, 0.25);
        if dt <= 0.0 {
            return false;
        }

        let omega = 2.0 * PI / self.response.max(0.02);
        let zeta = self.damping_fraction.max(0.05);
        let x0 = self.position - self.target;
        let v0 = self.velocity;

        let (x_next, v_next) = if zeta < 1.0 - 1e-6 {
            let omega_d = omega * (1.0 - zeta * zeta).sqrt();
            let decay = (-zeta * omega * dt).exp();
            let a = x0;
            let b = (v0 + zeta * omega * x0) / omega_d;
            let (sin_wt, cos_wt) = (omega_d * dt).sin_cos();
            let x = decay * (a * cos_wt + b * sin_wt);
            let v = decay
                * ((omega_d * b - zeta * omega * a) * cos_wt
                    - (omega_d * a + zeta * omega * b) * sin_wt);
            (x, v)
        } else if (zeta - 1.0).abs() <= 1e-6 {
            let decay = (-omega * dt).exp();
            let a = x0;
            let b = v0 + omega * x0;
            let x = decay * (a + b * dt);
            let v = decay * (b - omega * (a + b * dt));
            (x, v)
        } else {
            let root = (zeta * zeta - 1.0).sqrt();
            let r1 = -omega * (zeta - root);
            let r2 = -omega * (zeta + root);
            let c1 = (v0 - r2 * x0) / (r1 - r2);
            let c2 = x0 - c1;
            let e1 = (r1 * dt).exp();
            let e2 = (r2 * dt).exp();
            let x = c1 * e1 + c2 * e2;
            let v = c1 * r1 * e1 + c2 * r2 * e2;
            (x, v)
        };

        self.position = self.target + x_next;
        self.velocity = v_next;

        if self.is_settled() {
            self.position = self.target;
            self.velocity = 0.0;
        }
        true
    }
}

/// Complete dual-axis hover morph & done-pop animation controller matching `AgyFloatingHud.swift`.
#[derive(Debug, Clone)]
pub struct HoverMorphState {
    pub width_spring: Spring1D,
    pub height_spring: Spring1D,
    pub done_pop_spring: Spring1D,
    pub is_hovered: bool,
    pub is_hover_arming: bool,
    pub pinned_expanded: bool,
    pub pointer_inside: bool,
    hover_enter_deadline: Option<Instant>,
    hover_exit_deadline: Option<Instant>,
    done_pop_return_deadline: Option<Instant>,
}

impl Default for HoverMorphState {
    fn default() -> Self {
        Self::new(false)
    }
}

impl HoverMorphState {
    pub const EXIT_GRACE: Duration = Duration::from_millis(220);
    pub const DONE_POP_HOLD: Duration = Duration::from_millis(220);

    pub fn new(pinned_expanded: bool) -> Self {
        let initial = if pinned_expanded { 1.0 } else { 0.0 };
        Self {
            width_spring: Spring1D::settled_at(initial),
            height_spring: Spring1D::settled_at(initial),
            done_pop_spring: Spring1D::settled_at(1.0),
            is_hovered: false,
            is_hover_arming: false,
            pinned_expanded,
            pointer_inside: false,
            hover_enter_deadline: None,
            hover_exit_deadline: None,
            done_pop_return_deadline: None,
        }
    }

    pub fn is_expanded(&self) -> bool {
        self.pinned_expanded || self.is_hovered
    }

    pub fn width_progress(&self) -> f32 {
        self.width_spring.position.max(0.0) as f32
    }

    pub fn height_progress(&self) -> f32 {
        self.height_spring.position.max(0.0) as f32
    }

    pub fn done_pop_scale(&self) -> f32 {
        self.done_pop_spring.position.clamp(0.75, 1.35) as f32
    }

    pub fn is_spring_in_motion(&self) -> bool {
        !self.width_spring.is_settled()
            || !self.height_spring.is_settled()
            || !self.done_pop_spring.is_settled()
            || self.done_pop_return_deadline.is_some()
    }

    pub fn is_fully_collapsed(&self) -> bool {
        !self.is_expanded()
            && !self.is_hover_arming
            && self.width_spring.position <= SETTLE_POS_EPS
            && self.height_spring.position <= SETTLE_POS_EPS
    }

    /// Next discrete state transition timer (hover dwell, exit grace, or done-pop return).
    pub fn next_timer_deadline(&self) -> Option<Instant> {
        [
            self.hover_enter_deadline,
            self.hover_exit_deadline,
            self.done_pop_return_deadline,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn peek_targets(collapsed_style: HudCollapsedStyle) -> (f64, f64) {
        match collapsed_style {
            HudCollapsedStyle::E05 => (0.22, 0.032),
            HudCollapsedStyle::Island => (0.24, 0.07),
            _ => (0.22, 0.07),
        }
    }

    /// Computes effective dwell delay for the active hover morph mode.
    /// `M3` enforces at least a 90ms intent guard even if user configured a shorter delay.
    pub fn effective_dwell_duration(settings: &HudSettings) -> Duration {
        let mut secs = settings.resolved_hover_delay();
        if settings.resolved_hover_morph() == HudHoverMorph::M3 {
            secs = secs.max(0.09);
        }
        Duration::from_secs_f64(secs)
    }

    /// Updates pinned state from settings and retargets springs cleanly.
    pub fn set_pinned(&mut self, pinned: bool, settings: &HudSettings, has_hardware_notch: bool) {
        if self.pinned_expanded == pinned {
            return;
        }
        self.pinned_expanded = pinned;
        let morph = settings.resolved_hover_morph();
        if pinned {
            self.hover_enter_deadline = None;
            self.hover_exit_deadline = None;
            self.is_hover_arming = false;
            let (resp, damp) = morph.expand_spring_params();
            self.width_spring.retarget(1.0, resp, damp);
            self.height_spring.retarget(1.0, resp, damp);
        } else if !self.is_hovered {
            let (resp, damp) = morph.collapse_spring_params();
            self.width_spring.retarget(0.0, resp, damp);
            self.height_spring.retarget(0.0, resp, damp);
            let _ = has_hardware_notch;
        }
    }

    /// Handles pointer hover enter/leave matching `HudViewModel.setHovering` in Swift:
    /// - 0ms immediate viscous peek pull on enter (`response: 0.35, damping: 0.82`)
    /// - Configurable dwell delay before full velocity handoff into `m1`–`m4` expand spring
    /// - Smooth retract (`response: 0.30, damping: 0.84`) if cursor brushes past before dwell
    /// - 220ms exit grace when leaving an expanded panel
    pub fn set_hovering(
        &mut self,
        hovering: bool,
        now: Instant,
        settings: &HudSettings,
        has_hardware_notch: bool,
    ) {
        self.pointer_inside = hovering;
        let collapsed_style = settings.resolved_collapsed_style_for(has_hardware_notch);

        if hovering {
            self.hover_exit_deadline = None;
            if self.pinned_expanded || self.is_hovered {
                self.is_hover_arming = false;
                self.is_hovered = true;
                return;
            }
            if self.hover_enter_deadline.is_some() {
                return;
            }
            // Stage 1 (0ms): Immediate viscous liquid pull.
            self.is_hover_arming = true;
            let (peek_w, peek_h) = Self::peek_targets(collapsed_style);
            self.width_spring.retarget(peek_w, 0.35, 0.82);
            self.height_spring.retarget(peek_h, 0.35, 0.82);

            // Stage 2: Schedule velocity handoff at dwell completion.
            let dwell = Self::effective_dwell_duration(settings);
            self.hover_enter_deadline = Some(now + dwell);
        } else {
            self.hover_enter_deadline = None;
            if !self.is_hovered {
                if self.is_hover_arming {
                    self.is_hover_arming = false;
                    self.width_spring.retarget(0.0, 0.30, 0.84);
                    self.height_spring.retarget(0.0, 0.30, 0.84);
                }
                return;
            }
            if self.hover_exit_deadline.is_some() {
                return;
            }
            self.hover_exit_deadline = Some(now + Self::EXIT_GRACE);
        }
    }

    /// Cancels pending hover dwell/exit when the user begins dragging the HUD.
    pub fn cancel_pending_hover_for_drag(&mut self) {
        self.hover_enter_deadline = None;
        self.hover_exit_deadline = None;
        if !self.is_hovered && self.is_hover_arming {
            self.is_hover_arming = false;
            self.width_spring.retarget(0.0, 0.25, 0.88);
            self.height_spring.retarget(0.0, 0.25, 0.88);
        }
    }

    /// Collapses immediately after clicking a session to jump (if unpinned).
    pub fn collapse_after_jump(&mut self, settings: &HudSettings) {
        self.hover_enter_deadline = None;
        self.hover_exit_deadline = None;
        self.is_hover_arming = false;
        if !self.pinned_expanded && self.is_hovered {
            self.is_hovered = false;
            let (resp, damp) = settings.resolved_hover_morph().collapse_spring_params();
            self.width_spring.retarget(0.0, resp, damp);
            self.height_spring.retarget(0.0, resp, damp);
        }
    }

    /// Triggers the celebratory emerald badge bounce when `clearable_count` increments.
    pub fn trigger_done_pop(&mut self, now: Instant) {
        self.done_pop_spring.retarget(1.18, 0.24, 0.52);
        self.done_pop_return_deadline = Some(now + Self::DONE_POP_HOLD);
    }

    /// Processes due timers and integrates all active springs by `dt_secs`.
    /// Returns `true` if any animated state changed.
    pub fn step(&mut self, now: Instant, dt_secs: f64, settings: &HudSettings) -> bool {
        let mut changed = false;
        let morph = settings.resolved_hover_morph();

        if let Some(enter_at) = self.hover_enter_deadline {
            if now >= enter_at {
                self.hover_enter_deadline = None;
                self.is_hover_arming = false;
                self.is_hovered = true;
                let (resp, damp) = morph.expand_spring_params();
                self.width_spring.retarget(1.0, resp, damp);
                self.height_spring.retarget(1.0, resp, damp);
                changed = true;
            }
        }

        if let Some(exit_at) = self.hover_exit_deadline {
            if now >= exit_at {
                self.hover_exit_deadline = None;
                if self.pinned_expanded {
                    self.is_hovered = false;
                } else if self.is_hovered {
                    self.is_hovered = false;
                    let (resp, damp) = morph.collapse_spring_params();
                    self.width_spring.retarget(0.0, resp, damp);
                    self.height_spring.retarget(0.0, resp, damp);
                    changed = true;
                }
            }
        }

        if let Some(return_at) = self.done_pop_return_deadline {
            if now >= return_at {
                self.done_pop_return_deadline = None;
                self.done_pop_spring.retarget(1.0, 0.28, 0.78);
                changed = true;
            }
        }

        if self.width_spring.step(dt_secs) {
            changed = true;
        }
        if self.height_spring.step(dt_secs) {
            changed = true;
        }
        if self.done_pop_spring.step(dt_secs) {
            changed = true;
        }

        changed
    }
}

/// Inputs required by `FrameScheduler` to decide the exact next wake-up instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameScheduleInput {
    pub visible: bool,
    pub active_count: usize,
    /// True when active sessions exist, but all active indicators are static (e.g. only elapsed timer ticks).
    pub timer_only_active: bool,
    /// True when active sessions exist and collapsed indicator animation is offloaded to GPU (0 FPS CPU).
    pub cpu_static_active: bool,
    pub is_expanded: bool,
    pub style_mode: HudStyleMode,
    pub collapsed_style: HudCollapsedStyle,
    pub spring_in_motion: bool,
    pub has_flash_banner: bool,
    pub flash_banner_expires_at: Option<Instant>,
    pub next_state_timer: Option<Instant>,
}

/// Event-driven frame cadence scheduler guaranteeing **0 fps** (`None`) when hidden or idle.
pub struct FrameScheduler;

impl FrameScheduler {
    /// 60 fps interval (only while a spring or bounce is actively in motion).
    pub const INTERVAL_60FPS: Duration = Duration::from_nanos(16_666_667);
    /// 20 fps max interval (expanded Aurora living mesh with active sessions).
    pub const INTERVAL_20FPS: Duration = Duration::from_millis(50);
    /// 15 fps interval (visible animated active indicator).
    pub const INTERVAL_15FPS: Duration = Duration::from_nanos(66_666_667);
    /// 1 fps interval (elapsed timer text tick only).
    pub const INTERVAL_1FPS: Duration = Duration::from_secs(1);

    /// Returns the periodic redraw interval when visible and continuously animating, or `None`.
    pub fn periodic_interval(input: &FrameScheduleInput) -> Option<Duration> {
        if !input.visible {
            return None;
        }
        if input.spring_in_motion {
            return Some(Self::INTERVAL_60FPS);
        }
        if input.active_count > 0 {
            if input.cpu_static_active {
                return None;
            }
            let uses_aurora_mesh = input.is_expanded
                && input.style_mode == HudStyleMode::Aurora
                && !matches!(
                    input.collapsed_style,
                    HudCollapsedStyle::E05 | HudCollapsedStyle::Island
                );

            if uses_aurora_mesh {
                return Some(Self::INTERVAL_20FPS);
            } else if input.timer_only_active {
                return Some(Self::INTERVAL_1FPS);
            } else {
                return Some(Self::INTERVAL_15FPS);
            }
        }
        None
    }

    /// Computes the earliest deadline at which the HUD needs to render a new frame.
    /// Returns `None` (0 fps — UI thread fully parked) when hidden or completely idle.
    pub fn next_frame_deadline(now: Instant, input: &FrameScheduleInput) -> Option<Instant> {
        Self::next_frame_deadline_anchored(now, now, input)
    }

    /// Computes the earliest wake-up deadline anchored to `last_frame_at` so external input
    /// events (e.g. mouse motion) do not continuously push periodic frame deadlines forward.
    pub fn next_frame_deadline_anchored(
        now: Instant,
        last_frame_at: Instant,
        input: &FrameScheduleInput,
    ) -> Option<Instant> {
        if !input.visible {
            return None;
        }

        let mut earliest: Option<Instant> = None;
        let mut consider = |candidate: Instant| {
            earliest = Some(match earliest {
                Some(cur) => cur.min(candidate),
                None => candidate,
            });
        };

        if let Some(timer) = input.next_state_timer {
            consider(timer.max(now));
        }

        if input.has_flash_banner {
            if let Some(expires) = input.flash_banner_expires_at {
                consider(expires.max(now));
            }
        }

        if let Some(interval) = Self::periodic_interval(input) {
            consider((last_frame_at + interval).max(now));
        }

        earliest
    }
}

/// Utility helper matching `HudLiquidCurves.clamp01` in `AgyFloatingHud.swift`.
#[inline]
pub fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}
