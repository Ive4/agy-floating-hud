//! Full 1:1 layout, rendering, and exact hit-region registration for ALL 3 expanded styles
//! (`classic`, `aurora`, `frameless`) plus OLED black `e05` (424px) & `island` (348px) drawers.

use hud_core::{
    DateTime, FlashBanner, HudCollapsedStyle, HudSettings, HudStyleMode, HudTheme,
    NotchScreenMetrics, RectF, SessionPhase, SessionSnapshot, Utc,
};
use tiny_skia::{LineCap, Pixmap};

use crate::palette::{
    build_rounded_rect_path, draw_soft_shadow, fill_solid, fill_vector_glass, flash_banner_color,
    stroke_linear_gradient, stroke_solid, Rgba, ThemePalette,
};
use crate::scene::{HitMap, HitTarget};
use crate::shapes::{
    capsule_path, circle_path, draw_beacon_mini_active_glyph, draw_collapsed_style_icon,
    draw_glass_progress_wash, draw_living_aurora_mesh, draw_pin_icon, draw_session_status_glyph,
    draw_stage_milestone_capsules, draw_starburst, draw_style_icon, draw_xmark,
    measure_stage_milestone_capsules, notch_meniscus_path, notch_meniscus_rim_path,
};
use crate::text::{FontStyle, TextAlign, TextEngine};

/// Panel widths matching `docs/superpowers/specs/2026-12-26-rust-cross-platform-hud-design.md`
/// and `AgyFloatingHud.swift`.
pub const CLASSIC_PANEL_WIDTH: f32 = 348.0;
pub const FRAMELESS_PANEL_WIDTH: f32 = 332.0;
pub const ISLAND_PANEL_WIDTH: f32 = 348.0;
pub const NOTCH_BODY_WIDTH: f32 = 424.0;
pub const NOTCH_EXPANDED_SHOULDER: f32 = 14.0;

const HEADER_BTN_SIZE: f32 = 22.0;
const ACTIVE_ROW_HEIGHT: f32 = 58.0;
const COMPACT_ROW_HEIGHT: f32 = 38.0;
const EMPTY_ROW_HEIGHT: f32 = 46.0;
const FLASH_BANNER_HEIGHT: f32 = 28.0;
const CLEAR_ROW_HEIGHT: f32 = 24.0;

/// Inputs needed to measure and paint an expanded HUD panel.
pub struct ExpandedRenderContext<'a> {
    pub sessions: &'a [SessionSnapshot],
    pub settings: &'a HudSettings,
    pub active_count: usize,
    pub waiting_count: usize,
    pub clearable_count: usize,
    pub collapsed_style: HudCollapsedStyle,
    pub style_mode: HudStyleMode,
    pub effective_theme: HudTheme,
    pub norm_op: f32,
    pub blur_alpha: f32,
    pub tint_alpha: f32,
    pub needs_attention: bool,
    pub attention_color: Rgba,
    pub flash_banner: Option<&'a FlashBanner>,
    pub jumping_session_id: Option<&'a str>,
    pub hovered_target: Option<&'a HitTarget>,
    pub now: DateTime<Utc>,
    pub anim_time_secs: f64,
    pub pulse_tick: bool,
    pub notch: NotchScreenMetrics,
    pub alpha_mul: f32,
    pub content_alpha: f32,
    pub interactive: bool,
    pub draw_backdrop: bool,
}

/// Precomputed vertical metrics for the expanded panel so morph interpolation and
/// hit-testing stay 100% consistent.
#[derive(Debug, Clone, Copy)]
pub struct ExpandedDimensions {
    pub width: f32,
    pub height: f32,
    pub header_height: f32,
    pub drawer_height: f32,
}

pub fn visible_sessions<'a>(
    sessions: &'a [SessionSnapshot],
    settings: &HudSettings,
) -> &'a [SessionSnapshot] {
    let max_n = settings.clamped_max_sessions();
    &sessions[..sessions.len().min(max_n)]
}

fn row_height(session: &SessionSnapshot) -> f32 {
    if session.phase.is_active() || session.phase == SessionPhase::Error {
        ACTIVE_ROW_HEIGHT
    } else {
        COMPACT_ROW_HEIGHT
    }
}

/// Computes exact logical dimensions for the active expanded container.
pub fn measure_expanded(ctx: &ExpandedRenderContext<'_>) -> ExpandedDimensions {
    let vis = visible_sessions(ctx.sessions, ctx.settings);

    if ctx.collapsed_style == HudCollapsedStyle::E05 {
        let header_h = if ctx.notch.has_hardware_notch {
            (ctx.notch.notch_height + 6.0).max(38.0)
        } else {
            40.0
        };
        let mut drawer_h = 0.0f32;
        if ctx.flash_banner.is_some() {
            drawer_h += FLASH_BANNER_HEIGHT + 8.0;
        }
        if vis.is_empty() {
            drawer_h += EMPTY_ROW_HEIGHT;
        } else {
            for (i, s) in vis.iter().enumerate() {
                if i > 0 {
                    drawer_h += 7.0;
                }
                drawer_h += row_height(s);
            }
            drawer_h += if ctx.clearable_count > 0 { 9.0 } else { 15.0 };
        }
        if ctx.clearable_count > 0 {
            drawer_h += CLEAR_ROW_HEIGHT + 13.0;
        }
        let outer_w = NOTCH_BODY_WIDTH + NOTCH_EXPANDED_SHOULDER * 2.0;
        return ExpandedDimensions {
            width: outer_w,
            height: header_h + 6.0 + drawer_h,
            header_height: header_h,
            drawer_height: drawer_h,
        };
    }

    if ctx.collapsed_style != HudCollapsedStyle::Island && ctx.style_mode == HudStyleMode::Frameless
    {
        let header_h = 32.0f32;
        let mut total_h = header_h;
        if ctx.flash_banner.is_some() {
            total_h += 8.0 + 32.0;
        }
        if vis.is_empty() {
            total_h += 8.0 + 44.0;
        } else {
            for s in vis {
                total_h += 8.0 + row_height(s);
            }
        }
        if ctx.clearable_count > 0 {
            total_h += 8.0 + 26.0;
        }
        return ExpandedDimensions {
            width: FRAMELESS_PANEL_WIDTH,
            height: total_h,
            header_height: header_h,
            drawer_height: total_h - header_h,
        };
    }

    // Classic, Aurora, or Island OLED card
    let width = if ctx.collapsed_style == HudCollapsedStyle::Island {
        ISLAND_PANEL_WIDTH
    } else {
        CLASSIC_PANEL_WIDTH
    };
    let header_h = 42.0f32;
    let mut body_h = 0.0f32;
    if ctx.flash_banner.is_some() {
        body_h += FLASH_BANNER_HEIGHT + 8.0;
    }
    if vis.is_empty() {
        body_h += EMPTY_ROW_HEIGHT;
    } else {
        for (i, s) in vis.iter().enumerate() {
            if i > 0 {
                body_h += 7.0;
            }
            body_h += row_height(s);
        }
        body_h += if ctx.clearable_count > 0 { 8.0 } else { 11.0 };
    }
    if ctx.clearable_count > 0 {
        body_h += CLEAR_ROW_HEIGHT + 12.0;
    }
    ExpandedDimensions {
        width,
        height: header_h + body_h,
        header_height: header_h,
        drawer_height: body_h,
    }
}

