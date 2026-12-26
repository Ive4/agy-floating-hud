use std::collections::HashMap;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Virtual logical canvas dimensions shared across all renderers and OS shells.
pub struct HudCanvasMetrics;

impl HudCanvasMetrics {
    pub const WIDTH: f32 = 500.0;
    pub const HEIGHT: f32 = 600.0;
    pub const H_PAD: f32 = 24.0;
    pub const V_PAD: f32 = 18.0;
}

/// Real-time execution phase of an Antigravity conversation session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Thinking,
    RunningTool,
    Waiting,
    Streaming,
    Completed,
    Error,
    Canceled,
    Idle,
}

impl SessionPhase {
    pub const ALL: &'static [Self] = &[
        Self::Thinking,
        Self::RunningTool,
        Self::Waiting,
        Self::Streaming,
        Self::Completed,
        Self::Error,
        Self::Canceled,
        Self::Idle,
    ];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Thinking => "thinking",
            Self::RunningTool => "running_tool",
            Self::Waiting => "waiting",
            Self::Streaming => "streaming",
            Self::Completed => "completed",
            Self::Error => "error",
            Self::Canceled => "canceled",
            Self::Idle => "idle",
        }
    }

    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim() {
            "thinking" => Some(Self::Thinking),
            "running_tool" => Some(Self::RunningTool),
            "waiting" => Some(Self::Waiting),
            "streaming" => Some(Self::Streaming),
            "completed" => Some(Self::Completed),
            "error" => Some(Self::Error),
            "canceled" => Some(Self::Canceled),
            "idle" => Some(Self::Idle),
            _ => None,
        }
    }

    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Thinking | Self::RunningTool | Self::Waiting | Self::Streaming
        )
    }

    pub const fn badge_text(&self) -> &'static str {
        match self {
            Self::Thinking => "思考中",
            Self::RunningTool => "执行中",
            Self::Waiting => "待确认",
            Self::Streaming => "输出中",
            Self::Completed => "已完成",
            Self::Error => "异常",
            Self::Canceled => "已停止",
            Self::Idle => "待命",
        }
    }

    pub const fn symbol_name(&self) -> &'static str {
        match self {
            Self::Thinking => "sparkles",
            Self::RunningTool => "bolt.horizontal.circle.fill",
            Self::Waiting => "questionmark.bubble.fill",
            Self::Streaming => "text.bubble.fill",
            Self::Completed => "checkmark.circle.fill",
            Self::Error => "exclamationmark.triangle.fill",
            Self::Canceled => "stop.circle.fill",
            Self::Idle => "moon.zzz.fill",
        }
    }
}

impl FromStr for SessionPhase {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_opt(s).ok_or(())
    }
}

/// Progress parsed from a conversation's `task.md` markdown checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskChecklistStats {
    pub done: u32,
    pub in_progress: u32,
    pub total: u32,
    pub percent: u32,
    pub current_item: String,
}

/// Merged real-time snapshot of a single root Antigravity conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub id: String,
    pub short_id: String,
    pub project_id: String,
    pub conversation_title: String,
    pub workspace_name: String,
    pub model_short_name: String,
    pub prompt_title: String,
    pub phase: SessionPhase,
    pub detail_text: String,
    pub step_count: u32,
    pub turn_tool_count: u32,
    pub turn_tool_mix: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_stats: Option<TaskChecklistStats>,
    pub turn_started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

impl SessionSnapshot {
    /// 1 = 思考, 2 = 执行/待确认, 3 = 回复, 4 = 完成
    pub const fn lifecycle_stage(&self) -> u8 {
        match self.phase {
            SessionPhase::Thinking => {
                if self.turn_tool_count > 0 {
                    2
                } else {
                    1
                }
            }
            SessionPhase::RunningTool | SessionPhase::Waiting => 2,
            SessionPhase::Streaming => 3,
            SessionPhase::Completed
            | SessionPhase::Error
            | SessionPhase::Canceled
            | SessionPhase::Idle => 4,
        }
    }

