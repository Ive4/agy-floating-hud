//! Cross-platform menu command model matching `AgyFloatingHud.swift:populateStatusMenu` 1:1.
//!
//! Shared by Win32 `CreatePopupMenu`/`Shell_NotifyIconW`, macOS `NSMenu`, and Linux D-Bus `ksni`.

use hud_core::{HudCollapsedStyle, HudHoverMorph, HudSettings, HudStyleMode, HudTheme};

/// Named anchor position presets exposed in the right-click and tray menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionPreset {
    TopRight,
    TopCenter,
    BottomRight,
    BottomLeft,
}

impl PositionPreset {
    pub const ALL: &'static [Self] = &[
        Self::TopRight,
        Self::TopCenter,
        Self::BottomRight,
        Self::BottomLeft,
    ];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::TopRight => "top_right",
            Self::TopCenter => "top_center",
            Self::BottomRight => "bottom_right",
            Self::BottomLeft => "bottom_left",
        }
    }

    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::TopRight => "右上角（推荐）",
            Self::TopCenter => "顶部居中（灵动岛下方）",
            Self::BottomRight => "右下角",
            Self::BottomLeft => "左下角",
        }
    }
}

/// Hover dwell delay presets (milliseconds) matching Swift `delayPresets`.
pub const HOVER_DELAY_PRESETS: &[(u32, &str)] = &[
    (100, "100ms · 极速响应"),
    (180, "180ms · 丝滑蓄力（默认）"),
    (320, "320ms · 强防误触"),
    (500, "500ms · 慢速驻留"),
];

/// Opacity presets (percentage) matching Swift `opacityPresets`.
pub const OPACITY_PRESETS: &[(u8, &str)] = &[
    (100, "100%（完全不透明）"),
    (94, "94%（默认微透）"),
    (75, "75%（轻度通透）"),
    (55, "55%（半透明）"),
    (35, "35%（高透视水印）"),
];

/// Every user-invocable command from the HUD context menu and system tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuCommand {
    ToggleVisible,
    TogglePinned,
    ToggleSound,
    ToggleAutoDim,
    SelectStyleMode(HudStyleMode),
    SelectTheme(HudTheme),
    SelectCollapsedStyle(HudCollapsedStyle),
    SelectHoverMorph(HudHoverMorph),
    SelectHoverDelayMs(u32),
    SelectPositionPreset(PositionPreset),
    SelectOpacityPct(u8),
    ClearCompleted,
    FocusAntigravity,
    Quit,
}

impl MenuCommand {
    /// Stable non-zero numeric menu ID (`1000..`) for Win32 `AppendMenuW`/`TrackPopupMenuEx`
    /// and macOS `NSMenuItem::setTag`.
    pub fn to_menu_id(self) -> u16 {
        match self {
            Self::ToggleVisible => 1001,
            Self::TogglePinned => 1002,
            Self::ToggleSound => 1003,
            Self::ToggleAutoDim => 1004,
            Self::ClearCompleted => 1005,
            Self::FocusAntigravity => 1006,
            Self::Quit => 1007,
            Self::SelectStyleMode(style) => {
                let idx = HudStyleMode::ALL
                    .iter()
                    .position(|s| *s == style)
                    .unwrap_or(0);
                1100 + idx as u16
            }
            Self::SelectTheme(theme) => {
                let idx = HudTheme::ALL.iter().position(|t| *t == theme).unwrap_or(0);
                1200 + idx as u16
            }
            Self::SelectCollapsedStyle(cs) => {
                let idx = HudCollapsedStyle::ALL
                    .iter()
                    .position(|c| *c == cs)
                    .unwrap_or(0);
                1300 + idx as u16
            }
            Self::SelectHoverMorph(morph) => {
                let idx = HudHoverMorph::ALL
                    .iter()
                    .position(|m| *m == morph)
                    .unwrap_or(0);
                1400 + idx as u16
            }
            Self::SelectHoverDelayMs(ms) => {
                let idx = HOVER_DELAY_PRESETS
                    .iter()
                    .position(|(preset_ms, _)| *preset_ms == ms)
                    .unwrap_or(1);
                1500 + idx as u16
            }
            Self::SelectPositionPreset(preset) => {
                let idx = PositionPreset::ALL
                    .iter()
                    .position(|p| *p == preset)
                    .unwrap_or(0);
                1600 + idx as u16
            }
            Self::SelectOpacityPct(pct) => {
                let idx = OPACITY_PRESETS
                    .iter()
                    .position(|(preset_pct, _)| *preset_pct == pct)
                    .unwrap_or(1);
                1700 + idx as u16
            }
        }
    }