/// Renders the expanded container and registers all interactive hit rects in virtual canvas space
/// (by offsetting local `rect` by `canvas_offset`).
#[allow(clippy::too_many_arguments)]
pub fn draw_expanded(
    pixmap: &mut Pixmap,
    rect: RectF,
    canvas_offset: (f32, f32),
    ctx: &ExpandedRenderContext<'_>,
    text: &mut TextEngine,
    hit_map: &mut HitMap,
    scale: f32,
) {
    if ctx.alpha_mul <= 0.002 {
        return;
    }
    if ctx.collapsed_style == HudCollapsedStyle::E05 {
        draw_notch_expanded_drawer(pixmap, rect, canvas_offset, ctx, text, hit_map, scale);
    } else if ctx.collapsed_style == HudCollapsedStyle::Island {
        draw_island_expanded_drawer(pixmap, rect, canvas_offset, ctx, text, hit_map, scale);
    } else if ctx.style_mode == HudStyleMode::Frameless {
        draw_frameless_expanded(pixmap, rect, canvas_offset, ctx, text, hit_map, scale);
    } else {
        draw_card_expanded(pixmap, rect, canvas_offset, ctx, text, hit_map, scale);
    }
}

fn to_canvas(r: RectF, offset: (f32, f32)) -> RectF {
    RectF::new(r.x + offset.0, r.y + offset.1, r.width, r.height)
}

/// Draws OLED black `e05` expanded drawer (`424px` body + `2 * shoulder` meniscus).
#[allow(clippy::too_many_arguments)]
fn draw_notch_expanded_drawer(
    pixmap: &mut Pixmap,
    rect: RectF,
    canvas_offset: (f32, f32),
    ctx: &ExpandedRenderContext<'_>,
    text: &mut TextEngine,
    hit_map: &mut HitMap,
    scale: f32,
) {
    let shoulder = NOTCH_EXPANDED_SHOULDER;
    let bottom_r = 24.0f32;
    let cosmos = ThemePalette::for_theme(HudTheme::Cosmos);

    if ctx.draw_backdrop {
        draw_soft_shadow(
            pixmap,
            scale,
            Rgba::black(0.40 * ctx.alpha_mul),
            14.0,
            0.0,
            5.0,
            |e| {
                notch_meniscus_path(
                    RectF::new(
                        rect.x - e * 0.55,
                        rect.y,
                        rect.width + e * 1.1,
                        rect.height + e * 0.65,
                    ),
                    shoulder,
                    bottom_r,
                )
            },
        );

        if let Some(bg) = notch_meniscus_path(rect, shoulder, bottom_r) {
            fill_solid(pixmap, &bg, Rgba::black(ctx.alpha_mul), scale);
        }
        let rim_col = if ctx.waiting_count > 0 {
            Rgba::new(1.00, 0.78, 0.22, 0.66)
        } else {
            Rgba::white(0.18)
        };
        if let Some(rim) = notch_meniscus_rim_path(rect.inset(0.45, 0.0), shoulder, bottom_r) {
            stroke_solid(
                pixmap,
                &rim,
                rim_col.mul_alpha(ctx.alpha_mul),
                0.95,
                LineCap::Round,
                scale,
            );
        }
    }

    if ctx.interactive {
        hit_map.push(to_canvas(rect, canvas_offset), HitTarget::DragRegion);
    }

    let body_x = rect.x + shoulder;
    let body_w = (rect.width - shoulder * 2.0).max(120.0);
    let content_alpha = (ctx.alpha_mul * ctx.content_alpha).clamp(0.0, 1.0);
    if content_alpha <= 0.01 {
        return;
    }

    let header_h = if ctx.notch.has_hardware_notch {
        (ctx.notch.notch_height + 6.0).max(38.0)
    } else {
        40.0
    };
    let header_cy = rect.y + header_h * 0.5;

    if ctx.notch.has_hardware_notch {
        // Left of physical camera notch
        draw_beacon_mini_active_glyph(
            pixmap,
            body_x + 16.0 + 5.75,
            header_cy,
            11.5,
            ctx.active_count > 0,
            ctx.waiting_count > 0,
            &cosmos,
            ctx.anim_time_secs,
            content_alpha,
            scale,
        );
        let status = if ctx.active_count > 0 {
            format!("{} 活跃", ctx.active_count)
        } else {
            "全部就绪".to_string()
        };
        text.draw_text_centered_y(
            pixmap,
            &status,
            body_x + 32.0,
            header_cy,
            Some(96.0),
            11.5,
            FontStyle::UiSemibold,
            Rgba::white(0.92 * content_alpha),
            TextAlign::Left,
            Some(rect),
            scale,
        );
    } else {
        let tw = text.draw_text_centered_y(
            pixmap,
            "Antigravity",
            body_x + 16.0,
            header_cy,
            None,
            12.5,
            FontStyle::UiBold,
            Rgba::white(content_alpha),
            TextAlign::Left,
            Some(rect),
            scale,
        );
        let status = if ctx.active_count > 0 {
            format!("{} 活跃", ctx.active_count)
        } else {
            "全部就绪".to_string()
        };
        text.draw_text_centered_y(
            pixmap,
            &status,
            body_x + 16.0 + tw + 6.0,
            header_cy,
            Some(120.0),
            11.0,
            FontStyle::UiMedium,
            Rgba::new(0.65, 0.78, 1.00, content_alpha),
            TextAlign::Left,
            Some(rect),
            scale,
        );
    }

    // Right 3 header buttons for notch drawer: CycleCollapsed, TogglePin, HideHud
    draw_header_buttons(
        pixmap,
        body_x + body_w - 15.0,
        header_cy,
        canvas_offset,
        &cosmos,
        HudStyleMode::Classic,
        ctx,
        false,
        false,
        4.0,
        content_alpha,
        hit_map,
        scale,
    );

    let mut y = rect.y + header_h + 6.0;
    y = draw_drawer_body(
        pixmap,
        body_x,
        body_w,
        y,
        15.0,
        canvas_offset,
        &cosmos,
        HudStyleMode::Classic,
        ctx,
        text,
        hit_map,
        content_alpha,
        scale,
        "当前无活跃会话，新任务发起后将实时上岛",
    );
    let _ = y;
}