    /// Smooth, monotonic progress fraction (`0.0..=1.0`) combining `task.md` checklist milestones
    /// or asymptotic real-time turn progression (`thinking` -> `tool loop` -> `streaming`).
    pub fn estimated_progress(&self, now: DateTime<Utc>) -> f64 {
        if let Some(ts) = &self.task_stats {
            if ts.total > 0 {
                let active_credit = if self.phase.is_active() && ts.done < ts.total {
                    (f64::from(ts.in_progress.max(1)) * 0.5).clamp(0.42, 0.85)
                } else {
                    0.0
                };
                return ((f64::from(ts.done) + active_credit) / f64::from(ts.total))
                    .clamp(0.08, 1.0);
            }
        }
        if !self.phase.is_active() {
            return if self.phase == SessionPhase::Completed {
                1.0
            } else {
                0.0
            };
        }
        let elapsed = ((now - self.turn_started_at).num_milliseconds() as f64 / 1000.0).max(0.0);
        if self.phase == SessionPhase::Streaming {
            return (0.88 + 0.07 * (1.0 - (-elapsed / 12.0).exp())).min(0.95);
        }
        if self.turn_tool_count == 0 {
            return 0.14 + 0.20 * (1.0 - (-elapsed / 7.5).exp());
        }
        let step_curve = 1.0 - (-f64::from(self.turn_tool_count) / 14.0).exp();
        (0.26 + 0.59 * step_curve).min(0.85)
    }

    /// Primary display title matching Swift `primaryTitle` precedence.
    pub fn primary_title(&self) -> String {
        if !self.conversation_title.is_empty() {
            return self.conversation_title.clone();
        }
        if !self.prompt_title.is_empty() {
            return self.prompt_title.chars().take(24).collect();
        }
        if !self.workspace_name.is_empty() {
            return self.workspace_name.clone();
        }
        format!("会话 {}", self.short_id)
    }

    pub fn display_title(&self) -> String {
        self.primary_title()
    }

    /// Top-right badge: live ticking elapsed timer while active; relative `"刚刚 / Xm 前"` once finished.
    pub fn primary_time_badge(&self, now: DateTime<Utc>) -> String {
        if self.phase.is_active() {
            let secs = (now - self.turn_started_at).num_seconds().max(0);
            return Self::format_elapsed(secs);
        }
        let reference = self.completed_at.unwrap_or(self.updated_at);
        let ago = (now - reference).num_seconds().max(0);
        if ago < 15 {
            return "刚刚".to_string();
        }
        if ago < 60 {
            return format!("{ago}s 前");
        }
        let mins = ago / 60;
        if mins < 60 {
            return format!("{mins}m 前");
        }
        let hrs = mins / 60;
        if hrs < 24 {
            return format!("{hrs}h 前");
        }
        format!("{}d 前", hrs / 24)
    }

    /// Turn elapsed duration for secondary metadata on finished turns.
    pub fn finished_turn_duration_text(&self) -> Option<String> {
        if self.phase.is_active() {
            return None;
        }
        let comp = self.completed_at?;
        if comp < self.turn_started_at {
            return None;
        }
        let secs = (comp - self.turn_started_at).num_seconds();
        if secs <= 0 || secs >= 86_400 {
            return None;
        }
        Some(format!("用时 {}", Self::format_elapsed(secs)))
    }

    pub fn format_elapsed(secs: i64) -> String {
        let secs = secs.max(0);
        if secs < 60 {
            return format!("{secs}s");
        }
        let mins = secs / 60;
        let rem = secs % 60;
        if mins < 60 {
            return format!("{mins}:{rem:02}");
        }
        let hrs = mins / 60;
        format!("{hrs}h{:02}m", mins % 60)
    }
}

/// Expanded card shell visual style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudStyleMode {
    Classic,
    Aurora,
    Frameless,
}

impl HudStyleMode {
    pub const ALL: &'static [Self] = &[Self::Classic, Self::Aurora, Self::Frameless];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Aurora => "aurora",
            Self::Frameless => "frameless",
        }
    }

    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim() {
            "classic" => Some(Self::Classic),
            "aurora" => Some(Self::Aurora),
            "frameless" => Some(Self::Frameless),
            _ => None,
        }
    }

    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::Classic => "经典光学毛玻璃",
            Self::Aurora => "S6 流体极光呼吸",
            Self::Frameless => "S10 去外框悬浮堆叠",
        }
    }

    pub const fn short_label(&self) -> &'static str {
        match self {
            Self::Classic => "经典",
            Self::Aurora => "极光",
            Self::Frameless => "无框",
        }
    }

    pub const fn symbol_name(&self) -> &'static str {
        match self {
            Self::Classic => "square.on.square",
            Self::Aurora => "sparkles",
            Self::Frameless => "rectangle.stack",
        }
    }

    pub const fn next_style(&self) -> Self {
        match self {
            Self::Classic => Self::Aurora,
            Self::Aurora => Self::Frameless,
            Self::Frameless => Self::Classic,
        }
    }
}

impl FromStr for HudStyleMode {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_opt(s).ok_or(())
    }
}

