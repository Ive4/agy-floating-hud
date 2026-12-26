//! Full 1:1 vector layout & rendering for ALL 12 collapsed styles:
//! `e05`, `island`, `e01`–`e04`, `e06`–`e10`, and `capsule`.

use hud_core::{
    DateTime, FlashBanner, HudCollapsedStyle, HudStyleMode, HudTheme, NotchScreenMetrics, RectF,
    SessionPhase, SessionSnapshot, Utc,
};
use tiny_skia::{LineCap, Path, Pixmap};

use crate::palette::{
    beacon_surface_colors, build_rounded_rect_path, draw_soft_shadow, fill_linear_gradient,
    fill_solid, fill_vector_glass, stroke_linear_gradient, stroke_solid, BeaconVariant, Rgba,
    ThemePalette,
};
use crate::shapes::{
    arc_path, capsule_path, circle_path, draw_beacon_mini_active_glyph, draw_checkmark,
    draw_glass_progress_wash, draw_living_aurora_mesh, draw_orbit_dot, draw_session_status_glyph,
    draw_stage_milestone_capsules, draw_starburst, measure_stage_milestone_capsules,
    notch_meniscus_path, notch_meniscus_rim_path,
};
use crate::scene::GpuStarOverlay;
use crate::text::{FontStyle, TextAlign, TextEngine};

/// Shared rendering inputs for any collapsed beacon.
pub struct BeaconRenderContext<'a> {
    pub primary_session: Option<&'a SessionSnapshot>,
    pub active_count: usize,
    pub waiting_count: usize,
    pub clearable_count: usize,
    pub palette: ThemePalette,
    pub style_mode: HudStyleMode,
    pub blur_alpha: f32,
    pub tint_alpha: f32,
    pub needs_attention: bool,
    pub attention_color: Rgba,
    pub flash_banner: Option<&'a FlashBanner>,
    pub now: DateTime<Utc>,
    pub anim_time_secs: f64,
    pub pulse_tick: bool,
    pub done_pop_scale: f32,
    pub is_hover_arming: bool,
    pub notch: NotchScreenMetrics,
    pub alpha_mul: f32,
    pub draw_backdrop: bool,
    pub skip_active_star: bool,
}

/// Computes exact logical `(width, height)` for any of the 12 collapsed styles.
pub fn measure_beacon(
    style: HudCollapsedStyle,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
) -> (f32, f32) {
    match style {
        HudCollapsedStyle::E05 => {
            let shoulder = 10.0f32;
            if ctx.notch.has_hardware_notch {
                let notch_bridge_w = ((ctx.notch.notch_width + 8.0) / 2.0).ceil() * 2.0;
                let ear_w = 60.0f32;
                let body_w = notch_bridge_w + ear_w * 2.0;
                let h = ctx
                    .notch
                    .menu_bar_height
                    .max(ctx.notch.notch_height + 4.0)
                    .max(36.0);
                (body_w + shoulder * 2.0, h)
            } else {
                (164.0 + shoulder * 2.0, 32.0)
            }
        }
        HudCollapsedStyle::Island => {
            let active = ctx.active_count;
            let done = ctx.clearable_count;
            let active_str = active.to_string();
            let done_str = done.to_string();
            let (aw, _) = text.measure_text(&active_str, 11.5, FontStyle::MonoBold);
            let (dw, _) = text.measure_text(&done_str, 11.0, FontStyle::MonoBold);

            let eq_w = if active > 0 { 10.6 + 5.5 } else { 0.0 };
            let left_w = 12.0 + 5.5 + eq_w + aw;
            let mid_w = if let Some(s) = ctx.primary_session {
                if active > 0 {
                    let badge = s.primary_time_badge(ctx.now);
                    text.measure_text(&badge, 9.5, FontStyle::MonoMedium).0
                } else {
                    14.0
                }
            } else {
                14.0
            };
            let right_w = (7.5 * 2.0) + 8.5 + 3.0 + dw;
            let total_w = (13.0 + left_w + 11.0 + mid_w + 11.0 + right_w + 8.0).max(134.0);
            (total_w, 34.0)
        }
        HudCollapsedStyle::E01 => {
            let active = ctx.active_count;
            let done = ctx.clearable_count;
            let mut total_w = 0.0f32;
            let show_left = active > 0 || done == 0;
            if show_left {
                let inner_w = if active > 0 {
                    let (aw, _) = text.measure_text(&active.to_string(), 11.5, FontStyle::MonoBold);
                    let badge_w = ctx
                        .primary_session
                        .map(|s| {
                            5.5 + text
                                .measure_text(
                                    &s.primary_time_badge(ctx.now),
                                    10.0,
                                    FontStyle::MonoMedium,
                                )
                                .0
                        })
                        .unwrap_or(0.0);
                    12.0 + 5.5 + aw + badge_w
                } else {
                    let (idle_w, _) = text.measure_text("待命", 10.5, FontStyle::UiSemibold);
                    12.0 + 5.5 + idle_w
                };
                total_w += inner_w + 20.0;
            }
            if done > 0 {
                if show_left {
                    total_w += 5.0;
                }
                let (dw, _) = text.measure_text(&done.to_string(), 11.5, FontStyle::MonoBold);
                total_w += 19.0 + 9.5 + 3.5 + dw;
            }
            (total_w.max(46.0), 32.0)
        }
        HudCollapsedStyle::E02 => (58.0, 54.0),
        HudCollapsedStyle::E03 => (40.0, 84.0),
        HudCollapsedStyle::E04 => (52.0, 52.0),
        HudCollapsedStyle::E06 => {
            let slots = (ctx.active_count + ctx.clearable_count).clamp(5, 6);
            let led_w = slots as f32 * 5.0 + (slots - 1) as f32 * 5.0;
            let label = format!("RUN {}  OK {}", ctx.active_count, ctx.clearable_count);
            let (tw, _) = text.measure_text(&label, 8.5, FontStyle::MonoBold);
            ((led_w.max(tw) + 18.0).max(74.0), 42.0)
        }
        HudCollapsedStyle::E07 => (37.0 * 2.0 + 4.0 + 9.0, 32.0 + 9.0 + 3.0),
        HudCollapsedStyle::E08 => (54.0, 54.0),
        HudCollapsedStyle::E09 => {
            let (aw, _) =
                text.measure_text(&ctx.active_count.to_string(), 9.0, FontStyle::MonoBold);
            let (dw, _) =
                text.measure_text(&ctx.clearable_count.to_string(), 9.0, FontStyle::MonoBold);
            let pill_w = (13.0 + 9.0 + 3.0 + aw.max(dw)).max(34.0);
            (34.0 + 5.0 + pill_w, 34.0)
        }
        HudCollapsedStyle::E10 => (104.0, 36.0),
        HudCollapsedStyle::Capsule => {
            let h = if ctx.flash_banner.is_none() && ctx.primary_session.is_some() {
                50.0
            } else {
                40.0
            };
            (316.0, h)
        }
    }
}

/// Renders the chosen collapsed style inside `rect` (in pixmap-local logical coordinates).
pub fn draw_beacon(
    pixmap: &mut Pixmap,
    style: HudCollapsedStyle,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let _ = draw_beacon_with_overlay(pixmap, style, rect, ctx, text, scale);
}