/// Draws OLED black `island` expanded drawer (`348px`).
#[allow(clippy::too_many_arguments)]
fn draw_island_expanded_drawer(
    pixmap: &mut Pixmap,
    rect: RectF,
    canvas_offset: (f32, f32),
    ctx: &ExpandedRenderContext<'_>,
    text: &mut TextEngine,
    hit_map: &mut HitMap,
    scale: f32,
) {
    let radius = 24.0f32;
    let cosmos = ThemePalette::for_theme(HudTheme::Cosmos);

    if ctx.draw_backdrop {
        draw_soft_shadow(
            pixmap,
            scale,
            Rgba::black(0.42 * ctx.alpha_mul),
            15.0,
            0.0,
            7.0,
            |e| build_rounded_rect_path(rect.inset(-e, -e), radius + e),
        );

        if let Some(bg) = build_rounded_rect_path(rect, radius) {
            fill_solid(
                pixmap,
                &bg,
                Rgba::new(0.03, 0.04, 0.07, ctx.alpha_mul),
                scale,
            );
        }
        if let Some(border) = build_rounded_rect_path(rect.inset(0.5, 0.5), radius - 0.5) {
            let bcol = if ctx.needs_attention {
                ctx.attention_color.with_alpha(0.75)
            } else {
                Rgba::white(0.18)
            };
            stroke_solid(
                pixmap,
                &border,
                bcol.mul_alpha(ctx.alpha_mul),
                1.0,
                LineCap::Round,
                scale,
            );
        }
    }

    if ctx.interactive {
        hit_map.push(to_canvas(rect, canvas_offset), HitTarget::DragRegion);
    }

    let content_alpha = (ctx.alpha_mul * ctx.content_alpha).clamp(0.0, 1.0);
    if content_alpha <= 0.01 {
        return;
    }

    draw_standard_expanded_inner(
        pixmap,
        rect,
        canvas_offset,
        &cosmos,
        HudStyleMode::Classic,
        ctx,
        text,
        hit_map,
        content_alpha,
        scale,
    );
}

/// Draws `classic` (`348px` frosted glass card) and `aurora` (S6 living mesh card).
#[allow(clippy::too_many_arguments)]
fn draw_card_expanded(
    pixmap: &mut Pixmap,
    rect: RectF,
    canvas_offset: (f32, f32),
    ctx: &ExpandedRenderContext<'_>,
    text: &mut TextEngine,
    hit_map: &mut HitMap,
    scale: f32,
) {
    let is_aurora = ctx.style_mode == HudStyleMode::Aurora;
    let radius = if is_aurora { 20.0 } else { 18.0 };
    let palette = ThemePalette::for_theme(ctx.effective_theme);

    if ctx.draw_backdrop {
        draw_soft_shadow(
            pixmap,
            scale,
            Rgba::black(0.36 * ctx.alpha_mul),
            14.0,
            0.0,
            7.0,
            |e| build_rounded_rect_path(rect.inset(-e, -e), radius + e),
        );

        if let Some(path) = build_rounded_rect_path(rect, radius) {
            if is_aurora {
                let mesh_op = (0.68 + 0.26 * ctx.norm_op).clamp(0.0, 1.0) * ctx.alpha_mul;
                draw_living_aurora_mesh(
                    pixmap,
                    rect,
                    &path,
                    ctx.active_count > 0,
                    ctx.anim_time_secs,
                    mesh_op,
                    scale,
                );
            } else {
                let glow_alpha = if palette.is_light { 0.16 } else { 0.13 };
                fill_vector_glass(
                    pixmap,
                    &path,
                    rect,
                    palette.glass_gradient,
                    palette.is_light,
                    ctx.blur_alpha,
                    ctx.tint_alpha,
                    Some((palette.swatch_color.with_alpha(glow_alpha), 210.0)),
                    ctx.alpha_mul,
                    scale,
                );
            }
        }

        if let Some(border_path) = build_rounded_rect_path(rect.inset(0.5, 0.5), radius - 0.5) {
            let (colors, lw) = if ctx.needs_attention {
                (
                    [
                        ctx.attention_color.with_alpha(0.82),
                        ctx.attention_color.with_alpha(0.28),
                    ],
                    1.2,
                )
            } else if is_aurora {
                ([Rgba::white(0.32), Rgba::new(0.43, 0.91, 0.72, 0.20)], 1.0)
            } else {
                (palette.outer_border, 1.0)
            };
            stroke_linear_gradient(
                pixmap,
                &border_path,
                rect,
                [
                    colors[0].mul_alpha(ctx.alpha_mul),
                    colors[1].mul_alpha(ctx.alpha_mul),
                ],
                lw,
                scale,
            );
        }
    }

    if ctx.interactive {
        hit_map.push(to_canvas(rect, canvas_offset), HitTarget::DragRegion);
    }

    let content_alpha = (ctx.alpha_mul * ctx.content_alpha).clamp(0.0, 1.0);
    if content_alpha <= 0.01 {
        return;
    }

    draw_standard_expanded_inner(
        pixmap,
        rect,
        canvas_offset,
        &palette,
        ctx.style_mode,
        ctx,
        text,
        hit_map,
        content_alpha,
        scale,
    );
}