/// All 12 collapsed beacon / Dynamic Island styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudCollapsedStyle {
    E05,
    Island,
    E01,
    E02,
    E03,
    E04,
    E06,
    E07,
    E08,
    E09,
    E10,
    Capsule,
}

impl HudCollapsedStyle {
    pub const ALL: &'static [Self] = &[
        Self::E05,
        Self::Island,
        Self::E01,
        Self::E02,
        Self::E03,
        Self::E04,
        Self::E06,
        Self::E07,
        Self::E08,
        Self::E09,
        Self::E10,
        Self::Capsule,
    ];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::E05 => "e05",
            Self::Island => "island",
            Self::E01 => "e01",
            Self::E02 => "e02",
            Self::E03 => "e03",
            Self::E04 => "e04",
            Self::E06 => "e06",
            Self::E07 => "e07",
            Self::E08 => "e08",
            Self::E09 => "e09",
            Self::E10 => "e10",
            Self::Capsule => "capsule",
        }
    }

    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim() {
            "e05" => Some(Self::E05),
            "island" => Some(Self::Island),
            "e01" => Some(Self::E01),
            "e02" => Some(Self::E02),
            "e03" => Some(Self::E03),
            "e04" => Some(Self::E04),
            "e06" => Some(Self::E06),
            "e07" => Some(Self::E07),
            "e08" => Some(Self::E08),
            "e09" => Some(Self::E09),
            "e10" => Some(Self::E10),
            "capsule" => Some(Self::Capsule),
            _ => None,
        }
    }

    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::E05 => "灵动岛 · 刘海原生融黑",
            Self::Island => "灵动岛 · 悬浮黑曜胶囊",
            Self::E01 => "E01 磁吸双子微舱",
            Self::E02 => "E02 双环复杂方表",
            Self::E03 => "E03 双腔沙漏晶塔",
            Self::E04 => "E04 动静双轨星系",
            Self::E06 => "E06 多槽微刀片架",
            Self::E07 => "E07 双键客制键盘",
            Self::E08 => "E08 内扫外锚声呐",
            Self::E09 => "E09 无框悬浮珠簇",
            Self::E10 => "E10 双色天平光尺",
            Self::Capsule => "经典双行宽胶囊",
        }
    }

    pub const fn short_label(&self) -> &'static str {
        match self {
            Self::E05 => "刘海灵动岛",
            Self::Island => "悬浮灵动岛",
            Self::E01 => "E01 双子",
            Self::E02 => "E02 方表",
            Self::E03 => "E03 沙漏",
            Self::E04 => "E04 星系",
            Self::E06 => "E06 刀片",
            Self::E07 => "E07 双键",
            Self::E08 => "E08 声呐",
            Self::E09 => "E09 珠簇",
            Self::E10 => "E10 光尺",
            Self::Capsule => "宽胶囊",
        }
    }

    pub const fn symbol_name(&self) -> &'static str {
        match self {
            Self::E05 => "menubar.dock.rectangle",
            Self::Island => "capsule.portrait.bottomhalf.filled",
            Self::E01 => "capsule.lefthalf.filled",
            Self::E02 => "applewatch.watchface",
            Self::E03 => "hourglass",
            Self::E04 => "atom",
            Self::E06 => "chart.bar.xaxis",
            Self::E07 => "keyboard",
            Self::E08 => "dot.radiowaves.left.and.right",
            Self::E09 => "circles.hexagongrid",
            Self::E10 => "slider.horizontal.below.rectangle",
            Self::Capsule => "rectangle.roundedtop",
        }
    }

    pub fn next_style(&self) -> Self {
        let idx = Self::ALL
            .iter()
            .position(|candidate| candidate == self)
            .unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    /// Platform-aware default collapsed style when omitted in `settings.json`:
    /// `e05` on hardware-notch macOS, `island` on non-notch macOS / Windows / Linux.
    pub const fn default_for_platform(has_hardware_notch: bool) -> Self {
        if cfg!(target_os = "macos") && has_hardware_notch {
            Self::E05
        } else {
            Self::Island
        }
    }
}

impl FromStr for HudCollapsedStyle {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_opt(s).ok_or(())
    }
}

/// Hover expansion morph physics mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudHoverMorph {
    M1,
    M2,
    M3,
    M4,
}