    /// Decodes a numeric menu ID produced by [`Self::to_menu_id`].
    pub fn from_menu_id(id: u16) -> Option<Self> {
        match id {
            1001 => Some(Self::ToggleVisible),
            1002 => Some(Self::TogglePinned),
            1003 => Some(Self::ToggleSound),
            1004 => Some(Self::ToggleAutoDim),
            1005 => Some(Self::ClearCompleted),
            1006 => Some(Self::FocusAntigravity),
            1007 => Some(Self::Quit),
            1100..=1199 => HudStyleMode::ALL
                .get((id - 1100) as usize)
                .copied()
                .map(Self::SelectStyleMode),
            1200..=1299 => HudTheme::ALL
                .get((id - 1200) as usize)
                .copied()
                .map(Self::SelectTheme),
            1300..=1399 => HudCollapsedStyle::ALL
                .get((id - 1300) as usize)
                .copied()
                .map(Self::SelectCollapsedStyle),
            1400..=1499 => HudHoverMorph::ALL
                .get((id - 1400) as usize)
                .copied()
                .map(Self::SelectHoverMorph),
            1500..=1599 => HOVER_DELAY_PRESETS
                .get((id - 1500) as usize)
                .map(|(ms, _)| Self::SelectHoverDelayMs(*ms)),
            1600..=1699 => PositionPreset::ALL
                .get((id - 1600) as usize)
                .copied()
                .map(Self::SelectPositionPreset),
            1700..=1799 => OPACITY_PRESETS
                .get((id - 1700) as usize)
                .map(|(pct, _)| Self::SelectOpacityPct(*pct)),
            _ => None,
        }
    }
}

/// Platform-neutral menu item node rendered into Win32, AppKit, and D-Bus menus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Action {
        label: String,
        shortcut: Option<char>,
        command: MenuCommand,
        enabled: bool,
    },
    Check {
        label: String,
        shortcut: Option<char>,
        checked: bool,
        command: MenuCommand,
        enabled: bool,
    },
    Label {
        label: String,
    },
    Submenu {
        label: String,
        items: Vec<MenuEntry>,
    },
    Separator,
}

/// Declarative menu tree shared identically across Windows, macOS, and Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub items: Vec<MenuEntry>,
}