/// Draws `ExpandedHudView` inner header, flash banner, session rows, and clear pill.
#[allow(clippy::too_many_arguments)]
fn draw_standard_expanded_inner(
    pixmap: &mut Pixmap,
    rect: RectF,
    canvas_offset: (f32, f32),
    palette: &ThemePalette,
    style_mode: HudStyleMode,
    ctx: &ExpandedRenderContext<'_>,
    text: &mut TextEngine,
    hit_map: &mut HitMap,
    content_alpha: f32,
    scale: f32,
) {
    let header_cy = rect.y + 22.0;
    let tw = text.draw_text_centered_y(
        pixmap,
        "Antigravity",
        rect.x + 13.0,
        header_cy,
        None,
        12.5,
        FontStyle::UiBold,
        palette.primary_text.mul_alpha(content_alpha),
        TextAlign::Left,
        Some(rect),
        scale,
    );

    let status_text = if ctx.active_count > 0 {
        format!("{} 活跃", ctx.active_count)
    } else {
        "全部就绪".to_string()
    };
    let status_color = if style_mode == HudStyleMode::Aurora {
        Rgba::rgb(0.65, 0.95, 0.84)
    } else {
        palette.tertiary_text
    };
    text.draw_text_centered_y(
        pixmap,
        &status_text,
        rect.x + 13.0 + tw + 6.0,
        header_cy,
        Some(100.0),
        11.0,
        FontStyle::UiMedium,
        status_color.mul_alpha(content_alpha),
        TextAlign::Left,
        Some(rect),
        scale,
    );

    draw_header_buttons(
        pixmap,
        rect.max_x() - 13.0,
        header_cy,
        canvas_offset,
        palette,
        style_mode,
        ctx,
        true,
        style_mode == HudStyleMode::Classic,
        4.0,
        content_alpha,
        hit_map,
        scale,
    );

    let _ = draw_drawer_body(
        pixmap,
        rect.x,
        rect.width,
        rect.y + 42.0,
        10.0,
        canvas_offset,
        palette,
        style_mode,
        ctx,
        text,
        hit_map,
        content_alpha,
        scale,
        "当前无活跃会话，新任务发起后将自动同步",
    );
}