impl HudHoverMorph {
    pub const ALL: &'static [Self] = &[Self::M1, Self::M2, Self::M3, Self::M4];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::M1 => "m1",
            Self::M2 => "m2",
            Self::M3 => "m3",
            Self::M4 => "m4",
        }
    }

    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim() {
            "m1" => Some(Self::M1),
            "m2" => Some(Self::M2),
            "m3" => Some(Self::M3),
            "m4" => Some(Self::M4),
            _ => None,
        }
    }

    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::M1 => "M1 锚点液态撑开",
            Self::M2 => "M2 信标驻留·抽屉浮现",
            Self::M3 => "M3 90ms防误触·灵动展开",
            Self::M4 => "M4 光学景深聚焦",
        }
    }

    pub const fn short_label(&self) -> &'static str {
        match self {
            Self::M1 => "M1 液态",
            Self::M2 => "M2 驻留",
            Self::M3 => "M3 防误触",
            Self::M4 => "M4 景深",
        }
    }

    pub const fn next_morph(&self) -> Self {
        match self {
            Self::M1 => Self::M2,
            Self::M2 => Self::M3,
            Self::M3 => Self::M4,
            Self::M4 => Self::M1,
        }
    }

    /// SwiftUI spring `(response, damping_fraction)` for expand transition.
    pub const fn expand_spring_params(&self) -> (f64, f64) {
        match self {
            Self::M1 => (0.44, 0.85),
            Self::M2 => (0.40, 0.86),
            Self::M3 => (0.42, 0.85),
            Self::M4 => (0.38, 0.88),
        }
    }

    /// SwiftUI spring `(response, damping_fraction)` for collapse transition.
    pub const fn collapse_spring_params(&self) -> (f64, f64) {
        match self {
            Self::M1 | Self::M2 | Self::M3 => (0.36, 0.89),
            Self::M4 => (0.33, 0.91),
        }
    }
}

impl FromStr for HudHoverMorph {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_opt(s).ok_or(())
    }
}

/// All 5 glass color themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudTheme {
    Smoked,
    Cosmos,
    Bamboo,
    Sapphire,
    Pewter,
}

impl HudTheme {
    pub const ALL: &'static [Self] = &[
        Self::Smoked,
        Self::Cosmos,
        Self::Bamboo,
        Self::Sapphire,
        Self::Pewter,
    ];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Smoked => "smoked",
            Self::Cosmos => "cosmos",
            Self::Bamboo => "bamboo",
            Self::Sapphire => "sapphire",
            Self::Pewter => "pewter",
        }
    }

    /// Parses theme identifiers, automatically migrating legacy `"pine"` -> `HudTheme::Bamboo`.
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim() {
            "smoked" => Some(Self::Smoked),
            "cosmos" => Some(Self::Cosmos),
            "bamboo" | "pine" => Some(Self::Bamboo),
            "sapphire" => Some(Self::Sapphire),
            "pewter" => Some(Self::Pewter),
            _ => None,
        }
    }

    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::Smoked => "3D 液态烟晶",
            Self::Cosmos => "M2 深空星云",
            Self::Bamboo => "M8 岚山竹影",
            Self::Sapphire => "T2 午夜蓝宝石",
            Self::Pewter => "M10 蚀刻雾银",
        }
    }

    pub const fn short_label(&self) -> &'static str {
        match self {
            Self::Smoked => "烟晶",
            Self::Cosmos => "星云",
            Self::Bamboo => "竹影",
            Self::Sapphire => "蓝宝",
            Self::Pewter => "雾银",
        }
    }

    pub const fn next_theme(&self) -> Self {
        match self {
            Self::Smoked => Self::Cosmos,
            Self::Cosmos => Self::Bamboo,
            Self::Bamboo => Self::Sapphire,
            Self::Sapphire => Self::Pewter,
            Self::Pewter => Self::Smoked,
        }
    }

    pub const fn is_light(&self) -> bool {
        matches!(self, Self::Pewter)
    }
}

impl FromStr for HudTheme {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_opt(s).ok_or(())
    }
}

/// Horizontal anchor alignment resolved from `position_preset`, `collapsed_style`, and custom anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HorizontalZone {
    Left,
    Center,
    Right,
}

/// Persistent HUD settings stored at `plugin_data/agy-floating-hud/settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HudSettings {
    pub visible: bool,
    pub pinned_expanded: bool,
    pub sound_enabled: bool,
    pub auto_dim_idle: bool,
    pub opacity: f64,
    pub position_preset: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_top_center_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_top_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_bottom_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_vertical_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_anchor_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_anchor_x: Option<f64>,
    pub max_sessions_shown: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapsed_style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hover_morph: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hover_delay: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleared_completed_before: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dismissed_sessions: Option<HashMap<String, f64>>,
}