impl MenuModel {
    /// Builds the complete HUD settings & actions menu matching `populateStatusMenu` in Swift.
    pub fn build(settings: &HudSettings, has_hardware_notch: bool) -> Self {
        let style = settings.resolved_style_mode();
        let theme = settings.resolved_theme();
        let collapsed = settings.resolved_collapsed_style_for(has_hardware_notch);
        let morph = settings.resolved_hover_morph();
        let current_delay = settings.resolved_hover_delay();
        let delay_ms = (current_delay * 1000.0).round() as u32;
        let current_pct = (settings.clamped_opacity() * 100.0).round() as i32;

        let style_items = HudStyleMode::ALL
            .iter()
            .map(|&s| MenuEntry::Check {
                label: s.display_name().to_string(),
                shortcut: None,
                checked: style == s,
                command: MenuCommand::SelectStyleMode(s),
                enabled: true,
            })
            .collect();

        let theme_items = HudTheme::ALL
            .iter()
            .map(|&t| MenuEntry::Check {
                label: t.display_name().to_string(),
                shortcut: None,
                checked: theme == t,
                command: MenuCommand::SelectTheme(t),
                enabled: true,
            })
            .collect();

        let collapsed_items = HudCollapsedStyle::ALL
            .iter()
            .map(|&cs| MenuEntry::Check {
                label: cs.display_name().to_string(),
                shortcut: None,
                checked: collapsed == cs,
                command: MenuCommand::SelectCollapsedStyle(cs),
                enabled: true,
            })
            .collect();

        let mut morph_items: Vec<MenuEntry> = HudHoverMorph::ALL
            .iter()
            .map(|&hm| MenuEntry::Check {
                label: hm.display_name().to_string(),
                shortcut: None,
                checked: morph == hm,
                command: MenuCommand::SelectHoverMorph(hm),
                enabled: true,
            })
            .collect();
        morph_items.push(MenuEntry::Separator);
        morph_items.push(MenuEntry::Label {
            label: "悬停触发延迟（预热防误触）".to_string(),
        });
        for &(ms, title) in HOVER_DELAY_PRESETS {
            let sec = f64::from(ms) / 1000.0;
            morph_items.push(MenuEntry::Check {
                label: title.to_string(),
                shortcut: None,
                checked: (current_delay - sec).abs() < 0.04,
                command: MenuCommand::SelectHoverDelayMs(ms),
                enabled: true,
            });
        }

        let pos_items = PositionPreset::ALL
            .iter()
            .map(|&preset| MenuEntry::Check {
                label: preset.display_name().to_string(),
                shortcut: None,
                checked: settings.position_preset == preset.as_str(),
                command: MenuCommand::SelectPositionPreset(preset),
                enabled: true,
            })
            .collect();

        let opacity_items = OPACITY_PRESETS
            .iter()
            .map(|&(pct, title)| MenuEntry::Check {
                label: title.to_string(),
                shortcut: None,
                checked: (current_pct - i32::from(pct)).abs() <= 2,
                command: MenuCommand::SelectOpacityPct(pct),
                enabled: true,
            })
            .collect();

        let items = vec![
            MenuEntry::Action {
                label: if settings.visible {
                    "隐藏桌面悬浮窗".to_string()
                } else {
                    "显示桌面悬浮窗".to_string()
                },
                shortcut: Some('h'),
                command: MenuCommand::ToggleVisible,
                enabled: true,
            },
            MenuEntry::Check {
                label: "固定展开多会话面板".to_string(),
                shortcut: Some('p'),
                checked: settings.pinned_expanded,
                command: MenuCommand::TogglePinned,
                enabled: true,
            },
            MenuEntry::Check {
                label: "完成与待确认提示音".to_string(),
                shortcut: Some('m'),
                checked: settings.sound_enabled,
                command: MenuCommand::ToggleSound,
                enabled: true,
            },
            MenuEntry::Check {
                label: "空闲时自动半透明收敛".to_string(),
                shortcut: None,
                checked: settings.auto_dim_idle,
                command: MenuCommand::ToggleAutoDim,
                enabled: true,
            },
            MenuEntry::Submenu {
                label: format!("主题风格（{}）", style.short_label()),
                items: style_items,
            },
            MenuEntry::Submenu {
                label: format!("色彩基底（{}）", theme.short_label()),
                items: theme_items,
            },
            MenuEntry::Submenu {
                label: format!("收起态样式（{}）", collapsed.short_label()),
                items: collapsed_items,
            },
            MenuEntry::Submenu {
                label: format!("悬停展开动效（{} · {delay_ms}ms）", morph.short_label()),
                items: morph_items,
            },
            MenuEntry::Submenu {
                label: "悬浮窗位置".to_string(),
                items: pos_items,
            },
            MenuEntry::Submenu {
                label: format!("悬浮窗透明度（{current_pct}%）"),
                items: opacity_items,
            },
            MenuEntry::Separator,
            MenuEntry::Action {
                label: "清理已完成任务".to_string(),
                shortcut: Some('k'),
                command: MenuCommand::ClearCompleted,
                enabled: true,
            },
            MenuEntry::Action {
                label: "切回 Antigravity 主窗口".to_string(),
                shortcut: Some('o'),
                command: MenuCommand::FocusAntigravity,
                enabled: true,
            },
            MenuEntry::Separator,
            MenuEntry::Action {
                label: "退出悬浮窗助手".to_string(),
                shortcut: Some('q'),
                command: MenuCommand::Quit,
                enabled: true,
            },
        ];

        Self { items }
    }