/// Draws `S10 · Frameless Levitating Stack` (`332px` detached floating header pill + independent
/// floating session capsules + floating clear pill with transparent click-through air gaps!).
#[allow(clippy::too_many_arguments)]
fn draw_frameless_expanded(
    pixmap: &mut Pixmap,
    rect: RectF,
    canvas_offset: (f32, f32),
    ctx: &ExpandedRenderContext<'_>,
    text: &mut TextEngine,
    hit_map: &mut HitMap,
    scale: f32,
) {
    let palette = ThemePalette::for_theme(ctx.effective_theme);
    let alpha = (ctx.alpha_mul * ctx.content_alpha).clamp(0.0, 1.0);
    if alpha <= 0.01 {
        return;
    }

    let mut y = rect.y;

    // 1. Floating top-right control pill (capsule)
    let status_text = if ctx.active_count > 0 {
        format!("{} 活跃", ctx.active_count)
    } else {
        "全部就绪".to_string()
    };
    let (sw, _) = text.measure_text(&status_text, 11.0, FontStyle::UiSemibold);
    let buttons_w = 5.0 * HEADER_BTN_SIZE + 4.0 * 3.0;
    let pill_w = (11.0 + 6.5 + 6.0 + sw + 6.0 + buttons_w + 6.0).min(rect.width);
    let pill_h = 32.0f32;
    let pill_rect = RectF::new(rect.max_x() - pill_w, y, pill_w, pill_h);

    draw_soft_shadow(
        pixmap,
        scale,
        Rgba::black(0.24 * alpha),
        8.0,
        0.0,
        3.5,
        |e| capsule_path(pill_rect.inset(-e, -e)),
    );
    if let Some(p) = capsule_path(pill_rect) {
        fill_vector_glass(
            pixmap,
            &p,
            pill_rect,
            palette.glass_gradient,
            palette.is_light,
            ctx.blur_alpha,
            ctx.tint_alpha,
            None,
            alpha,
            scale,
        );
    }
    if let Some(b) = capsule_path(pill_rect.inset(0.5, 0.5)) {
        stroke_linear_gradient(
            pixmap,
            &b,
            pill_rect,
            [
                palette.outer_border[0].mul_alpha(alpha),
                palette.outer_border[1].mul_alpha(alpha),
            ],
            1.0,
            scale,
        );
    }

    // Notice: in frameless mode, ONLY the floating capsules register DragRegion/interactive targets!
    // The 8px transparent gaps between them are intentionally left unregistered so they click-through.
    if ctx.interactive {
        hit_map.push(to_canvas(pill_rect, canvas_offset), HitTarget::DragRegion);
    }

    let dot_col = if ctx.active_count > 0 {
        palette.swatch_color
    } else {
        palette.done_check_fg
    };
    if let Some(dot) = circle_path(pill_rect.x + 11.0 + 3.25, pill_rect.mid_y(), 3.25) {
        fill_solid(pixmap, &dot, dot_col.mul_alpha(alpha), scale);
    }
    text.draw_text_centered_y(
        pixmap,
        &status_text,
        pill_rect.x + 23.5,
        pill_rect.mid_y(),
        None,
        11.0,
        FontStyle::UiSemibold,
        palette.primary_text.mul_alpha(alpha),
        TextAlign::Left,
        Some(pill_rect),
        scale,
    );
    draw_header_buttons(
        pixmap,
        pill_rect.max_x() - 6.0,
        pill_rect.mid_y(),
        canvas_offset,
        &palette,
        HudStyleMode::Frameless,
        ctx,
        true,
        true,
        3.0,
        alpha,
        hit_map,
        scale,
    );

    y += pill_h + 8.0;

    // 2. Standalone Flash Banner Pill
    if let Some(banner) = ctx.flash_banner {
        let br = RectF::new(rect.x, y, rect.width, 32.0);
        let bcol = flash_banner_color(banner);
        draw_soft_shadow(
            pixmap,
            scale,
            Rgba::black(0.22 * alpha),
            8.0,
            0.0,
            3.5,
            |e| build_rounded_rect_path(br.inset(-e, -e), 14.0 + e),
        );
        if let Some(p) = build_rounded_rect_path(br, 14.0) {
            fill_vector_glass(
                pixmap,
                &p,
                br,
                palette.glass_gradient,
                palette.is_light,
                ctx.blur_alpha,
                ctx.tint_alpha,
                None,
                alpha,
                scale,
            );
            fill_solid(pixmap, &p, bcol.with_alpha(0.26 * alpha), scale);
        }
        if let Some(b) = build_rounded_rect_path(br.inset(0.5, 0.5), 13.5) {
            stroke_solid(
                pixmap,
                &b,
                bcol.with_alpha(0.55 * alpha),
                1.0,
                LineCap::Round,
                scale,
            );
        }
        if ctx.interactive {
            hit_map.push(to_canvas(br, canvas_offset), HitTarget::DragRegion);
        }
        text.draw_text_centered_y(
            pixmap,
            &banner.message(),
            br.x + 12.0,
            br.mid_y(),
            Some(br.width - 24.0),
            11.0,
            FontStyle::UiSemibold,
            palette.primary_text.mul_alpha(alpha),
            TextAlign::Left,
            Some(br),
            scale,
        );
        y += 32.0 + 8.0;
    }

    // 3. Independent Levitating Session Capsules
    let vis = visible_sessions(ctx.sessions, ctx.settings);
    if vis.is_empty() {
        let er = RectF::new(rect.x, y, rect.width, 44.0);
        draw_soft_shadow(
            pixmap,
            scale,
            Rgba::black(0.22 * alpha),
            8.0,
            0.0,
            3.5,
            |e| build_rounded_rect_path(er.inset(-e, -e), 16.0 + e),
        );
        if let Some(p) = build_rounded_rect_path(er, 16.0) {
            fill_vector_glass(
                pixmap,
                &p,
                er,
                palette.glass_gradient,
                palette.is_light,
                ctx.blur_alpha,
                ctx.tint_alpha,
                None,
                alpha,
                scale,
            );
        }
        if let Some(b) = build_rounded_rect_path(er.inset(0.5, 0.5), 15.5) {
            stroke_linear_gradient(
                pixmap,
                &b,
                er,
                [
                    palette.outer_border[0].mul_alpha(alpha),
                    palette.outer_border[1].mul_alpha(alpha),
                ],
                1.0,
                scale,
            );
        }
        if ctx.interactive {
            hit_map.push(to_canvas(er, canvas_offset), HitTarget::DragRegion);
        }
        draw_starburst(
            pixmap,
            er.x + 19.5,
            er.mid_y(),
            11.0,
            0.0,
            palette.tertiary_text.mul_alpha(0.60 * alpha),
            None,
            scale,
        );
        text.draw_text_centered_y(
            pixmap,
            "当前无活跃会话，新任务发起后自动同步",
            er.x + 33.0,
            er.mid_y(),
            Some(er.width - 46.0),
            11.5,
            FontStyle::UiRegular,
            palette.secondary_text.mul_alpha(alpha),
            TextAlign::Left,
            Some(er),
            scale,
        );
        y += 44.0 + 8.0;
    } else {
        for session in vis {
            let rh = row_height(session);
            let card_rect = RectF::new(rect.x, y, rect.width, rh);
            draw_session_card_row(
                pixmap,
                card_rect,
                canvas_offset,
                session,
                &palette,
                HudStyleMode::Frameless,
                true,
                ctx,
                text,
                hit_map,
                alpha,
                scale,
            );
            y += rh + 8.0;
        }
    }

    // 4. Standalone Floating Clear Pill (right-aligned)
    if ctx.clearable_count > 0 {
        let label = format!("清理已完成 ({})", ctx.clearable_count);
        let (lw, _) = text.measure_text(&label, 10.5, FontStyle::UiMedium);
        let cw = lw + 22.0;
        let cr = RectF::new(rect.max_x() - cw, y, cw, 26.0);
        draw_soft_shadow(
            pixmap,
            scale,
            Rgba::black(0.20 * alpha),
            7.0,
            0.0,
            3.0,
            |e| capsule_path(cr.inset(-e, -e)),
        );
        if let Some(p) = capsule_path(cr) {
            fill_vector_glass(
                pixmap,
                &p,
                cr,
                palette.glass_gradient,
                palette.is_light,
                ctx.blur_alpha,
                ctx.tint_alpha,
                None,
                alpha,
                scale,
            );
        }
        if let Some(b) = capsule_path(cr.inset(0.45, 0.45)) {
            stroke_linear_gradient(
                pixmap,
                &b,
                cr,
                [
                    palette.outer_border[0].mul_alpha(alpha),
                    palette.outer_border[1].mul_alpha(alpha),
                ],
                0.9,
                scale,
            );
        }
        text.draw_text_centered_y(
            pixmap,
            &label,
            cr.mid_x(),
            cr.mid_y(),
            None,
            10.5,
            FontStyle::UiMedium,
            palette.secondary_text.mul_alpha(alpha),
            TextAlign::Center,
            Some(cr),
            scale,
        );
        if ctx.interactive {
            hit_map.push(to_canvas(cr, canvas_offset), HitTarget::ClearCompleted);
        }
    }
}