impl Default for HudSettings {
    fn default() -> Self {
        Self {
            visible: true,
            pinned_expanded: false,
            sound_enabled: true,
            auto_dim_idle: true,
            opacity: 0.94,
            position_preset: "top_right".to_string(),
            custom_top_center_x: None,
            custom_top_y: None,
            custom_bottom_y: None,
            custom_vertical_mode: None,
            custom_anchor_mode: None,
            custom_anchor_x: None,
            max_sessions_shown: 5,
            style_mode: None,
            theme: None,
            collapsed_style: None,
            hover_morph: None,
            hover_delay: None,
            cleared_completed_before: None,
            dismissed_sessions: None,
        }
    }
}

impl HudSettings {
    pub const MIN_OPACITY: f64 = 0.20;
    pub const MAX_OPACITY: f64 = 1.00;
    pub const MIN_HOVER_DELAY: f64 = 0.05;
    pub const MAX_HOVER_DELAY: f64 = 1.20;
    pub const MIN_SESSIONS_SHOWN: usize = 1;
    pub const MAX_SESSIONS_SHOWN: usize = 8;

    pub fn default_for_platform(has_hardware_notch: bool) -> Self {
        Self {
            collapsed_style: Some(
                HudCollapsedStyle::default_for_platform(has_hardware_notch)
                    .as_str()
                    .to_string(),
            ),
            ..Self::default()
        }
    }

    pub fn resolved_style_mode(&self) -> HudStyleMode {
        self.style_mode
            .as_deref()
            .and_then(HudStyleMode::from_str_opt)
            .unwrap_or(HudStyleMode::Classic)
    }

    pub fn resolved_theme(&self) -> HudTheme {
        self.theme
            .as_deref()
            .and_then(HudTheme::from_str_opt)
            .unwrap_or(HudTheme::Cosmos)
    }

    pub fn resolved_collapsed_style_for(&self, has_hardware_notch: bool) -> HudCollapsedStyle {
        self.collapsed_style
            .as_deref()
            .and_then(HudCollapsedStyle::from_str_opt)
            .unwrap_or_else(|| HudCollapsedStyle::default_for_platform(has_hardware_notch))
    }

    pub fn resolved_collapsed_style(&self) -> HudCollapsedStyle {
        self.resolved_collapsed_style_for(false)
    }

    pub fn resolved_hover_morph(&self) -> HudHoverMorph {
        self.hover_morph
            .as_deref()
            .and_then(HudHoverMorph::from_str_opt)
            .unwrap_or(HudHoverMorph::M1)
    }

    pub fn resolved_hover_delay(&self) -> f64 {
        if let Some(raw) = self.hover_delay {
            if raw.is_finite() {
                return raw.clamp(Self::MIN_HOVER_DELAY, Self::MAX_HOVER_DELAY);
            }
        }
        if self.resolved_hover_morph() == HudHoverMorph::M3 {
            0.28
        } else {
            0.18
        }
    }

    pub fn clamped_opacity(&self) -> f64 {
        if !self.opacity.is_finite() {
            return 0.94;
        }
        self.opacity.clamp(Self::MIN_OPACITY, Self::MAX_OPACITY)
    }

    pub fn clamped_max_sessions(&self) -> usize {
        self.max_sessions_shown
            .clamp(Self::MIN_SESSIONS_SHOWN, Self::MAX_SESSIONS_SHOWN)
    }

    pub fn is_bottom_anchored(&self, has_hardware_notch: bool) -> bool {
        if self.resolved_collapsed_style_for(has_hardware_notch) == HudCollapsedStyle::E05 {
            return false;
        }
        if self.position_preset == "custom" {
            return self.custom_vertical_mode.as_deref() == Some("bottom");
        }
        matches!(
            self.position_preset.as_str(),
            "bottom_right" | "bottom_left"
        )
    }

    pub fn resolved_horizontal_zone(&self, has_hardware_notch: bool) -> HorizontalZone {
        let cs = self.resolved_collapsed_style_for(has_hardware_notch);
        if cs == HudCollapsedStyle::E05 {
            return HorizontalZone::Center;
        }
        if cs == HudCollapsedStyle::Island
            && matches!(self.position_preset.as_str(), "top_right" | "top_center")
        {
            return HorizontalZone::Center;
        }
        match self.position_preset.as_str() {
            "top_center" => HorizontalZone::Center,
            "bottom_left" => HorizontalZone::Left,
            "bottom_right" | "top_right" => HorizontalZone::Right,
            "custom" => match self.custom_anchor_mode.as_deref() {
                Some("left") => HorizontalZone::Left,
                Some("center") => HorizontalZone::Center,
                _ => HorizontalZone::Right,
            },
            _ => HorizontalZone::Right,
        }
    }