    /// Collects all commands present anywhere in the menu tree (for tests & validation).
    pub fn collect_commands(&self) -> Vec<MenuCommand> {
        let mut out = Vec::new();
        fn walk(entries: &[MenuEntry], out: &mut Vec<MenuCommand>) {
            for entry in entries {
                match entry {
                    MenuEntry::Action { command, .. } | MenuEntry::Check { command, .. } => {
                        out.push(*command);
                    }
                    MenuEntry::Submenu { items, .. } => walk(items, out),
                    MenuEntry::Label { .. } | MenuEntry::Separator => {}
                }
            }
        }
        walk(&self.items, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn menu_model_exposes_all_swift_items_submenus_and_checked_states() {
        let mut settings = HudSettings {
            visible: true,
            pinned_expanded: true,
            sound_enabled: false,
            auto_dim_idle: true,
            style_mode: Some("aurora".to_string()),
            theme: Some("bamboo".to_string()),
            collapsed_style: Some("e05".to_string()),
            hover_morph: Some("m3".to_string()),
            hover_delay: Some(0.32),
            position_preset: "bottom_left".to_string(),
            opacity: 0.75,
            ..HudSettings::default()
        };

        let model = MenuModel::build(&settings, false);
        let commands = model.collect_commands();

        // Top-level toggles (4) + 3 styles + 5 themes + 12 collapsed + 4 morphs + 4 delays
        // + 4 positions + 5 opacities + Clear + Focus + Quit = 44 commands
        assert_eq!(commands.len(), 44);

        // Verify unique menu IDs and bijective roundtrip for every command
        let mut seen_ids = HashSet::new();
        for cmd in &commands {
            let id = cmd.to_menu_id();
            assert!(id >= 1000, "menu id should be >= 1000");
            assert!(seen_ids.insert(id), "duplicate menu id {id} for {cmd:?}");
            assert_eq!(MenuCommand::from_menu_id(id), Some(*cmd));
        }

        // Verify dynamic visible label switches when hidden
        assert!(matches!(
            &model.items[0],
            MenuEntry::Action { label, command: MenuCommand::ToggleVisible, .. }
                if label == "隐藏桌面悬浮窗"
        ));
        settings.visible = false;
        let hidden_model = MenuModel::build(&settings, false);
        assert!(matches!(
            &hidden_model.items[0],
            MenuEntry::Action { label, command: MenuCommand::ToggleVisible, .. }
                if label == "显示桌面悬浮窗"
        ));

        // Verify checked states across submenus
        let mut checked_commands = Vec::new();
        fn collect_checked(entries: &[MenuEntry], out: &mut Vec<MenuCommand>) {
            for entry in entries {
                match entry {
                    MenuEntry::Check {
                        checked: true,
                        command,
                        ..
                    } => out.push(*command),
                    MenuEntry::Submenu { items, .. } => collect_checked(items, out),
                    _ => {}
                }
            }
        }
        collect_checked(&model.items, &mut checked_commands);

        assert!(checked_commands.contains(&MenuCommand::TogglePinned));
        assert!(!checked_commands.contains(&MenuCommand::ToggleSound));
        assert!(checked_commands.contains(&MenuCommand::ToggleAutoDim));
        assert!(checked_commands.contains(&MenuCommand::SelectStyleMode(HudStyleMode::Aurora)));
        assert!(checked_commands.contains(&MenuCommand::SelectTheme(HudTheme::Bamboo)));
        assert!(
            checked_commands.contains(&MenuCommand::SelectCollapsedStyle(HudCollapsedStyle::E05))
        );
        assert!(checked_commands.contains(&MenuCommand::SelectHoverMorph(HudHoverMorph::M3)));
        assert!(checked_commands.contains(&MenuCommand::SelectHoverDelayMs(320)));
        assert!(
            checked_commands.contains(&MenuCommand::SelectPositionPreset(
                PositionPreset::BottomLeft
            ))
        );
        assert!(checked_commands.contains(&MenuCommand::SelectOpacityPct(75)));
    }
}