/// Renders the shared flash banner + session card list + conditional clear button inside a container.
#[allow(clippy::too_many_arguments)]
fn draw_drawer_body(
    pixmap: &mut Pixmap,
    x: f32,
    width: f32,
    mut y: f32,
    h_pad: f32,
    canvas_offset: (f32, f32),
    palette: &ThemePalette,
    style_mode: HudStyleMode,
    ctx: &ExpandedRenderContext<'_>,
    text: &mut TextEngine,
    hit_map: &mut HitMap,
    content_alpha: f32,
    scale: f32,
    empty_label: &str,
) -> f32 {
    if let Some(banner) = ctx.flash_banner {
        let br = RectF::new(x + h_pad, y, width - h_pad * 2.0, FLASH_BANNER_HEIGHT);
        let bcol = flash_banner_color(banner);
        let bg_a = if palette.is_light { 0.16 } else { 0.22 };
        if let Some(p) = build_rounded_rect_path(br, 9.0) {
            fill_solid(pixmap, &p, bcol.with_alpha(bg_a * content_alpha), scale);
        }
        text.draw_text_centered_y(
            pixmap,
            &banner.message(),
            br.x + 10.0,
            br.mid_y(),
            Some(br.width - 20.0),
            11.0,
            FontStyle::UiSemibold,
            palette.primary_text.mul_alpha(content_alpha),
            TextAlign::Left,
            Some(br),
            scale,
        );
        y += FLASH_BANNER_HEIGHT + 8.0;
    }

    let vis = visible_sessions(ctx.sessions, ctx.settings);
    if vis.is_empty() {
        let er = RectF::new(x + h_pad, y, width - h_pad * 2.0, EMPTY_ROW_HEIGHT);
        draw_starburst(
            pixmap,
            er.x + 10.0,
            er.mid_y(),
            11.0,
            0.0,
            palette.tertiary_text.mul_alpha(0.60 * content_alpha),
            None,
            scale,
        );
        text.draw_text_centered_y(
            pixmap,
            empty_label,
            er.x + 23.0,
            er.mid_y(),
            Some((er.width - 28.0).max(20.0)),
            11.5,
            FontStyle::UiRegular,
            palette.secondary_text.mul_alpha(content_alpha),
            TextAlign::Left,
            Some(er),
            scale,
        );
        y += EMPTY_ROW_HEIGHT;
    } else {
        for (idx, session) in vis.iter().enumerate() {
            if idx > 0 {
                y += 7.0;
            }
            let rh = row_height(session);
            let card_rect = RectF::new(x + h_pad, y, width - h_pad * 2.0, rh);
            draw_session_card_row(
                pixmap,
                card_rect,
                canvas_offset,
                session,
                palette,
                style_mode,
                false,
                ctx,
                text,
                hit_map,
                content_alpha,
                scale,
            );
            y += rh;
        }
        y += if ctx.clearable_count > 0 { 8.0 } else { 11.0 };
    }

    if ctx.clearable_count > 0 {
        let label = format!("清理已完成 ({})", ctx.clearable_count);
        let (lw, _) = text.measure_text(&label, 10.5, FontStyle::UiMedium);
        let cw = lw + 18.0;
        let cr = RectF::new(x + width - h_pad - 2.0 - cw, y, cw, CLEAR_ROW_HEIGHT);
        let hovered = matches!(ctx.hovered_target, Some(HitTarget::ClearCompleted));
        let bg = if hovered {
            palette.control_active_bg
        } else {
            palette.control_bg
        };
        if let Some(p) = capsule_path(cr) {
            fill_solid(pixmap, &p, bg.mul_alpha(content_alpha), scale);
        }
        text.draw_text_centered_y(
            pixmap,
            &label,
            cr.mid_x(),
            cr.mid_y(),
            None,
            10.5,
            FontStyle::UiMedium,
            palette.secondary_text.mul_alpha(content_alpha),
            TextAlign::Center,
            Some(cr),
            scale,
        );
        if ctx.interactive {
            hit_map.push(to_canvas(cr, canvas_offset), HitTarget::ClearCompleted);
        }
        y += CLEAR_ROW_HEIGHT + 12.0;
    }

    y
}

/// Renders the right-aligned header icon button bar and registers each button in `HitMap`.
#[allow(clippy::too_many_arguments)]
fn draw_header_buttons(
    pixmap: &mut Pixmap,
    right_x: f32,
    center_y: f32,
    canvas_offset: (f32, f32),
    palette: &ThemePalette,
    style_mode: HudStyleMode,
    ctx: &ExpandedRenderContext<'_>,
    show_style_btn: bool,
    show_theme_swatch: bool,
    spacing: f32,
    alpha: f32,
    hit_map: &mut HitMap,
    scale: f32,
) {
    let mut buttons: Vec<HitTarget> = Vec::with_capacity(5);
    if show_style_btn {
        buttons.push(HitTarget::CycleStyle);
    }
    if show_theme_swatch {
        buttons.push(HitTarget::CycleTheme);
    }
    buttons.push(HitTarget::CycleCollapsed);
    buttons.push(HitTarget::TogglePin);
    buttons.push(HitTarget::HideHud);

    let total_w =
        buttons.len() as f32 * HEADER_BTN_SIZE + (buttons.len().saturating_sub(1)) as f32 * spacing;
    let mut bx = right_x - total_w;

    for target in buttons {
        let br = RectF::new(
            bx,
            center_y - HEADER_BTN_SIZE * 0.5,
            HEADER_BTN_SIZE,
            HEADER_BTN_SIZE,
        );
        let is_active = matches!(target, HitTarget::TogglePin) && ctx.settings.pinned_expanded;
        let is_hovered = ctx.hovered_target == Some(&target);
        let bg = if is_active {
            palette.control_active_bg
        } else if is_hovered {
            palette.control_active_bg.mul_alpha(0.75)
        } else {
            palette.control_bg
        };
        if let Some(p) = build_rounded_rect_path(br, 6.0) {
            fill_solid(pixmap, &p, bg.mul_alpha(alpha), scale);
        }

        let cx = br.mid_x();
        let cy = br.mid_y();
        match target {
            HitTarget::CycleStyle => {
                let col = if style_mode == HudStyleMode::Aurora {
                    Rgba::rgb(0.43, 0.91, 0.72)
                } else if style_mode == HudStyleMode::Frameless {
                    palette.primary_text
                } else {
                    palette.secondary_text
                };
                draw_style_icon(
                    pixmap,
                    style_mode,
                    cx,
                    cy,
                    10.5,
                    col.mul_alpha(alpha),
                    scale,
                );
            }
            HitTarget::CycleTheme => {
                if let Some(c) = circle_path(cx, cy, 4.4) {
                    fill_solid(pixmap, &c, palette.swatch_color.mul_alpha(alpha), scale);
                    stroke_solid(
                        pixmap,
                        &c,
                        palette.primary_text.mul_alpha(0.32 * alpha),
                        0.7,
                        LineCap::Round,
                        scale,
                    );
                }
            }
            HitTarget::CycleCollapsed => {
                draw_collapsed_style_icon(
                    pixmap,
                    ctx.collapsed_style,
                    cx,
                    cy,
                    10.5,
                    palette.secondary_text.mul_alpha(alpha),
                    scale,
                );
            }
            HitTarget::TogglePin => {
                let col = if ctx.settings.pinned_expanded {
                    palette.primary_text
                } else {
                    palette.secondary_text
                };
                draw_pin_icon(
                    pixmap,
                    cx,
                    cy,
                    10.5,
                    ctx.settings.pinned_expanded,
                    col.mul_alpha(alpha),
                    scale,
                );
            }
            HitTarget::HideHud => {
                draw_xmark(
                    pixmap,
                    cx,
                    cy,
                    8.5,
                    1.45,
                    palette.tertiary_text.mul_alpha(alpha),
                    scale,
                );
            }
            _ => {}
        }

        if ctx.interactive {
            hit_map.push(to_canvas(br, canvas_offset), target);
        }
        bx += HEADER_BTN_SIZE + spacing;
    }
}