    /// Normalizes loaded or mutated settings in place (`pine -> bamboo`, numeric clamps, preset validation).
    pub fn normalize(&mut self, has_hardware_notch: bool) {
        self.opacity = (self.clamped_opacity() * 100.0).round() / 100.0;
        self.max_sessions_shown = self.clamped_max_sessions();

        if !matches!(
            self.position_preset.as_str(),
            "top_right" | "top_center" | "bottom_right" | "bottom_left" | "custom"
        ) {
            self.position_preset = "top_right".to_string();
        }

        if let Some(raw_theme) = self.theme.as_deref() {
            let migrated = HudTheme::from_str_opt(raw_theme).unwrap_or(HudTheme::Cosmos);
            self.theme = Some(migrated.as_str().to_string());
        }
        if let Some(raw_style) = self.style_mode.as_deref() {
            let valid = HudStyleMode::from_str_opt(raw_style).unwrap_or(HudStyleMode::Classic);
            self.style_mode = Some(valid.as_str().to_string());
        }
        match self.collapsed_style.as_deref() {
            Some(raw_cs) => {
                let valid = HudCollapsedStyle::from_str_opt(raw_cs)
                    .unwrap_or_else(|| HudCollapsedStyle::default_for_platform(has_hardware_notch));
                self.collapsed_style = Some(valid.as_str().to_string());
            }
            None => {
                self.collapsed_style = Some(
                    HudCollapsedStyle::default_for_platform(has_hardware_notch)
                        .as_str()
                        .to_string(),
                );
            }
        }
        if let Some(raw_morph) = self.hover_morph.as_deref() {
            let valid = HudHoverMorph::from_str_opt(raw_morph).unwrap_or(HudHoverMorph::M1);
            self.hover_morph = Some(valid.as_str().to_string());
        }
        if let Some(raw_delay) = self.hover_delay {
            if raw_delay.is_finite() {
                let clamped = raw_delay.clamp(Self::MIN_HOVER_DELAY, Self::MAX_HOVER_DELAY);
                self.hover_delay = Some((clamped * 100.0).round() / 100.0);
            } else {
                self.hover_delay = None;
            }
        }
    }
}

/// Transient notification banner displayed inside the HUD for 4.8s on phase transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlashBanner {
    Completed(String),
    Waiting(String),
    Error(String),
}

impl FlashBanner {
    pub fn message(&self) -> String {
        match self {
            Self::Completed(name) => format!("✓ {name} 已完成本轮任务"),
            Self::Waiting(name) => format!("⏳ {name} 正在等待你的确认"),
            Self::Error(name) => format!("⚠ {name} 执行遇到异常"),
        }
    }
}

/// Logical 2D rectangle in display or virtual canvas coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn max_x(&self) -> f32 {
        self.x + self.width
    }

    pub const fn max_y(&self) -> f32 {
        self.y + self.height
    }

    pub const fn mid_x(&self) -> f32 {
        self.x + self.width * 0.5
    }

    pub const fn mid_y(&self) -> f32 {
        self.y + self.height * 0.5
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.max_x() && py >= self.y && py <= self.max_y()
    }

    pub fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: (self.width - 2.0 * dx).max(0.0),
            height: (self.height - 2.0 * dy).max(0.0),
        }
    }

    pub fn union(&self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return *self;
        }
        let min_x = self.x.min(other.x);
        let min_y = self.y.min(other.y);
        let max_x = self.max_x().max(other.max_x());
        let max_y = self.max_y().max(other.max_y());
        Self::new(min_x, min_y, max_x - min_x, max_y - min_y)
    }
}

/// Hardware notch & menu bar metrics for a display (populated on notched macOS, zeroed elsewhere).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NotchScreenMetrics {
    pub has_hardware_notch: bool,
    pub notch_width: f32,
    pub notch_height: f32,
    pub notch_center_x: f32,
    pub menu_bar_height: f32,
    pub screen_frame: RectF,
    pub visible_frame: RectF,
}

impl Default for NotchScreenMetrics {
    fn default() -> Self {
        Self {
            has_hardware_notch: false,
            notch_width: 0.0,
            notch_height: 0.0,
            notch_center_x: 720.0,
            menu_bar_height: 24.0,
            screen_frame: RectF::new(0.0, 0.0, 1440.0, 900.0),
            visible_frame: RectF::new(0.0, 24.0, 1440.0, 876.0),
        }
    }
}

/// Unified per-display geometry and DPI metrics passed from OS shell to layout/renderer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DisplayMetrics {
    pub full_frame: RectF,
    pub work_area: RectF,
    pub scale_factor: f32,
    pub notch: NotchScreenMetrics,
}