/// Renders the chosen collapsed style and optionally returns a GPU starburst overlay descriptor
/// in pixmap-local logical coordinates when `ctx.skip_active_star` is enabled.
pub(crate) fn draw_beacon_with_overlay(
    pixmap: &mut Pixmap,
    style: HudCollapsedStyle,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) -> Option<GpuStarOverlay> {
    if ctx.alpha_mul <= 0.002 {
        return None;
    }
    match style {
        HudCollapsedStyle::E05 => draw_e05_notch_wings(pixmap, rect, ctx, text, scale),
        HudCollapsedStyle::Island => {
            draw_island_pill(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::E01 => draw_e01_twin_pods(pixmap, rect, ctx, text, scale),
        HudCollapsedStyle::E02 => {
            draw_e02_dual_ring_watch(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::E03 => {
            draw_e03_hourglass_totem(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::E04 => {
            draw_e04_galaxy_orb(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::E06 => {
            draw_e06_blade_rack(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::E07 => {
            draw_e07_macro_pad(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::E08 => {
            draw_e08_sonar_scope(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::E09 => {
            draw_e09_bead_cluster(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::E10 => {
            draw_e10_ledger_bar(pixmap, rect, ctx, text, scale);
            None
        }
        HudCollapsedStyle::Capsule => {
            draw_classic_capsule(pixmap, rect, ctx, text, scale);
            None
        }
    }
}

/// Helper implementing `BeaconSurfaceModifier` for arbitrary path shapes (rounded rect, capsule, circle).
#[allow(clippy::too_many_arguments)]
fn draw_beacon_surface(
    pixmap: &mut Pixmap,
    rect: RectF,
    path: &Path,
    inset_border_path: Option<&Path>,
    shadow_builder: impl Fn(f32) -> Option<Path>,
    ctx: &BeaconRenderContext<'_>,
    variant: BeaconVariant,
    scale: f32,
) {
    let solid_tint = ctx.tint_alpha.max(0.88);
    let solid_blur = ctx.blur_alpha.max(0.88);
    let (fill_colors, border_colors, line_w) =
        beacon_surface_colors(&ctx.palette, ctx.style_mode, variant);

    // Subtle lift shadow
    draw_soft_shadow(
        pixmap,
        scale,
        Rgba::black(0.22 * ctx.alpha_mul),
        6.0,
        0.0,
        2.5,
        shadow_builder,
    );

    if variant == BeaconVariant::Primary && ctx.style_mode == HudStyleMode::Aurora {
        draw_living_aurora_mesh(
            pixmap,
            rect,
            path,
            ctx.active_count > 0,
            ctx.anim_time_secs,
            0.86 * ctx.alpha_mul,
            scale,
        );
    } else {
        fill_vector_glass(
            pixmap,
            path,
            rect,
            fill_colors,
            ctx.palette.is_light,
            solid_blur,
            solid_tint,
            None,
            ctx.alpha_mul,
            scale,
        );
    }

    let stroke_path = inset_border_path.unwrap_or(path);
    stroke_linear_gradient(
        pixmap,
        stroke_path,
        rect,
        [
            border_colors[0].mul_alpha(ctx.alpha_mul),
            border_colors[1].mul_alpha(ctx.alpha_mul),
        ],
        line_w,
        scale,
    );
}

/// E05 · 灵动岛 · 刘海原生融黑 (Hardware-notch ears + camera cutout bridge OR flush top-edge meniscus chin).
fn draw_e05_notch_wings(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) -> Option<GpuStarOverlay> {
    let shoulder = 10.0f32;
    let bottom_r = 14.0f32;
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let arming = ctx.is_hover_arming;
    let cosmos = ThemePalette::for_theme(HudTheme::Cosmos);

    if ctx.draw_backdrop {
        if arming {
            draw_soft_shadow(
                pixmap,
                scale,
                Rgba::new(0.45, 0.64, 1.00, 0.45 * ctx.alpha_mul),
                6.0,
                0.0,
                2.0,
                |e| {
                    notch_meniscus_path(
                        RectF::new(
                            rect.x - e * 0.5,
                            rect.y,
                            rect.width + e,
                            rect.height + e * 0.6,
                        ),
                        shoulder,
                        bottom_r,
                    )
                },
            );
        } else {
            draw_soft_shadow(
                pixmap,
                scale,
                Rgba::black(0.22 * ctx.alpha_mul),
                5.0,
                0.0,
                2.0,
                |e| {
                    notch_meniscus_path(
                        RectF::new(
                            rect.x - e * 0.5,
                            rect.y,
                            rect.width + e,
                            rect.height + e * 0.6,
                        ),
                        shoulder,
                        bottom_r,
                    )
                },
            );
        }

        if let Some(bg_path) = notch_meniscus_path(rect, shoulder, bottom_r) {
            fill_solid(pixmap, &bg_path, Rgba::black(ctx.alpha_mul), scale);
        }

        let rim_color = if arming {
            Rgba::new(0.51, 0.69, 1.00, 0.76)
        } else if waiting {
            Rgba::new(1.00, 0.78, 0.22, 0.66)
        } else {
            Rgba::white(0.17)
        };
        if let Some(rim_path) = notch_meniscus_rim_path(rect.inset(0.45, 0.0), shoulder, bottom_r) {
            stroke_solid(
                pixmap,
                &rim_path,
                rim_color.mul_alpha(ctx.alpha_mul),
                if arming { 1.25 } else { 0.90 },
                LineCap::Round,
                scale,
            );
        }
    }

    let body_x = rect.x + shoulder;
    let body_w = (rect.width - shoulder * 2.0).max(20.0);
    let cy = rect.mid_y() - 0.5;

    let active_text_color = if waiting {
        Rgba::rgb(1.00, 0.84, 0.32)
    } else if active > 0 {
        Rgba::rgb(0.78, 0.88, 1.00)
    } else {
        Rgba::white(0.52)
    };
    let done_check_col = Rgba::rgb(0.28, 0.90, 0.64);
    let done_text_col = if done > 0 {
        Rgba::rgb(0.56, 0.96, 0.76)
    } else {
        Rgba::white(0.48)
    };

    let mut star_overlay = None;
    if ctx.notch.has_hardware_notch {
        let notch_bridge_w = ((ctx.notch.notch_width + 8.0) / 2.0).ceil() * 2.0;
        let side_w = ((body_w - notch_bridge_w) * 0.5).max(40.0);

        // Left Active Ear
        let left_cx = body_x + 15.0 + 5.75;
        if active > 0 && !waiting && ctx.skip_active_star {
            star_overlay = Some(GpuStarOverlay {
                canvas_cx: left_cx,
                canvas_cy: cy,
                size: 11.5,
                color: cosmos.swatch_color.with_alpha(ctx.alpha_mul),
            });
        } else {
            draw_beacon_mini_active_glyph(
                pixmap,
                left_cx,
                cy,
                11.5,
                active > 0,
                waiting,
                &cosmos,
                ctx.anim_time_secs,
                ctx.alpha_mul,
                scale,
            );
        }
        text.draw_text_centered_y(
            pixmap,
            &active.to_string(),
            left_cx + 10.25,
            cy,
            Some(side_w - 28.0),
            11.5,
            FontStyle::MonoBold,
            active_text_color.mul_alpha(ctx.alpha_mul),
            TextAlign::Left,
            Some(rect),
            scale,
        );

        // Right Completed Ear
        let right_end = body_x + body_w - 15.0;
        let done_str = done.to_string();
        let (dw, _) = text.measure_text(&done_str, 11.5 * ctx.done_pop_scale, FontStyle::MonoBold);
        text.draw_text_centered_y(
            pixmap,
            &done_str,
            right_end,
            cy,
            None,
            11.5 * ctx.done_pop_scale,
            FontStyle::MonoBold,
            done_text_col.mul_alpha(ctx.alpha_mul),
            TextAlign::Right,
            Some(rect),
            scale,
        );
        draw_checkmark(
            pixmap,
            right_end - dw - 8.5 * ctx.done_pop_scale,
            cy,
            8.8 * ctx.done_pop_scale,
            1.9,
            done_check_col.mul_alpha(ctx.alpha_mul),
            scale,
        );
    } else {
        // Non-Notch Display: Flush Top-Edge Meniscus Chin
        let mid_x = rect.mid_x();
        // Center 1x11 divider
        if let Some(div) =
            build_rounded_rect_path(RectF::new(mid_x - 0.5, cy - 5.5, 1.0, 11.0), 0.5)
        {
            fill_solid(pixmap, &div, Rgba::white(0.16 * ctx.alpha_mul), scale);
        }

        // Left active cluster
        let active_str = active.to_string();
        let (aw, _) = text.measure_text(&active_str, 11.5, FontStyle::MonoBold);
        let left_right = mid_x - 12.0;
        text.draw_text_centered_y(
            pixmap,
            &active_str,
            left_right,
            cy,
            None,
            11.5,
            FontStyle::MonoBold,
            active_text_color.mul_alpha(ctx.alpha_mul),
            TextAlign::Right,
            Some(rect),
            scale,
        );
        let star_cx = left_right - aw - 10.25;
        if active > 0 && !waiting && ctx.skip_active_star {
            star_overlay = Some(GpuStarOverlay {
                canvas_cx: star_cx,
                canvas_cy: cy,
                size: 11.5,
                color: cosmos.swatch_color.with_alpha(ctx.alpha_mul),
            });
        } else {
            draw_beacon_mini_active_glyph(
                pixmap,
                star_cx,
                cy,
                11.5,
                active > 0,
                waiting,
                &cosmos,
                ctx.anim_time_secs,
                ctx.alpha_mul,
                scale,
            );
        }

        // Right done cluster
        let right_left = mid_x + 12.0;
        draw_checkmark(
            pixmap,
            right_left + 4.5 * ctx.done_pop_scale,
            cy,
            8.8 * ctx.done_pop_scale,
            1.9,
            done_check_col.mul_alpha(ctx.alpha_mul),
            scale,
        );
        text.draw_text_centered_y(
            pixmap,
            &done.to_string(),
            right_left + 12.5 * ctx.done_pop_scale,
            cy,
            None,
            11.5 * ctx.done_pop_scale,
            FontStyle::MonoBold,
            done_text_col.mul_alpha(ctx.alpha_mul),
            TextAlign::Left,
            Some(rect),
            scale,
        );
    }
    star_overlay
}

/// Island · 悬浮黑曜胶囊 (Obsidian Pill + Starburst + 3-Bar Equalizer + Timer + Emerald Done Pill).
fn draw_island_pill(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let accent_blue = Rgba::rgb(0.51, 0.69, 1.00);
    let emerald_fg = Rgba::rgb(0.36, 0.93, 0.69);
    let cosmos = ThemePalette::for_theme(HudTheme::Cosmos);

    if ctx.draw_backdrop {
        draw_soft_shadow(
            pixmap,
            scale,
            Rgba::black(0.28 * ctx.alpha_mul),
            6.0,
            0.0,
            3.0,
            |e| capsule_path(rect.inset(-e, -e)),
        );

        if let Some(pill) = capsule_path(rect) {
            fill_solid(
                pixmap,
                &pill,
                Rgba::new(0.025, 0.035, 0.06, ctx.alpha_mul),
                scale,
            );
        }

        let rim_color = if ctx.is_hover_arming {
            accent_blue.with_alpha(0.78)
        } else if waiting {
            Rgba::new(1.00, 0.78, 0.22, 0.68)
        } else {
            Rgba::white(0.20)
        };
        if let Some(rim) = capsule_path(rect.inset(0.5, 0.5)) {
            stroke_solid(
                pixmap,
                &rim,
                rim_color.mul_alpha(ctx.alpha_mul),
                0.95,
                LineCap::Round,
                scale,
            );
        }
    }

    let cy = rect.mid_y();
    let mut x = rect.x + 13.0;

    // 1. Breathing Starburst / Waiting `!`
    draw_beacon_mini_active_glyph(
        pixmap,
        x + 6.0,
        cy,
        12.0,
        active > 0,
        waiting,
        &cosmos,
        ctx.anim_time_secs,
        ctx.alpha_mul,
        scale,
    );
    x += 12.0 + 5.5;

    // 2. 3-Bar Animated Equalizer when active > 0
    if active > 0 {
        let bar_col = if waiting {
            Rgba::rgb(1.00, 0.82, 0.28)
        } else {
            accent_blue
        };
        for i in 0..3 {
            let phase = ctx.anim_time_secs * 4.2 + i as f64 * 1.3;
            let bar_h = (4.5 + 7.5 * (0.5 + 0.5 * phase.sin())) as f32;
            let br = RectF::new(x + i as f32 * 4.2, cy - bar_h * 0.5, 2.2, bar_h);
            if let Some(p) = capsule_path(br) {
                fill_solid(pixmap, &p, bar_col.mul_alpha(ctx.alpha_mul), scale);
            }
        }
        x += 10.6 + 5.5;
    }

    // 3. Active Count
    let active_str = active.to_string();
    let aw = text.draw_text_centered_y(
        pixmap,
        &active_str,
        x,
        cy,
        None,
        11.5,
        FontStyle::MonoBold,
        if active > 0 {
            Rgba::white(ctx.alpha_mul)
        } else {
            Rgba::white(0.50 * ctx.alpha_mul)
        },
        TextAlign::Left,
        Some(rect),
        scale,
    );
    x += aw + 11.0;

    // 4. Right Emerald Done Pill (anchored from trailing edge)
    let done_str = done.to_string();
    let (dw, _) = text.measure_text(&done_str, 11.0, FontStyle::MonoBold);
    let badge_w = (7.5 * 2.0 + 8.5 + 3.0 + dw) * ctx.done_pop_scale;
    let badge_h = 20.0 * ctx.done_pop_scale;
    let badge_rect = RectF::new(
        rect.max_x() - 8.0 - badge_w,
        cy - badge_h * 0.5,
        badge_w,
        badge_h,
    );

    if let Some(bp) = capsule_path(badge_rect) {
        let bg_a = if done > 0 { 0.92 } else { 0.35 };
        fill_solid(
            pixmap,
            &bp,
            Rgba::new(0.08, 0.24, 0.20, bg_a * ctx.alpha_mul),
            scale,
        );
    }
    draw_checkmark(
        pixmap,
        badge_rect.x + 7.5 * ctx.done_pop_scale + 4.2 * ctx.done_pop_scale,
        cy,
        8.2 * ctx.done_pop_scale,
        1.8,
        emerald_fg.mul_alpha(ctx.alpha_mul),
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &done_str,
        badge_rect.max_x() - 7.5 * ctx.done_pop_scale,
        cy,
        None,
        11.0 * ctx.done_pop_scale,
        FontStyle::MonoBold,
        if done > 0 {
            emerald_fg.mul_alpha(ctx.alpha_mul)
        } else {
            Rgba::white(0.45 * ctx.alpha_mul)
        },
        TextAlign::Right,
        Some(rect),
        scale,
    );

    // 5. Center Elapsed Timer (when active > 0)
    if let Some(s) = ctx.primary_session {
        if active > 0 {
            let avail_w = (badge_rect.x - 8.0 - x).max(10.0);
            let badge = s.primary_time_badge(ctx.now);
            text.draw_text_centered_y(
                pixmap,
                &badge,
                x,
                cy,
                Some(avail_w),
                9.5,
                FontStyle::MonoMedium,
                Rgba::white(0.55 * ctx.alpha_mul),
                TextAlign::Left,
                Some(rect),
                scale,
            );
        }
    }
}

/// E01 · 磁吸双子微舱 (Left Pod: Active + Timer · Right Pod: Completed Emerald Check).
fn draw_e01_twin_pods(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) -> Option<GpuStarOverlay> {
    let mut star_overlay = None;
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let emerald_fg = ctx.palette.beacon_emerald_fg();
    let show_left = active > 0 || done == 0;
    let mut cursor_x = rect.x;
    let cy = rect.mid_y();

    if show_left {
        let right_pod_w = if done > 0 {
            let (dw, _) = text.measure_text(&done.to_string(), 11.5, FontStyle::MonoBold);
            19.0 + 9.5 + 3.5 + dw + 5.0
        } else {
            0.0
        };
        let left_w = (rect.width - right_pod_w).max(46.0);
        let left_rect = RectF::new(cursor_x, rect.y, left_w, rect.height);
        if let Some(path) = capsule_path(left_rect) {
            let inset = capsule_path(left_rect.inset(0.5, 0.5));
            draw_beacon_surface(
                pixmap,
                left_rect,
                &path,
                inset.as_ref(),
                |e| capsule_path(left_rect.inset(-e, -e)),
                ctx,
                if waiting {
                    BeaconVariant::Amber
                } else {
                    BeaconVariant::Primary
                },
                scale,
            );
        }

        let mut ix = left_rect.x + 10.0;
        if active > 0 && !waiting && ctx.skip_active_star {
            star_overlay = Some(GpuStarOverlay {
                canvas_cx: ix + 6.0,
                canvas_cy: cy,
                size: 12.0,
                color: ctx.palette.swatch_color.with_alpha(ctx.alpha_mul),
            });
        } else {
            draw_beacon_mini_active_glyph(
                pixmap,
                ix + 6.0,
                cy,
                12.0,
                active > 0,
                waiting,
                &ctx.palette,
                ctx.anim_time_secs,
                ctx.alpha_mul,
                scale,
            );
        }
        ix += 12.0 + 5.5;

        if active > 0 {
            let aw = text.draw_text_centered_y(
                pixmap,
                &active.to_string(),
                ix,
                cy,
                None,
                11.5,
                FontStyle::MonoBold,
                ctx.palette.primary_text.mul_alpha(ctx.alpha_mul),
                TextAlign::Left,
                Some(left_rect),
                scale,
            );
            ix += aw + 5.5;
            if let Some(s) = ctx.primary_session {
                let badge = s.primary_time_badge(ctx.now);
                text.draw_text_centered_y(
                    pixmap,
                    &badge,
                    ix,
                    cy,
                    Some((left_rect.max_x() - 8.0 - ix).max(8.0)),
                    10.0,
                    FontStyle::MonoMedium,
                    ctx.palette.secondary_text.mul_alpha(0.85 * ctx.alpha_mul),
                    TextAlign::Left,
                    Some(left_rect),
                    scale,
                );
            }
        } else {
            text.draw_text_centered_y(
                pixmap,
                "待命",
                ix,
                cy,
                Some((left_rect.max_x() - 8.0 - ix).max(8.0)),
                10.5,
                FontStyle::UiSemibold,
                ctx.palette.secondary_text.mul_alpha(ctx.alpha_mul),
                TextAlign::Left,
                Some(left_rect),
                scale,
            );
        }

        cursor_x = left_rect.max_x() + 5.0;
    }

    if done > 0 {
        let base_w = (rect.max_x() - cursor_x).max(34.0);
        let scaled_w = base_w * ctx.done_pop_scale;
        let scaled_h = rect.height * ctx.done_pop_scale;
        let right_rect = RectF::new(
            cursor_x + (base_w - scaled_w) * 0.5,
            cy - scaled_h * 0.5,
            scaled_w,
            scaled_h,
        );
        if let Some(path) = capsule_path(right_rect) {
            let inset = capsule_path(right_rect.inset(0.5, 0.5));
            draw_beacon_surface(
                pixmap,
                right_rect,
                &path,
                inset.as_ref(),
                |e| capsule_path(right_rect.inset(-e, -e)),
                ctx,
                BeaconVariant::Emerald,
                scale,
            );
        }
        draw_checkmark(
            pixmap,
            right_rect.x + 9.5 * ctx.done_pop_scale + 4.5 * ctx.done_pop_scale,
            cy,
            9.0 * ctx.done_pop_scale,
            1.9,
            emerald_fg.mul_alpha(ctx.alpha_mul),
            scale,
        );
        text.draw_text_centered_y(
            pixmap,
            &done.to_string(),
            right_rect.max_x() - 9.5 * ctx.done_pop_scale,
            cy,
            None,
            11.5 * ctx.done_pop_scale,
            FontStyle::MonoBold,
            emerald_fg.mul_alpha(ctx.alpha_mul),
            TextAlign::Right,
            Some(right_rect),
            scale,
        );
    }
    star_overlay
}

/// E02 · 双环复杂功能方表 (Outer Rotating Active Arc + Inner Emerald Done Ring + ✦/✓ Readout).
fn draw_e02_dual_ring_watch(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let total = (active + done).max(1) as f32;
    let done_ratio = (done as f32 / total).clamp(0.0, 1.0);
    let active_color = if waiting {
        ctx.palette.ring_color(SessionPhase::Waiting)
    } else {
        ctx.palette.swatch_color
    };
    let emerald = ctx.palette.beacon_emerald_ring();

    if let Some(path) = build_rounded_rect_path(rect, 15.0) {
        let inset = build_rounded_rect_path(rect.inset(0.5, 0.5), 14.5);
        draw_beacon_surface(
            pixmap,
            rect,
            &path,
            inset.as_ref(),
            |e| build_rounded_rect_path(rect.inset(-e, -e), 15.0 + e),
            ctx,
            if waiting {
                BeaconVariant::Amber
            } else {
                BeaconVariant::Primary
            },
            scale,
        );
    }

    let rcx = rect.mid_x();
    let rcy = rect.y + 21.0;

    // Outer 30px ring
    if let Some(track) = circle_path(rcx, rcy, 14.0) {
        stroke_solid(
            pixmap,
            &track,
            ctx.palette.primary_text.mul_alpha(0.14 * ctx.alpha_mul),
            2.2,
            LineCap::Round,
            scale,
        );
    }
    if active > 0 {
        let start_deg = ((ctx.anim_time_secs % 3.2) / 3.2 * 360.0) as f32 - 90.0;
        if let Some(arc) = arc_path(rcx, rcy, 14.0, start_deg, 360.0 * 0.42) {
            stroke_solid(
                pixmap,
                &arc,
                active_color.mul_alpha(ctx.alpha_mul),
                2.2,
                LineCap::Round,
                scale,
            );
        }
    }

    // Inner 21px emerald ring
    let inner_r = 9.5 * ctx.done_pop_scale;
    if let Some(track) = circle_path(rcx, rcy, inner_r) {
        stroke_solid(
            pixmap,
            &track,
            emerald.with_alpha(0.18 * ctx.alpha_mul),
            2.2,
            LineCap::Round,
            scale,
        );
    }
    if done_ratio > 0.005 {
        if let Some(arc) = arc_path(rcx, rcy, inner_r, -90.0, 360.0 * done_ratio) {
            stroke_solid(
                pixmap,
                &arc,
                emerald.mul_alpha(ctx.alpha_mul),
                2.2,
                LineCap::Round,
                scale,
            );
        }
    }

    // Center indicator
    if active > 0 {
        text.draw_text_centered_y(
            pixmap,
            &active.to_string(),
            rcx,
            rcy,
            None,
            8.5,
            FontStyle::MonoBold,
            ctx.palette.primary_text.mul_alpha(ctx.alpha_mul),
            TextAlign::Center,
            Some(rect),
            scale,
        );
    } else {
        draw_checkmark(
            pixmap,
            rcx,
            rcy,
            7.2,
            1.6,
            emerald.mul_alpha(ctx.alpha_mul),
            scale,
        );
    }

    // Bottom readout: ✦N  ✓M
    let by = rect.max_y() - 9.5;
    let left_col = if waiting {
        ctx.palette.waiting_title_accent
    } else {
        active_color
    };
    draw_starburst(
        pixmap,
        rect.x + 11.5,
        by,
        6.5,
        0.0,
        left_col.mul_alpha(ctx.alpha_mul),
        None,
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &active.to_string(),
        rect.x + 16.0,
        by,
        None,
        8.5,
        FontStyle::MonoBold,
        left_col.mul_alpha(ctx.alpha_mul),
        TextAlign::Left,
        Some(rect),
        scale,
    );

    let done_str = done.to_string();
    let (dw, _) = text.measure_text(&done_str, 8.5, FontStyle::MonoBold);
    text.draw_text_centered_y(
        pixmap,
        &done_str,
        rect.max_x() - 8.5,
        by,
        None,
        8.5,
        FontStyle::MonoBold,
        emerald.mul_alpha(ctx.alpha_mul),
        TextAlign::Right,
        Some(rect),
        scale,
    );
    draw_checkmark(
        pixmap,
        rect.max_x() - 8.5 - dw - 4.8,
        by,
        5.8,
        1.4,
        emerald.mul_alpha(ctx.alpha_mul),
        scale,
    );
}

/// E03 · 双腔沙漏结晶塔 (Upper Active Droplet Chamber + Lower Emerald Crystal Stack).
fn draw_e03_hourglass_totem(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let emerald = ctx.palette.beacon_emerald_ring();
    let active_col = if waiting {
        ctx.palette.ring_color(SessionPhase::Waiting)
    } else {
        ctx.palette.swatch_color
    };

    if let Some(path) = build_rounded_rect_path(rect, 14.0) {
        let inset = build_rounded_rect_path(rect.inset(0.5, 0.5), 13.5);
        draw_beacon_surface(
            pixmap,
            rect,
            &path,
            inset.as_ref(),
            |e| build_rounded_rect_path(rect.inset(-e, -e), 14.0 + e),
            ctx,
            if waiting {
                BeaconVariant::Amber
            } else {
                BeaconVariant::Primary
            },
            scale,
        );
    }

    let cx = rect.mid_x();
    // Upper chamber: glyph + active count
    draw_beacon_mini_active_glyph(
        pixmap,
        cx,
        rect.y + 13.5,
        11.5,
        active > 0,
        waiting,
        &ctx.palette,
        ctx.anim_time_secs,
        ctx.alpha_mul,
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &active.to_string(),
        cx,
        rect.y + 26.0,
        None,
        9.5,
        FontStyle::MonoBold,
        if active > 0 {
            ctx.palette.primary_text.mul_alpha(ctx.alpha_mul)
        } else {
            ctx.palette.tertiary_text.mul_alpha(ctx.alpha_mul)
        },
        TextAlign::Center,
        Some(rect),
        scale,
    );

    // Middle neck + falling droplet
    let neck_y = rect.y + 39.0;
    if let Some(div) = build_rounded_rect_path(RectF::new(cx - 8.0, neck_y - 0.5, 16.0, 1.0), 0.5) {
        fill_solid(
            pixmap,
            &div,
            ctx.palette.divider_color.mul_alpha(ctx.alpha_mul),
            scale,
        );
    }
    if active > 0 {
        let p = ((ctx.anim_time_secs % 1.4) / 1.4) as f32;
        let dy = -5.0 + 10.0 * p;
        let op = (p * std::f32::consts::PI).sin().clamp(0.0, 1.0);
        if let Some(drop) = circle_path(cx, neck_y + dy, 2.25) {
            fill_solid(
                pixmap,
                &drop,
                active_col.with_alpha(op * ctx.alpha_mul),
                scale,
            );
        }
    }

    // Lower emerald crystal chamber
    let base_ch = RectF::new(rect.x + 5.0, rect.y + 49.0, rect.width - 10.0, 28.0);
    let ch = RectF::new(
        base_ch.mid_x() - base_ch.width * 0.5 * ctx.done_pop_scale,
        base_ch.mid_y() - base_ch.height * 0.5 * ctx.done_pop_scale,
        base_ch.width * ctx.done_pop_scale,
        base_ch.height * ctx.done_pop_scale,
    );
    if let Some(ch_path) = build_rounded_rect_path(ch, 8.0) {
        fill_solid(
            pixmap,
            &ch_path,
            emerald.with_alpha(0.12 * ctx.alpha_mul),
            scale,
        );
    }

    let dot_count = done.clamp(1, 4);
    let total_dots_w = dot_count as f32 * 4.5 + (dot_count - 1) as f32 * 2.5;
    let mut dx = cx - total_dots_w * 0.5 + 2.25;
    let dot_y = ch.y + 7.5;
    for _ in 0..dot_count {
        let col = if done > 0 {
            emerald.mul_alpha(ctx.alpha_mul)
        } else {
            ctx.palette.primary_text.mul_alpha(0.16 * ctx.alpha_mul)
        };
        if let Some(dot) = circle_path(dx, dot_y, 2.25) {
            fill_solid(pixmap, &dot, col, scale);
        }
        dx += 7.0;
    }

    let done_y = ch.max_y() - 8.5;
    let done_str = done.to_string();
    let (dw, _) = text.measure_text(&done_str, 8.5, FontStyle::MonoBold);
    let row_w = 5.8 + 2.5 + dw;
    let start_x = cx - row_w * 0.5;
    draw_checkmark(
        pixmap,
        start_x + 2.9,
        done_y,
        5.8,
        1.4,
        emerald.mul_alpha(ctx.alpha_mul),
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &done_str,
        start_x + 8.3,
        done_y,
        None,
        8.5,
        FontStyle::MonoBold,
        emerald.mul_alpha(ctx.alpha_mul),
        TextAlign::Left,
        Some(rect),
        scale,
    );
}

/// E04 · 动静双轨星系球 (Inner Orbiting Active Comets + Outer Static Emerald Gem Bezel).
fn draw_e04_galaxy_orb(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let active_col = if waiting {
        ctx.palette.ring_color(SessionPhase::Waiting)
    } else {
        ctx.palette.swatch_color
    };
    let emerald = ctx.palette.beacon_emerald_ring();
    let cx = rect.mid_x();
    let cy = rect.mid_y();
    let r = rect.width.min(rect.height) * 0.5;

    if let Some(path) = circle_path(cx, cy, r) {
        let inset = circle_path(cx, cy, (r - 0.5).max(1.0));
        draw_beacon_surface(
            pixmap,
            rect,
            &path,
            inset.as_ref(),
            |e| circle_path(cx, cy, r + e),
            ctx,
            if waiting {
                BeaconVariant::Amber
            } else {
                BeaconVariant::Primary
            },
            scale,
        );
    }

    // Outer static completed emerald gems along bezel
    let gem_count = done.min(6);
    for idx in 0..gem_count {
        let deg = -62.0 + idx as f32 * 25.0;
        draw_orbit_dot(
            pixmap,
            cx,
            cy,
            21.5 * ctx.done_pop_scale.min(1.08),
            deg,
            2.4 * ctx.done_pop_scale,
            emerald.mul_alpha(ctx.alpha_mul),
            2.8,
            scale,
        );
    }

    // Inner orbiting comets
    if active > 0 {
        if let Some(orbit) = circle_path(cx, cy, 16.0) {
            stroke_solid(
                pixmap,
                &orbit,
                active_col.with_alpha(0.28 * ctx.alpha_mul),
                1.0,
                LineCap::Round,
                scale,
            );
        }
        let deg = ((ctx.anim_time_secs % 3.6) / 3.6 * 360.0) as f32;
        draw_orbit_dot(
            pixmap,
            cx,
            cy,
            16.0,
            deg,
            2.6,
            active_col.mul_alpha(ctx.alpha_mul),
            3.2,
            scale,
        );
        if active >= 2 {
            draw_orbit_dot(
                pixmap,
                cx,
                cy,
                16.0,
                deg + 180.0,
                2.2,
                active_col.with_alpha(0.85 * ctx.alpha_mul),
                2.0,
                scale,
            );
        }
    } else if let Some(orbit) = circle_path(cx, cy, 16.0) {
        stroke_solid(
            pixmap,
            &orbit,
            ctx.palette.primary_text.mul_alpha(0.12 * ctx.alpha_mul),
            1.0,
            LineCap::Round,
            scale,
        );
    }

    // Center stacked readout
    text.draw_text_centered_y(
        pixmap,
        &format!("{active}↻"),
        cx,
        cy - 5.5,
        None,
        9.0,
        FontStyle::MonoHeavy,
        if active > 0 {
            active_col.mul_alpha(ctx.alpha_mul)
        } else {
            ctx.palette.tertiary_text.mul_alpha(ctx.alpha_mul)
        },
        TextAlign::Center,
        Some(rect),
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &format!("{done}✓"),
        cx,
        cy + 5.8,
        None,
        8.5,
        FontStyle::MonoBold,
        emerald.mul_alpha(ctx.alpha_mul),
        TextAlign::Center,
        Some(rect),
        scale,
    );
}

/// E06 · 多槽服务器微刀片 (1 Vertical Fiber LED Bar = 1 Real Session).
fn draw_e06_blade_rack(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let wait_cnt = ctx.waiting_count;
    let run_cnt = active.saturating_sub(wait_cnt);
    let done = ctx.clearable_count;
    let active_col = ctx.palette.swatch_color;
    let emerald = ctx.palette.beacon_emerald_ring();
    let amber = ctx.palette.ring_color(SessionPhase::Waiting);

    if let Some(path) = build_rounded_rect_path(rect, 11.0) {
        let inset = build_rounded_rect_path(rect.inset(0.5, 0.5), 10.5);
        draw_beacon_surface(
            pixmap,
            rect,
            &path,
            inset.as_ref(),
            |e| build_rounded_rect_path(rect.inset(-e, -e), 11.0 + e),
            ctx,
            if wait_cnt > 0 {
                BeaconVariant::Amber
            } else {
                BeaconVariant::Primary
            },
            scale,
        );
    }

    #[derive(Clone, Copy)]
    enum Slot {
        Waiting,
        Running,
        Done,
        Empty,
    }
    let mut slots = Vec::with_capacity(6);
    for _ in 0..wait_cnt {
        slots.push(Slot::Waiting);
    }
    for _ in 0..run_cnt {
        slots.push(Slot::Running);
    }
    for _ in 0..done {
        slots.push(Slot::Done);
    }
    while slots.len() < 5 {
        slots.push(Slot::Empty);
    }
    slots.truncate(6);

    let bar_w = 5.0 * ctx.done_pop_scale.min(1.12);
    let spacing = 5.0;
    let total_w = slots.len() as f32 * bar_w + (slots.len() - 1) as f32 * spacing;
    let mut x = rect.mid_x() - total_w * 0.5;
    let base_y = rect.y + 6.0 + 15.0;

    for slot in slots {
        let (h, col) = match slot {
            Slot::Waiting => (
                15.0,
                amber.with_alpha((if ctx.pulse_tick { 1.0 } else { 0.58 }) * ctx.alpha_mul),
            ),
            Slot::Running => (
                14.0,
                active_col.with_alpha((if ctx.pulse_tick { 1.0 } else { 0.62 }) * ctx.alpha_mul),
            ),
            Slot::Done => (10.5, emerald.mul_alpha(ctx.alpha_mul)),
            Slot::Empty => (
                6.5,
                ctx.palette.primary_text.mul_alpha(0.14 * ctx.alpha_mul),
            ),
        };
        let bh = h * ctx.done_pop_scale.min(1.12);
        if let Some(p) = capsule_path(RectF::new(x, base_y - bh, bar_w, bh)) {
            fill_solid(pixmap, &p, col, scale);
        }
        x += bar_w + spacing;
    }

    let text_y = rect.max_y() - 10.5;
    let run_txt = format!("RUN {active}");
    let ok_txt = format!("OK {done}");
    let (rw, _) = text.measure_text(&run_txt, 8.5, FontStyle::MonoBold);
    let (ow, _) = text.measure_text(&ok_txt, 8.5, FontStyle::MonoBold);
    let row_w = rw + 6.0 + ow;
    let sx = rect.mid_x() - row_w * 0.5;
    text.draw_text_centered_y(
        pixmap,
        &run_txt,
        sx,
        text_y,
        None,
        8.5,
        FontStyle::MonoBold,
        (if wait_cnt > 0 {
            ctx.palette.waiting_title_accent
        } else {
            active_col
        })
        .mul_alpha(ctx.alpha_mul),
        TextAlign::Left,
        Some(rect),
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &ok_txt,
        sx + rw + 6.0,
        text_y,
        None,
        8.5,
        FontStyle::MonoBold,
        emerald.mul_alpha(ctx.alpha_mul),
        TextAlign::Left,
        Some(rect),
        scale,
    );
}

/// E07 · 双键客制化宏键盘 (2-Key Tactile Mechanical Macropad: Active Key + Done Key).
fn draw_e07_macro_pad(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let cosmos = ThemePalette::for_theme(HudTheme::Cosmos);

    let chassis = RectF::new(rect.x, rect.y, rect.width, (rect.height - 3.0).max(30.0));

    // Metallic chassis 3D bottom lip
    if let Some(lip) = build_rounded_rect_path(
        RectF::new(chassis.x, chassis.y + 3.0, chassis.width, chassis.height),
        12.0,
    ) {
        fill_solid(
            pixmap,
            &lip,
            Rgba::new(0.08, 0.10, 0.15, ctx.alpha_mul),
            scale,
        );
    }

    if let Some(chassis_path) = build_rounded_rect_path(chassis, 12.0) {
        fill_linear_gradient(
            pixmap,
            &chassis_path,
            (chassis.x, chassis.y),
            (chassis.x, chassis.max_y()),
            &[
                (0.0, Rgba::new(0.28, 0.32, 0.40, ctx.alpha_mul)),
                (1.0, Rgba::new(0.11, 0.13, 0.19, ctx.alpha_mul)),
            ],
            scale,
        );
    }
    if let Some(border) = build_rounded_rect_path(chassis.inset(0.45, 0.45), 11.5) {
        stroke_solid(
            pixmap,
            &border,
            Rgba::white(0.24 * ctx.alpha_mul),
            0.9,
            LineCap::Round,
            scale,
        );
    }

    // Key 1: Active Blue / Amber Switch
    let k1 = RectF::new(chassis.x + 4.5, chassis.y + 4.5, 37.0, 32.0);
    if let Some(k1_sh) =
        build_rounded_rect_path(RectF::new(k1.x, k1.y + 2.0, k1.width, k1.height), 8.0)
    {
        fill_solid(pixmap, &k1_sh, Rgba::black(0.65 * ctx.alpha_mul), scale);
    }
    if let Some(k1_p) = build_rounded_rect_path(k1, 8.0) {
        let fill = if waiting {
            Rgba::new(0.28, 0.18, 0.06, ctx.alpha_mul)
        } else {
            Rgba::new(0.09, 0.12, 0.23, ctx.alpha_mul)
        };
        fill_solid(pixmap, &k1_p, fill, scale);
    }
    if let Some(k1_b) = build_rounded_rect_path(k1.inset(0.45, 0.45), 7.6) {
        let bcol = if waiting {
            Rgba::new(0.99, 0.78, 0.24, 0.55)
        } else {
            Rgba::new(0.62, 0.72, 1.00, 0.38)
        };
        stroke_solid(
            pixmap,
            &k1_b,
            bcol.mul_alpha(ctx.alpha_mul),
            0.9,
            LineCap::Round,
            scale,
        );
    }

    let k1_top_y = k1.y + 10.5;
    let a_str = active.to_string();
    let (aw, _) = text.measure_text(&a_str, 10.0, FontStyle::MonoHeavy);
    let k1_row_w = 9.5 + 2.5 + aw;
    let k1_sx = k1.mid_x() - k1_row_w * 0.5;
    draw_beacon_mini_active_glyph(
        pixmap,
        k1_sx + 4.75,
        k1_top_y,
        9.5,
        active > 0,
        waiting,
        &cosmos,
        ctx.anim_time_secs,
        ctx.alpha_mul,
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &a_str,
        k1_sx + 12.0,
        k1_top_y,
        None,
        10.0,
        FontStyle::MonoHeavy,
        Rgba::white(ctx.alpha_mul),
        TextAlign::Left,
        Some(k1),
        scale,
    );
    let elapsed_str = if active > 0 {
        ctx.primary_session
            .map(|s| s.primary_time_badge(ctx.now))
            .unwrap_or_else(|| "0s".to_string())
    } else {
        "IDLE".to_string()
    };
    text.draw_text_centered_y(
        pixmap,
        &elapsed_str,
        k1.mid_x(),
        k1.y + 23.5,
        Some(k1.width - 4.0),
        7.5,
        FontStyle::MonoSemibold,
        Rgba::new(0.76, 0.84, 1.00, 0.80 * ctx.alpha_mul),
        TextAlign::Center,
        Some(k1),
        scale,
    );

    // Key 2: Completed Emerald Switch
    let k2_base = RectF::new(k1.max_x() + 4.0, chassis.y + 4.5, 37.0, 32.0);
    let s = ctx.done_pop_scale.min(1.12);
    let k2 = RectF::new(
        k2_base.mid_x() - k2_base.width * 0.5 * s,
        k2_base.mid_y() - k2_base.height * 0.5 * s,
        k2_base.width * s,
        k2_base.height * s,
    );
    if let Some(k2_sh) =
        build_rounded_rect_path(RectF::new(k2.x, k2.y + 2.0, k2.width, k2.height), 8.0)
    {
        fill_solid(pixmap, &k2_sh, Rgba::black(0.65 * ctx.alpha_mul), scale);
    }
    if let Some(k2_p) = build_rounded_rect_path(k2, 8.0) {
        fill_solid(
            pixmap,
            &k2_p,
            Rgba::new(0.06, 0.18, 0.16, ctx.alpha_mul),
            scale,
        );
    }
    if let Some(k2_b) = build_rounded_rect_path(k2.inset(0.45, 0.45), 7.6) {
        stroke_solid(
            pixmap,
            &k2_b,
            Rgba::new(0.26, 0.85, 0.60, 0.45 * ctx.alpha_mul),
            0.9,
            LineCap::Round,
            scale,
        );
    }
    let k2_top_y = k2.y + 10.5 * s;
    let d_str = done.to_string();
    let (dw, _) = text.measure_text(&d_str, 10.0, FontStyle::MonoHeavy);
    let k2_row_w = 8.0 + 2.5 + dw;
    let k2_sx = k2.mid_x() - k2_row_w * 0.5;
    draw_checkmark(
        pixmap,
        k2_sx + 4.0,
        k2_top_y,
        7.8,
        1.7,
        Rgba::new(0.30, 0.88, 0.64, ctx.alpha_mul),
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &d_str,
        k2_sx + 10.5,
        k2_top_y,
        None,
        10.0,
        FontStyle::MonoHeavy,
        Rgba::new(0.85, 0.99, 0.92, ctx.alpha_mul),
        TextAlign::Left,
        Some(k2),
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        "DONE",
        k2.mid_x(),
        k2.y + 23.5 * s,
        Some(k2.width - 4.0),
        7.5,
        FontStyle::MonoSemibold,
        Rgba::new(0.45, 0.90, 0.70, 0.80 * ctx.alpha_mul),
        TextAlign::Center,
        Some(k2),
        scale,
    );
}

/// E08 · 内扫外锚双区声呐 (Inner Ripple Sonar Blips + Outer Emerald Progress Bezel).
fn draw_e08_sonar_scope(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let total = (active + done).max(1) as f32;
    let done_ratio = (done as f32 / total).clamp(0.0, 1.0);
    let active_col = if waiting {
        ctx.palette.ring_color(SessionPhase::Waiting)
    } else {
        ctx.palette.swatch_color
    };
    let emerald = ctx.palette.beacon_emerald_ring();
    let cx = rect.mid_x();
    let cy = rect.mid_y();
    let r = rect.width.min(rect.height) * 0.5;

    if let Some(path) = circle_path(cx, cy, r) {
        let inset = circle_path(cx, cy, (r - 0.5).max(1.0));
        draw_beacon_surface(
            pixmap,
            rect,
            &path,
            inset.as_ref(),
            |e| circle_path(cx, cy, r + e),
            ctx,
            if waiting {
                BeaconVariant::Amber
            } else {
                BeaconVariant::Primary
            },
            scale,
        );
    }

    // Outer emerald bezel arc
    let bezel_r = (r - 4.2) * ctx.done_pop_scale.min(1.06);
    if let Some(track) = circle_path(cx, cy, bezel_r) {
        stroke_solid(
            pixmap,
            &track,
            ctx.palette.primary_text.mul_alpha(0.12 * ctx.alpha_mul),
            2.4,
            LineCap::Round,
            scale,
        );
    }
    if done_ratio > 0.005 {
        if let Some(arc) = arc_path(cx, cy, bezel_r, -90.0, 360.0 * done_ratio) {
            stroke_solid(
                pixmap,
                &arc,
                emerald.mul_alpha(ctx.alpha_mul),
                2.4,
                LineCap::Round,
                scale,
            );
        }
    }

    // Inner expanding sonar ripple + blips
    if active > 0 {
        let p = ((ctx.anim_time_secs % 2.2) / 2.2) as f32;
        let ripple_r = (10.0 + 30.0 * p) * 0.5;
        if let Some(rip) = circle_path(cx, cy, ripple_r) {
            stroke_solid(
                pixmap,
                &rip,
                active_col.with_alpha((1.0 - p) * ctx.alpha_mul),
                1.2,
                LineCap::Round,
                scale,
            );
        }
        // Target blip 1 (+9, -9)
        if let Some(b1) = circle_path(cx + 9.0, cy - 9.0, 2.5) {
            fill_solid(pixmap, &b1, active_col.mul_alpha(ctx.alpha_mul), scale);
        }
        if active >= 2 {
            if let Some(b2) = circle_path(cx - 10.0, cy - 6.0, 2.25) {
                fill_solid(
                    pixmap,
                    &b2,
                    active_col.with_alpha(0.85 * ctx.alpha_mul),
                    scale,
                );
            }
        }
    }

    // Bottom readout pill
    let label = format!("{active}/{done}✓");
    let (lw, _) = text.measure_text(&label, 8.5, FontStyle::MonoBold);
    let pill_w = (lw + 10.0).min(rect.width - 6.0);
    let pill_rect = RectF::new(cx - pill_w * 0.5, cy + 6.0 - 7.5, pill_w, 15.0);
    if let Some(pill) = capsule_path(pill_rect) {
        let bg_a = if ctx.palette.is_light { 0.08 } else { 0.45 };
        fill_solid(pixmap, &pill, Rgba::black(bg_a * ctx.alpha_mul), scale);
    }
    text.draw_text_centered_y(
        pixmap,
        &label,
        cx,
        pill_rect.mid_y(),
        Some(pill_w - 4.0),
        8.5,
        FontStyle::MonoBold,
        emerald.mul_alpha(ctx.alpha_mul),
        TextAlign::Center,
        Some(rect),
        scale,
    );
}

/// E09 · S10 无框悬浮星珠簇 (Levitating Orb + Independent Active & Completed Micro Pills).
fn draw_e09_bead_cluster(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let done = ctx.clearable_count;
    let waiting = ctx.waiting_count > 0;
    let emerald_fg = ctx.palette.beacon_emerald_fg();

    // Left 34x34 orb
    let orb_rect = RectF::new(rect.x, rect.mid_y() - 17.0, 34.0, 34.0);
    if let Some(p) = circle_path(orb_rect.mid_x(), orb_rect.mid_y(), 17.0) {
        let inset = circle_path(orb_rect.mid_x(), orb_rect.mid_y(), 16.5);
        draw_beacon_surface(
            pixmap,
            orb_rect,
            &p,
            inset.as_ref(),
            |e| circle_path(orb_rect.mid_x(), orb_rect.mid_y(), 17.0 + e),
            ctx,
            if waiting {
                BeaconVariant::Amber
            } else {
                BeaconVariant::Primary
            },
            scale,
        );
    }
    if active > 0 || waiting {
        draw_beacon_mini_active_glyph(
            pixmap,
            orb_rect.mid_x(),
            orb_rect.mid_y(),
            13.5,
            true,
            waiting,
            &ctx.palette,
            ctx.anim_time_secs,
            ctx.alpha_mul,
            scale,
        );
    } else {
        draw_checkmark(
            pixmap,
            orb_rect.mid_x(),
            orb_rect.mid_y(),
            11.0,
            2.0,
            emerald_fg.mul_alpha(ctx.alpha_mul),
            scale,
        );
    }

    // Right vertical stack of 2 micro pills
    let px = orb_rect.max_x() + 5.0;
    let pw = (rect.max_x() - px).max(32.0);
    let ph = 15.0f32;
    let top_rect = RectF::new(px, rect.mid_y() - ph - 1.5, pw, ph);
    if let Some(p) = capsule_path(top_rect) {
        let inset = capsule_path(top_rect.inset(0.45, 0.45));
        draw_beacon_surface(
            pixmap,
            top_rect,
            &p,
            inset.as_ref(),
            |e| capsule_path(top_rect.inset(-e, -e)),
            ctx,
            if waiting {
                BeaconVariant::Amber
            } else {
                BeaconVariant::Primary
            },
            scale,
        );
    }
    let top_col = if waiting {
        ctx.palette.waiting_title_accent
    } else {
        ctx.palette.swatch_color
    };
    draw_starburst(
        pixmap,
        top_rect.x + 9.5,
        top_rect.mid_y(),
        7.0,
        0.0,
        top_col.mul_alpha(ctx.alpha_mul),
        None,
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &active.to_string(),
        top_rect.x + 15.5,
        top_rect.mid_y(),
        None,
        9.0,
        FontStyle::MonoBold,
        top_col.mul_alpha(ctx.alpha_mul),
        TextAlign::Left,
        Some(top_rect),
        scale,
    );

    let bot_base = RectF::new(px, rect.mid_y() + 1.5, pw, ph);
    let s = ctx.done_pop_scale.min(1.15);
    let bot_rect = RectF::new(
        bot_base.mid_x() - bot_base.width * 0.5 * s,
        bot_base.mid_y() - bot_base.height * 0.5 * s,
        bot_base.width * s,
        bot_base.height * s,
    );
    if let Some(p) = capsule_path(bot_rect) {
        let inset = capsule_path(bot_rect.inset(0.45, 0.45));
        draw_beacon_surface(
            pixmap,
            bot_rect,
            &p,
            inset.as_ref(),
            |e| capsule_path(bot_rect.inset(-e, -e)),
            ctx,
            BeaconVariant::Emerald,
            scale,
        );
    }
    draw_checkmark(
        pixmap,
        bot_rect.x + 9.5,
        bot_rect.mid_y(),
        6.5,
        1.5,
        emerald_fg.mul_alpha(ctx.alpha_mul),
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &done.to_string(),
        bot_rect.x + 15.5,
        bot_rect.mid_y(),
        None,
        9.0,
        FontStyle::MonoBold,
        emerald_fg.mul_alpha(ctx.alpha_mul),
        TextAlign::Left,
        Some(bot_rect),
        scale,
    );
}

/// E10 · 双色天平能量尺 (104pt Compact Telemetry Bar + Blue-to-Green Segmented Ledger).
fn draw_e10_ledger_bar(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let active = ctx.active_count;
    let wait_cnt = ctx.waiting_count;
    let run_cnt = active.saturating_sub(wait_cnt);
    let done = ctx.clearable_count;
    let active_col = ctx.palette.swatch_color;
    let emerald = ctx.palette.beacon_emerald_ring();
    let amber = ctx.palette.ring_color(SessionPhase::Waiting);

    if let Some(path) = build_rounded_rect_path(rect, 11.0) {
        let inset = build_rounded_rect_path(rect.inset(0.5, 0.5), 10.5);
        draw_beacon_surface(
            pixmap,
            rect,
            &path,
            inset.as_ref(),
            |e| build_rounded_rect_path(rect.inset(-e, -e), 11.0 + e),
            ctx,
            if wait_cnt > 0 {
                BeaconVariant::Amber
            } else {
                BeaconVariant::Primary
            },
            scale,
        );
    }

    let top_y = rect.y + 13.0;
    draw_beacon_mini_active_glyph(
        pixmap,
        rect.x + 9.5 + 4.75,
        top_y,
        9.5,
        active > 0,
        wait_cnt > 0,
        &ctx.palette,
        ctx.anim_time_secs,
        ctx.alpha_mul,
        scale,
    );
    text.draw_text_centered_y(
        pixmap,
        &format!("{active} 进行"),
        rect.x + 22.0,
        top_y,
        Some(52.0),
        9.5,
        FontStyle::UiBold,
        if wait_cnt > 0 {
            ctx.palette.waiting_title_accent.mul_alpha(ctx.alpha_mul)
        } else {
            ctx.palette.primary_text.mul_alpha(ctx.alpha_mul)
        },
        TextAlign::Left,
        Some(rect),
        scale,
    );

    text.draw_text_centered_y(
        pixmap,
        &format!("{done}✓"),
        rect.max_x() - 9.5,
        top_y,
        None,
        9.5 * ctx.done_pop_scale.min(1.15),
        FontStyle::MonoBold,
        emerald.mul_alpha(ctx.alpha_mul),
        TextAlign::Right,
        Some(rect),
        scale,
    );

    #[derive(Clone, Copy)]
    enum Seg {
        Waiting,
        Running,
        Done,
        Empty,
    }
    let mut segs = Vec::with_capacity(7);
    for _ in 0..wait_cnt {
        segs.push(Seg::Waiting);
    }
    for _ in 0..run_cnt {
        segs.push(Seg::Running);
    }
    for _ in 0..done {
        segs.push(Seg::Done);
    }
    if segs.is_empty() {
        segs.push(Seg::Empty);
    }
    segs.truncate(7);

    let bar_x = rect.x + 9.5;
    let bar_w = rect.width - 19.0;
    let bar_y = rect.max_y() - 10.5;
    let gap = 3.0f32;
    let seg_w = ((bar_w - gap * (segs.len() - 1) as f32) / segs.len() as f32).max(4.0);
    for (idx, seg) in segs.into_iter().enumerate() {
        let sx = bar_x + idx as f32 * (seg_w + gap);
        let col = match seg {
            Seg::Waiting => {
                amber.with_alpha((if ctx.pulse_tick { 1.0 } else { 0.55 }) * ctx.alpha_mul)
            }
            Seg::Running => {
                active_col.with_alpha((if ctx.pulse_tick { 1.0 } else { 0.60 }) * ctx.alpha_mul)
            }
            Seg::Done => emerald.mul_alpha(ctx.alpha_mul),
            Seg::Empty => ctx.palette.primary_text.mul_alpha(0.16 * ctx.alpha_mul),
        };
        if let Some(p) = capsule_path(RectF::new(sx, bar_y, seg_w, 4.0)) {
            fill_solid(pixmap, &p, col, scale);
        }
    }
}

/// Capsule · 经典双行宽胶囊 (`316px` wide frosted capsule with progress wash, glyph, title, stages, subtitle, timer).
fn draw_classic_capsule(
    pixmap: &mut Pixmap,
    rect: RectF,
    ctx: &BeaconRenderContext<'_>,
    text: &mut TextEngine,
    scale: f32,
) {
    let radius = 24.0f32.min(rect.height * 0.5);
    let Some(path) = build_rounded_rect_path(rect, radius) else {
        return;
    };
    let inset = build_rounded_rect_path(rect.inset(0.5, 0.5), (radius - 0.5).max(1.0));
    draw_beacon_surface(
        pixmap,
        rect,
        &path,
        inset.as_ref(),
        |e| build_rounded_rect_path(rect.inset(-e, -e), radius + e),
        ctx,
        if ctx.needs_attention {
            BeaconVariant::Amber
        } else {
            BeaconVariant::Primary
        },
        scale,
    );

    if let Some(s) = ctx.primary_session {
        if s.phase.is_active() && ctx.style_mode != HudStyleMode::Aurora {
            draw_glass_progress_wash(
                pixmap,
                rect,
                &path,
                s,
                &ctx.palette,
                ctx.now,
                ctx.anim_time_secs,
                ctx.alpha_mul,
                scale,
            );
        }
    }

    let glyph_cx = rect.x + 13.0 + 9.0;
    let cy = rect.mid_y();
    if let Some(s) = ctx.primary_session {
        draw_session_status_glyph(
            pixmap,
            glyph_cx,
            cy,
            s.phase,
            &ctx.palette,
            ctx.style_mode,
            ctx.anim_time_secs,
            ctx.alpha_mul,
            scale,
        );
    } else {
        draw_starburst(
            pixmap,
            glyph_cx,
            cy,
            11.0,
            0.0,
            ctx.palette.tertiary_text.mul_alpha(0.60 * ctx.alpha_mul),
            None,
            scale,
        );
    }

    let content_x = rect.x + 13.0 + 18.0 + 9.0;
    let content_right = rect.max_x() - 13.0;

    if let Some(banner) = ctx.flash_banner {
        text.draw_text_centered_y(
            pixmap,
            &banner.message(),
            content_x,
            cy,
            Some((content_right - content_x).max(20.0)),
            12.0,
            FontStyle::UiSemibold,
            ctx.palette.primary_text.mul_alpha(ctx.alpha_mul),
            TextAlign::Left,
            Some(rect),
            scale,
        );
        return;
    }

    let Some(s) = ctx.primary_session else {
        text.draw_text_centered_y(
            pixmap,
            "Antigravity · 待命",
            content_x,
            cy,
            Some((content_right - content_x).max(20.0)),
            12.0,
            FontStyle::UiMedium,
            ctx.palette.secondary_text.mul_alpha(ctx.alpha_mul),
            TextAlign::Left,
            Some(rect),
            scale,
        );
        return;
    };

    let row1_y = rect.y + 16.5;
    let row2_y = rect.max_y() - 15.0;

    // Row 1 right accessory
    let right1_w = if s.phase == SessionPhase::Waiting {
        let w = text.draw_text_centered_y(
            pixmap,
            "待确认",
            content_right,
            row1_y,
            None,
            10.0,
            FontStyle::UiBold,
            ctx.palette.waiting_title_accent.mul_alpha(ctx.alpha_mul),
            TextAlign::Right,
            Some(rect),
            scale,
        );
        w + 8.0
    } else if s.phase.is_active() {
        draw_stage_milestone_capsules(
            pixmap,
            content_right,
            row1_y,
            s,
            &ctx.palette,
            ctx.style_mode,
            ctx.pulse_tick,
            ctx.alpha_mul,
            scale,
        );
        measure_stage_milestone_capsules(s) + 8.0
    } else {
        0.0
    };

    // Row 1 title
    let title = s.primary_title();
    text.draw_text_centered_y(
        pixmap,
        &title,
        content_x,
        row1_y,
        Some((content_right - content_x - right1_w).max(24.0)),
        12.5,
        FontStyle::UiSemibold,
        ctx.palette.primary_text.mul_alpha(ctx.alpha_mul),
        TextAlign::Left,
        Some(rect),
        scale,
    );

    // Row 2 right: optional `+N` extra active pill + elapsed time badge
    let badge = s.primary_time_badge(ctx.now);
    let badge_w = text.draw_text_centered_y(
        pixmap,
        &badge,
        content_right,
        row2_y,
        None,
        10.5,
        FontStyle::MonoMedium,
        ctx.palette.tertiary_text.mul_alpha(ctx.alpha_mul),
        TextAlign::Right,
        Some(rect),
        scale,
    );
    let mut right2_w = badge_w + 8.0;
    if ctx.active_count > 1 {
        let extra = format!("+{}", ctx.active_count - 1);
        let (ew, _) = text.measure_text(&extra, 9.5, FontStyle::MonoSemibold);
        let pill_w = ew + 10.0;
        let pill_rect = RectF::new(
            content_right - badge_w - 5.0 - pill_w,
            row2_y - 7.0,
            pill_w,
            14.0,
        );
        if let Some(pp) = capsule_path(pill_rect) {
            fill_solid(
                pixmap,
                &pp,
                ctx.palette.control_bg.mul_alpha(ctx.alpha_mul),
                scale,
            );
        }
        text.draw_text_centered_y(
            pixmap,
            &extra,
            pill_rect.mid_x(),
            row2_y,
            None,
            9.5,
            FontStyle::MonoSemibold,
            ctx.palette.primary_text.mul_alpha(ctx.alpha_mul),
            TextAlign::Center,
            Some(rect),
            scale,
        );
        right2_w += pill_w + 5.0;
    }

    // Row 2 subtitle
    let subtitle = if s.phase.is_active() {
        if let Some(ts) = &s.task_stats {
            if !ts.current_item.is_empty() && s.phase == SessionPhase::Thinking {
                ts.current_item.clone()
            } else if s.detail_text.is_empty() {
                s.phase.badge_text().to_string()
            } else {
                s.detail_text.clone()
            }
        } else if s.detail_text.is_empty() {
            s.phase.badge_text().to_string()
        } else {
            s.detail_text.clone()
        }
    } else if !s.workspace_name.is_empty() {
        format!("{} · {}", s.workspace_name, s.phase.badge_text())
    } else {
        s.phase.badge_text().to_string()
    };

    text.draw_text_centered_y(
        pixmap,
        &subtitle,
        content_x,
        row2_y,
        Some((content_right - content_x - right2_w).max(24.0)),
        10.5,
        FontStyle::UiRegular,
        if s.phase == SessionPhase::Waiting {
            ctx.palette.waiting_detail_color.mul_alpha(ctx.alpha_mul)
        } else {
            ctx.palette.secondary_text.mul_alpha(ctx.alpha_mul)
        },
        TextAlign::Left,
        Some(rect),
        scale,
    );
}