/// Renders a single `SessionCardRow`:
/// - 2-line active/error card (`GlassProgressWash`, `SessionStatusGlyph`, title, `StageMilestoneCapsules`/`待确认`/`跳转中…`, statusLine, elapsed badge)
/// - 1-line compact completed/canceled/idle card with per-row `×` dismiss circle button.
#[allow(clippy::too_many_arguments)]
fn draw_session_card_row(
    pixmap: &mut Pixmap,
    rect: RectF,
    canvas_offset: (f32, f32),
    session: &SessionSnapshot,
    palette: &ThemePalette,
    style_mode: HudStyleMode,
    is_standalone: bool,
    ctx: &ExpandedRenderContext<'_>,
    text: &mut TextEngine,
    hit_map: &mut HitMap,
    alpha: f32,
    scale: f32,
) {
    let is_active = session.phase.is_active();
    let is_waiting = session.phase == SessionPhase::Waiting;
    let is_error = session.phase == SessionPhase::Error;
    let is_jumping = ctx.jumping_session_id == Some(session.id.as_str());
    let is_row_hovered = matches!(
        ctx.hovered_target,
        Some(HitTarget::JumpSession(id)) if id == &session.id
    );

    let radius: f32 = if is_standalone {
        16.0
    } else if style_mode == HudStyleMode::Aurora {
        13.0
    } else {
        12.0
    };

    if is_standalone {
        draw_soft_shadow(
            pixmap,
            scale,
            Rgba::black(0.24 * alpha),
            9.0,
            0.0,
            4.0,
            |e| build_rounded_rect_path(rect.inset(-e, -e), radius + e),
        );
    }

    let Some(card_path) = build_rounded_rect_path(rect, radius) else {
        return;
    };

    if is_standalone {
        let tint = if is_active {
            ctx.tint_alpha
        } else {
            ctx.tint_alpha * 0.88
        };
        fill_vector_glass(
            pixmap,
            &card_path,
            rect,
            palette.glass_gradient,
            palette.is_light,
            ctx.blur_alpha,
            tint,
            None,
            alpha,
            scale,
        );
        if is_waiting {
            fill_solid(
                pixmap,
                &card_path,
                palette.waiting_card_fill.mul_alpha(alpha),
                scale,
            );
        } else if is_row_hovered {
            let hover_a = if palette.is_light { 0.20 } else { 0.06 };
            fill_solid(pixmap, &card_path, Rgba::white(hover_a * alpha), scale);
        }
    } else {
        let row_fill = if is_jumping {
            palette.control_active_bg
        } else if is_waiting {
            if is_row_hovered {
                palette.waiting_card_fill.mul_alpha(1.25)
            } else {
                palette.waiting_card_fill
            }
        } else if style_mode == HudStyleMode::Aurora {
            let a = match (is_row_hovered, is_active) {
                (true, true) => 0.14,
                (true, false) => 0.09,
                (false, true) => 0.09,
                (false, false) => 0.05,
            };
            Rgba::white(a)
        } else if is_active {
            if is_row_hovered {
                palette.active_card_hover_fill
            } else {
                palette.active_card_fill
            }
        } else if is_row_hovered {
            palette.done_card_hover_fill
        } else {
            palette.done_card_fill
        };
        fill_solid(pixmap, &card_path, row_fill.mul_alpha(alpha), scale);
    }

    if is_active && style_mode != HudStyleMode::Aurora {
        draw_glass_progress_wash(
            pixmap,
            rect,
            &card_path,
            session,
            palette,
            ctx.now,
            ctx.anim_time_secs,
            alpha,
            scale,
        );
    }

    if let Some(border_path) = build_rounded_rect_path(rect.inset(0.45, 0.45), radius - 0.45) {
        if is_standalone && !is_waiting && !is_jumping {
            stroke_linear_gradient(
                pixmap,
                &border_path,
                rect,
                [
                    palette.outer_border[0].mul_alpha(alpha),
                    palette.outer_border[1].mul_alpha(alpha),
                ],
                1.0,
                scale,
            );
        } else {
            let border_col = if is_jumping {
                palette.ring_color(SessionPhase::Thinking).with_alpha(0.65)
            } else if is_waiting {
                palette.waiting_card_border
            } else if style_mode == HudStyleMode::Aurora {
                Rgba::white(if is_row_hovered {
                    0.24
                } else if is_active {
                    0.16
                } else {
                    0.08
                })
            } else if is_active {
                if is_row_hovered {
                    Rgba::white(if palette.is_light { 0.95 } else { 0.28 })
                } else {
                    palette.active_card_border
                }
            } else if is_row_hovered {
                Rgba::white(if palette.is_light { 0.75 } else { 0.14 })
            } else {
                Rgba::white(if palette.is_light { 0.45 } else { 0.05 })
            };
            stroke_solid(
                pixmap,
                &border_path,
                border_col.mul_alpha(alpha),
                if is_standalone { 1.0 } else { 0.8 },
                LineCap::Round,
                scale,
            );
        }
    }

    // Register card jump target FIRST so per-row dismiss button (pushed after) has higher hit priority!
    if ctx.interactive {
        hit_map.push(
            to_canvas(rect, canvas_offset),
            HitTarget::JumpSession(session.id.clone()),
        );
    }

    let h_pad = if is_standalone { 13.0 } else { 11.0 };
    let content_x = rect.x + h_pad;
    let content_right = rect.max_x() - h_pad;

    if is_active || is_error {
        let row1_y = rect.y + 19.0;
        let row2_y = rect.max_y() - 16.5;

        draw_session_status_glyph(
            pixmap,
            content_x + 9.0,
            row1_y,
            session.phase,
            palette,
            style_mode,
            ctx.anim_time_secs,
            alpha,
            scale,
        );

        let right1_w = if is_jumping {
            let w = text.draw_text_centered_y(
                pixmap,
                "跳转中…",
                content_right,
                row1_y,
                None,
                10.0,
                FontStyle::UiSemibold,
                palette.ring_color(SessionPhase::Thinking).mul_alpha(alpha),
                TextAlign::Right,
                Some(rect),
                scale,
            );
            w + 8.0
        } else if is_waiting {
            let w = text.draw_text_centered_y(
                pixmap,
                "待确认",
                content_right,
                row1_y,
                None,
                10.0,
                FontStyle::UiBold,
                palette.waiting_title_accent.mul_alpha(alpha),
                TextAlign::Right,
                Some(rect),
                scale,
            );
            w + 8.0
        } else if is_active {
            draw_stage_milestone_capsules(
                pixmap,
                content_right,
                row1_y,
                session,
                palette,
                style_mode,
                ctx.pulse_tick,
                alpha,
                scale,
            );
            measure_stage_milestone_capsules(session) + 8.0
        } else if is_error {
            24.0
        } else {
            0.0
        };

        let title_x = content_x + 25.0;
        text.draw_text_centered_y(
            pixmap,
            &session.primary_title(),
            title_x,
            row1_y,
            Some((content_right - title_x - right1_w).max(24.0)),
            12.5,
            FontStyle::UiSemibold,
            palette.primary_text.mul_alpha(alpha),
            TextAlign::Left,
            Some(rect),
            scale,
        );

        let badge = session.primary_time_badge(ctx.now);
        let badge_col = if style_mode == HudStyleMode::Aurora {
            Rgba::rgb(0.65, 0.95, 0.84)
        } else {
            palette.tertiary_text
        };
        let badge_w = text.draw_text_centered_y(
            pixmap,
            &badge,
            content_right,
            row2_y,
            None,
            10.5,
            FontStyle::MonoMedium,
            badge_col.mul_alpha(alpha),
            TextAlign::Right,
            Some(rect),
            scale,
        );

        let status_line = if let Some(ts) = &session.task_stats {
            if !ts.current_item.is_empty() && session.phase == SessionPhase::Thinking {
                ts.current_item.clone()
            } else if session.detail_text.is_empty() {
                session.phase.badge_text().to_string()
            } else {
                session.detail_text.clone()
            }
        } else if session.detail_text.is_empty() {
            session.phase.badge_text().to_string()
        } else {
            session.detail_text.clone()
        };
        let status_col = if is_waiting {
            palette.waiting_detail_color
        } else if is_error {
            palette.ring_color(SessionPhase::Error)
        } else {
            palette.secondary_text
        };
        text.draw_text_centered_y(
            pixmap,
            &status_line,
            title_x,
            row2_y,
            Some((content_right - title_x - badge_w - 8.0).max(24.0)),
            11.0,
            FontStyle::UiRegular,
            status_col.mul_alpha(alpha),
            TextAlign::Left,
            Some(rect),
            scale,
        );

        // Error rows are non-active and dismissible in Swift (`onDismiss: session.phase.isActive ? nil : ...`)
        if is_error {
            draw_dismiss_button(
                pixmap,
                rect,
                row1_y,
                canvas_offset,
                session,
                palette,
                is_standalone,
                ctx,
                hit_map,
                alpha,
                scale,
            );
        }
    } else {
        // 1-line compact completed/canceled/idle row with per-row × dismiss button
        let cy = rect.mid_y();
        draw_session_status_glyph(
            pixmap,
            content_x + 9.0,
            cy,
            session.phase,
            palette,
            style_mode,
            ctx.anim_time_secs,
            alpha,
            scale,
        );

        let dismiss_pad = 22.0f32;
        let badge = session.primary_time_badge(ctx.now);
        let badge_w = text.draw_text_centered_y(
            pixmap,
            &badge,
            content_right - dismiss_pad,
            cy,
            None,
            10.5,
            FontStyle::MonoRegular,
            palette.tertiary_text.mul_alpha(alpha),
            TextAlign::Right,
            Some(rect),
            scale,
        );

        let title_x = content_x + 27.0;
        text.draw_text_centered_y(
            pixmap,
            &session.primary_title(),
            title_x,
            cy,
            Some((content_right - dismiss_pad - badge_w - 8.0 - title_x).max(20.0)),
            12.0,
            FontStyle::UiMedium,
            palette.secondary_text.mul_alpha(alpha),
            TextAlign::Left,
            Some(rect),
            scale,
        );

        draw_dismiss_button(
            pixmap,
            rect,
            cy,
            canvas_offset,
            session,
            palette,
            is_standalone,
            ctx,
            hit_map,
            alpha,
            scale,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dismiss_button(
    pixmap: &mut Pixmap,
    row_rect: RectF,
    center_y: f32,
    canvas_offset: (f32, f32),
    session: &SessionSnapshot,
    palette: &ThemePalette,
    is_standalone: bool,
    ctx: &ExpandedRenderContext<'_>,
    hit_map: &mut HitMap,
    alpha: f32,
    scale: f32,
) {
    let trailing = if is_standalone { 10.0 } else { 8.0 };
    let btn_rect = RectF::new(
        row_rect.max_x() - trailing - 18.0,
        center_y - 9.0,
        18.0,
        18.0,
    );
    let hovered = matches!(
        ctx.hovered_target,
        Some(HitTarget::DismissSession(id)) if id == &session.id
    );
    let bg = if hovered {
        palette.control_active_bg
    } else {
        palette.control_bg
    };
    if let Some(c) = circle_path(btn_rect.mid_x(), btn_rect.mid_y(), 9.0) {
        fill_solid(pixmap, &c, bg.mul_alpha(alpha), scale);
    }
    draw_xmark(
        pixmap,
        btn_rect.mid_x(),
        btn_rect.mid_y(),
        7.5,
        1.35,
        palette.tertiary_text.mul_alpha(alpha),
        scale,
    );
    if ctx.interactive {
        hit_map.push(
            to_canvas(btn_rect, canvas_offset),
            HitTarget::DismissSession(session.id.clone()),
        );
    }
}