impl Default for DisplayMetrics {
    fn default() -> Self {
        let notch = NotchScreenMetrics::default();
        Self {
            full_frame: notch.screen_frame,
            work_area: notch.visible_frame,
            scale_factor: 1.0,
            notch,
        }
    }
}

impl DisplayMetrics {
    pub const fn has_hardware_notch(&self) -> bool {
        self.notch.has_hardware_notch
    }
}

/// Platform-independent alert chime category corresponding to phase transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertSound {
    Completed,
    Waiting,
    Error,
}

/// Phase-transition alert emitted by the engine for banner + sound notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineAlert {
    pub session_id: String,
    pub banner: FlashBanner,
    pub sound: AlertSound,
}

/// Immutable snapshot emitted by the background engine thread to the UI loop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HudEngineSnapshot {
    pub sessions: Vec<SessionSnapshot>,
    pub settings: HudSettings,
    pub alerts: Vec<EngineAlert>,
    pub generated_at: DateTime<Utc>,
}

impl HudEngineSnapshot {
    pub fn primary_session(&self) -> Option<&SessionSnapshot> {
        self.sessions.first()
    }

    pub fn active_count(&self) -> usize {
        self.sessions.iter().filter(|s| s.phase.is_active()).count()
    }

    pub fn waiting_count(&self) -> usize {
        self.sessions
            .iter()
            .filter(|s| s.phase == SessionPhase::Waiting)
            .count()
    }

    pub fn clearable_count(&self) -> usize {
        self.sessions
            .iter()
            .filter(|s| !s.phase.is_active())
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn sample_session(phase: SessionPhase, now: DateTime<Utc>) -> SessionSnapshot {
        SessionSnapshot {
            id: "11111111-2222-3333-4444-555555555555".to_string(),
            short_id: "11111111".to_string(),
            project_id: "proj-1".to_string(),
            conversation_title: String::new(),
            workspace_name: "agy-floating-hud".to_string(),
            model_short_name: "gemini-4".to_string(),
            prompt_title: String::new(),
            phase,
            detail_text: "测试中".to_string(),
            step_count: 5,
            turn_tool_count: 0,
            turn_tool_mix: String::new(),
            task_stats: None,
            turn_started_at: now - Duration::seconds(30),
            updated_at: now - Duration::seconds(5),
            completed_at: if phase.is_active() {
                None
            } else {
                Some(now - Duration::seconds(5))
            },
        }
    }

    #[test]
    fn phase_roundtrip_and_activity() {
        for &phase in SessionPhase::ALL {
            assert_eq!(SessionPhase::from_str_opt(phase.as_str()), Some(phase));
            assert!(!phase.badge_text().is_empty());
            assert!(!phase.symbol_name().is_empty());
        }
        assert!(SessionPhase::Thinking.is_active());
        assert!(SessionPhase::RunningTool.is_active());
        assert!(SessionPhase::Waiting.is_active());
        assert!(SessionPhase::Streaming.is_active());
        assert!(!SessionPhase::Completed.is_active());
        assert!(!SessionPhase::Error.is_active());
        assert!(!SessionPhase::Canceled.is_active());
        assert!(!SessionPhase::Idle.is_active());
    }

    #[test]
    fn session_lifecycle_progress_title_and_badges() {
        let now = DateTime::from_timestamp(1_766_700_000, 0).unwrap();
        let mut s = sample_session(SessionPhase::Thinking, now);
        assert_eq!(s.lifecycle_stage(), 1);
        let p0 = s.estimated_progress(now);
        assert!(p0 > 0.14 && p0 < 0.35);

        s.turn_tool_count = 4;
        assert_eq!(s.lifecycle_stage(), 2);
        let p_tools = s.estimated_progress(now);
        assert!(p_tools > 0.26 && p_tools <= 0.85);

        s.phase = SessionPhase::Streaming;
        assert_eq!(s.lifecycle_stage(), 3);
        let p_stream = s.estimated_progress(now);
        assert!((0.88..=0.95).contains(&p_stream));

        s.task_stats = Some(TaskChecklistStats {
            done: 2,
            in_progress: 1,
            total: 4,
            percent: 50,
            current_item: "Build".to_string(),
        });
        let p_check = s.estimated_progress(now);
        assert!((p_check - 0.625).abs() < 1e-6);

        // Title precedence: conversation_title > prompt_title(24 chars) > workspace_name > 会话 shortId
        s.workspace_name.clear();
        assert_eq!(s.primary_title(), "会话 11111111");
        s.workspace_name = "my-repo".to_string();
        assert_eq!(s.primary_title(), "my-repo");
        s.prompt_title =
            "这是一个超过二十四个中文字符的用户输入标题测试字符串用于验证安全截断".to_string();
        assert_eq!(s.primary_title().chars().count(), 24);
        s.conversation_title = "Sidebar Title".to_string();
        assert_eq!(s.primary_title(), "Sidebar Title");

        // Active elapsed badge
        assert_eq!(s.primary_time_badge(now), "30s");
        assert_eq!(SessionSnapshot::format_elapsed(65), "1:05");
        assert_eq!(SessionSnapshot::format_elapsed(3665), "1h01m");
        assert_eq!(s.finished_turn_duration_text(), None);

        // Completed relative badges + duration
        s.phase = SessionPhase::Completed;
        s.turn_started_at = now - Duration::seconds(95);
        s.completed_at = Some(now - Duration::seconds(10));
        s.updated_at = now - Duration::seconds(10);
        assert_eq!(s.lifecycle_stage(), 4);
        assert_eq!(s.primary_time_badge(now), "刚刚");
        assert_eq!(
            s.finished_turn_duration_text().as_deref(),
            Some("用时 1:25")
        );

        s.completed_at = Some(now - Duration::seconds(45));
        assert_eq!(s.primary_time_badge(now), "45s 前");
        s.completed_at = Some(now - Duration::seconds(600));
        assert_eq!(s.primary_time_badge(now), "10m 前");
        s.completed_at = Some(now - Duration::seconds(7200));
        assert_eq!(s.primary_time_badge(now), "2h 前");
        s.completed_at = Some(now - Duration::seconds(172_800));
        assert_eq!(s.primary_time_badge(now), "2d 前");
    }

    #[test]
    fn style_collapsed_theme_morph_cycles_and_pine_migration() {
        assert_eq!(HudStyleMode::ALL.len(), 3);
        assert_eq!(HudCollapsedStyle::ALL.len(), 12);
        assert_eq!(HudHoverMorph::ALL.len(), 4);
        assert_eq!(HudTheme::ALL.len(), 5);

        let mut cs = HudCollapsedStyle::E05;
        for _ in 0..12 {
            assert_eq!(HudCollapsedStyle::from_str_opt(cs.as_str()), Some(cs));
            cs = cs.next_style();
        }
        assert_eq!(cs, HudCollapsedStyle::E05);

        assert_eq!(HudTheme::from_str_opt("pine"), Some(HudTheme::Bamboo));
        assert!(HudTheme::Pewter.is_light());
        assert!(!HudTheme::Cosmos.is_light());
        assert_eq!(HudHoverMorph::M1.expand_spring_params(), (0.44, 0.85));
        assert_eq!(HudHoverMorph::M4.collapse_spring_params(), (0.33, 0.91));
    }

    #[test]
    fn settings_anchor_and_hover_delay_resolution() {
        let mut s = HudSettings::default();
        assert_eq!(s.resolved_hover_delay(), 0.18);
        s.hover_morph = Some("m3".to_string());
        assert_eq!(s.resolved_hover_delay(), 0.28);

        s.collapsed_style = Some("e05".to_string());
        s.position_preset = "bottom_left".to_string();
        assert!(!s.is_bottom_anchored(true));
        assert_eq!(s.resolved_horizontal_zone(true), HorizontalZone::Center);

        s.collapsed_style = Some("island".to_string());
        assert!(s.is_bottom_anchored(false));
        assert_eq!(s.resolved_horizontal_zone(false), HorizontalZone::Left);

        s.position_preset = "top_right".to_string();
        assert_eq!(s.resolved_horizontal_zone(false), HorizontalZone::Center);

        s.collapsed_style = Some("e01".to_string());
        assert_eq!(s.resolved_horizontal_zone(false), HorizontalZone::Right);
    }

    #[test]
    fn flash_banner_rect_and_snapshot_helpers() {
        assert!(FlashBanner::Completed("Demo".into())
            .message()
            .contains("已完成"));
        assert!(FlashBanner::Waiting("Demo".into())
            .message()
            .contains("等待"));
        assert!(FlashBanner::Error("Demo".into()).message().contains("异常"));

        let a = RectF::new(10.0, 20.0, 100.0, 50.0);
        let b = RectF::new(50.0, 40.0, 100.0, 60.0);
        assert!(a.contains(25.0, 30.0));
        assert!(!a.contains(5.0, 30.0));
        let u = a.union(b);
        assert_eq!(u, RectF::new(10.0, 20.0, 140.0, 80.0));

        let dm = DisplayMetrics::default();
        assert!(!dm.has_hardware_notch());
        assert_eq!(dm.scale_factor, 1.0);
    }
}
