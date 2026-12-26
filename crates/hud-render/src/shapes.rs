//! Reusable vector paths, icon glyphs, and composite HUD indicators matching
//! `AgyFloatingHud.swift` lines 3030–3500.

use std::f32::consts::PI;

use hud_core::{
    DateTime, HudCollapsedStyle, HudStyleMode, RectF, SessionPhase, SessionSnapshot, Utc,
};
use tiny_skia::{
    FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, Path, PathBuilder,
    Pixmap, Point, SpreadMode, Stroke, Transform,
};

use crate::palette::{
    build_rounded_rect_path, fill_linear_gradient, fill_radial_gradient, fill_solid, stroke_solid,
    Rgba, ThemePalette,
};

/// Capsule path (pill shape with half-min-dimension corner radius).
pub fn capsule_path(rect: RectF) -> Option<Path> {
    let r = rect.width.min(rect.height) * 0.5;
    build_rounded_rect_path(rect, r)
}

/// Circle path centered at `(cx, cy)` with radius `r`.
pub fn circle_path(cx: f32, cy: f32, r: f32) -> Option<Path> {
    if r <= 0.01 {
        return None;
    }
    PathBuilder::from_circle(cx, cy, r)
}

/// Circular arc path from `start_deg` (0 deg = 3 o'clock, -90 deg = 12 o'clock) spanning `sweep_deg`.
pub fn arc_path(cx: f32, cy: f32, r: f32, start_deg: f32, sweep_deg: f32) -> Option<Path> {
    if r <= 0.1 || sweep_deg.abs() <= 0.1 {
        return None;
    }
    let clamped_sweep = sweep_deg.clamp(-359.9, 359.9);
    let segments = ((clamped_sweep.abs() / 15.0).ceil() as usize).clamp(4, 48);
    let start_rad = start_deg.to_radians();
    let step_rad = clamped_sweep.to_radians() / segments as f32;

    let mut pb = PathBuilder::new();
    for i in 0..=segments {
        let a = start_rad + step_rad * i as f32;
        let x = cx + r * a.cos();
        let y = cy + r * a.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.finish()
}

/// Exact 4-point curved AI starburst matching `FourPointStarShape` in `AgyFloatingHud.swift`.
/// Normalized coordinates from `M12 2 C12.6 7.4 16.6 11.4 22 12 ... Z` in 24×24 viewbox.
pub fn four_point_star_path(rect: RectF) -> Option<Path> {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let pt = |x: f32, y: f32| -> (f32, f32) {
        (
            rect.x + (x / 24.0) * rect.width,
            rect.y + (y / 24.0) * rect.height,
        )
    };
    let mut pb = PathBuilder::new();
    let p0 = pt(12.0, 2.0);
    pb.move_to(p0.0, p0.1);
    let (c1, c2, p) = (pt(12.6, 7.4), pt(16.6, 11.4), pt(22.0, 12.0));
    pb.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
    let (c1, c2, p) = (pt(16.6, 12.6), pt(12.6, 16.6), pt(12.0, 22.0));
    pb.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
    let (c1, c2, p) = (pt(11.4, 16.6), pt(7.4, 12.6), pt(2.0, 12.0));
    pb.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
    let (c1, c2, p) = (pt(7.4, 11.4), pt(11.4, 7.4), pt(12.0, 2.0));
    pb.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
    pb.close();
    pb.finish()
}

/// Liquid meniscus path with G1 concave top bezel shoulders and rounded bottom corners
/// matching `NotchMeniscusShape` in `AgyFloatingHud.swift`.
pub fn notch_meniscus_path(rect: RectF, shoulder_radius: f32, bottom_radius: f32) -> Option<Path> {
    if rect.width <= 4.0 || rect.height <= 4.0 {
        return None;
    }
    let s = shoulder_radius
        .min(rect.width * 0.2)
        .min(rect.height * 0.45)
        .max(0.0);
    let body_w = (rect.width - 2.0 * s).max(8.0);
    let r = bottom_radius
        .min(body_w * 0.5)
        .min((rect.height - s).max(2.0))
        .max(0.0);

    let mut pb = PathBuilder::new();
    pb.move_to(rect.x, rect.y);
    pb.line_to(rect.max_x(), rect.y);
    // Right concave meniscus shoulder curving down into right wall
    pb.quad_to(rect.max_x() - s, rect.y, rect.max_x() - s, rect.y + s);
    pb.line_to(rect.max_x() - s, rect.max_y() - r);
    // Bottom-right corner
    pb.quad_to(
        rect.max_x() - s,
        rect.max_y(),
        rect.max_x() - s - r,
        rect.max_y(),
    );
    pb.line_to(rect.x + s + r, rect.max_y());
    // Bottom-left corner
    pb.quad_to(rect.x + s, rect.max_y(), rect.x + s, rect.max_y() - r);
    pb.line_to(rect.x + s, rect.y + s);
    // Left concave meniscus shoulder curving back to top bezel
    pb.quad_to(rect.x + s, rect.y, rect.x, rect.y);
    pb.close();
    pb.finish()
}

/// Open bottom-and-sides rim path matching `NotchMeniscusRimShape` (seamless top bezel edge).
pub fn notch_meniscus_rim_path(
    rect: RectF,
    shoulder_radius: f32,
    bottom_radius: f32,
) -> Option<Path> {
    if rect.width <= 4.0 || rect.height <= 4.0 {
        return None;
    }
    let s = shoulder_radius
        .min(rect.width * 0.2)
        .min(rect.height * 0.45)
        .max(0.0);
    let body_w = (rect.width - 2.0 * s).max(8.0);
    let r = bottom_radius
        .min(body_w * 0.5)
        .min((rect.height - s).max(2.0))
        .max(0.0);

    let mut pb = PathBuilder::new();
    pb.move_to(rect.x, rect.y);
    pb.quad_to(rect.x + s, rect.y, rect.x + s, rect.y + s);
    pb.line_to(rect.x + s, rect.max_y() - r);
    pb.quad_to(rect.x + s, rect.max_y(), rect.x + s + r, rect.max_y());
    pb.line_to(rect.max_x() - s - r, rect.max_y());
    pb.quad_to(
        rect.max_x() - s,
        rect.max_y(),
        rect.max_x() - s,
        rect.max_y() - r,
    );
    pb.line_to(rect.max_x() - s, rect.y + s);
    pb.quad_to(rect.max_x() - s, rect.y, rect.max_x(), rect.y);
    pb.finish()
}

/// Draws a rotated/scaled `FourPointStarShape` centered at `(cx, cy)` with optional soft glow.
#[allow(clippy::too_many_arguments)]
pub fn draw_starburst(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    rotation_deg: f32,
    color: Rgba,
    glow: Option<(Rgba, f32)>,
    scale: f32,
) {
    if size <= 0.2 || color.a <= 0.002 {
        return;
    }
    if let Some((glow_color, glow_radius)) = glow {
        if let Some(c) = circle_path(cx, cy, size * 0.5 + glow_radius) {
            fill_radial_gradient(
                pixmap,
                &c,
                (cx, cy),
                size * 0.5 + glow_radius,
                &[(0.0, glow_color), (1.0, glow_color.with_alpha(0.0))],
                scale,
            );
        }
    }

    let unit_rect = RectF::new(-size * 0.5, -size * 0.5, size, size);
    if let Some(path) = four_point_star_path(unit_rect) {
        let mut paint = Paint::default();
        paint.set_color(color.to_skia());
        paint.anti_alias = true;
        let xf = Transform::from_rotate(rotation_deg)
            .post_translate(cx, cy)
            .post_scale(scale, scale);
        pixmap.fill_path(&path, &paint, FillRule::Winding, xf, None);
    }
}

/// Draws a crisp vector checkmark centered at `(cx, cy)`.
pub fn draw_checkmark(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    stroke_width: f32,
    color: Rgba,
    scale: f32,
) {
    let half = size * 0.5;
    let mut pb = PathBuilder::new();
    pb.move_to(cx - half * 0.78, cy + half * 0.04);
    pb.line_to(cx - half * 0.16, cy + half * 0.66);
    pb.line_to(cx + half * 0.84, cy - half * 0.62);
    if let Some(path) = pb.finish() {
        stroke_solid(pixmap, &path, color, stroke_width, LineCap::Round, scale);
    }
}

/// Draws a crisp vector `×` mark centered at `(cx, cy)`.
pub fn draw_xmark(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    stroke_width: f32,
    color: Rgba,
    scale: f32,
) {
    let h = size * 0.42;
    let mut pb = PathBuilder::new();
    pb.move_to(cx - h, cy - h);
    pb.line_to(cx + h, cy + h);
    pb.move_to(cx + h, cy - h);
    pb.line_to(cx - h, cy + h);
    if let Some(path) = pb.finish() {
        stroke_solid(pixmap, &path, color, stroke_width, LineCap::Round, scale);
    }
}

/// Draws a crisp vector `!` mark centered at `(cx, cy)`.
pub fn draw_exclamation(pixmap: &mut Pixmap, cx: f32, cy: f32, size: f32, color: Rgba, scale: f32) {
    let sw = (size * 0.19).max(1.3);
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - size * 0.36);
    pb.line_to(cx, cy + size * 0.08);
    if let Some(path) = pb.finish() {
        stroke_solid(pixmap, &path, color, sw, LineCap::Round, scale);
    }
    if let Some(dot) = circle_path(cx, cy + size * 0.33, sw * 0.62) {
        fill_solid(pixmap, &dot, color, scale);
    }
}

/// Draws a crisp vector pushpin icon (`pin` / `pin.fill`) centered at `(cx, cy)`.
pub fn draw_pin_icon(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    filled: bool,
    color: Rgba,
    scale: f32,
) {
    // 45-degree tilted pushpin silhouette matching SF Symbols `pin` / `pin.fill`.
    let s = size / 10.0;
    let mut head = PathBuilder::new();
    head.move_to(-2.2 * s, -3.4 * s);
    head.line_to(2.2 * s, -3.4 * s);
    head.line_to(1.5 * s, -0.4 * s);
    head.line_to(3.0 * s, 1.0 * s);
    head.line_to(-3.0 * s, 1.0 * s);
    head.line_to(-1.5 * s, -0.4 * s);
    head.close();

    let xf = Transform::from_rotate(36.0)
        .post_translate(cx, cy)
        .post_scale(scale, scale);

    if let Some(head_path) = head.finish() {
        let mut paint = Paint::default();
        paint.set_color(color.to_skia());
        paint.anti_alias = true;
        if filled {
            pixmap.fill_path(&head_path, &paint, FillRule::Winding, xf, None);
        } else {
            let stroke = Stroke {
                width: 1.05,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&head_path, &paint, &stroke, xf, None);
        }
    }

    let mut needle = PathBuilder::new();
    needle.move_to(0.0, 1.0 * s);
    needle.line_to(0.0, 4.4 * s);
    if let Some(needle_path) = needle.finish() {
        let mut paint = Paint::default();
        paint.set_color(color.to_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.15,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&needle_path, &paint, &stroke, xf, None);
    }
}

/// Draws the header style switcher icon for `HudStyleMode`.
pub fn draw_style_icon(
    pixmap: &mut Pixmap,
    style: HudStyleMode,
    cx: f32,
    cy: f32,
    size: f32,
    color: Rgba,
    scale: f32,
) {
    match style {
        HudStyleMode::Classic => {
            // Two overlapping rounded squares (`square.on.square`)
            let s = size * 0.56;
            if let Some(back) =
                build_rounded_rect_path(RectF::new(cx - s * 0.72, cy - s * 0.72, s, s), 1.6)
            {
                stroke_solid(
                    pixmap,
                    &back,
                    color.mul_alpha(0.75),
                    1.05,
                    LineCap::Round,
                    scale,
                );
            }
            if let Some(front) =
                build_rounded_rect_path(RectF::new(cx - s * 0.24, cy - s * 0.24, s, s), 1.6)
            {
                stroke_solid(pixmap, &front, color, 1.1, LineCap::Round, scale);
            }
        }
        HudStyleMode::Aurora => {
            // Dual starburst (`sparkles`)
            draw_starburst(
                pixmap,
                cx - size * 0.12,
                cy + size * 0.06,
                size * 0.78,
                0.0,
                color,
                None,
                scale,
            );
            draw_starburst(
                pixmap,
                cx + size * 0.30,
                cy - size * 0.28,
                size * 0.40,
                0.0,
                color.mul_alpha(0.85),
                None,
                scale,
            );
        }
        HudStyleMode::Frameless => {
            // Stacked detached capsules (`rectangle.stack`)
            let w = size * 0.84;
            let h = size * 0.24;
            for (idx, dy) in [-size * 0.30, 0.0, size * 0.30].iter().enumerate() {
                let inset = if idx == 0 { size * 0.10 } else { 0.0 };
                let r = RectF::new(cx - (w - inset) * 0.5, cy + dy - h * 0.5, w - inset, h);
                if let Some(p) = build_rounded_rect_path(r, h * 0.45) {
                    if idx == 2 {
                        fill_solid(pixmap, &p, color, scale);
                    } else {
                        stroke_solid(pixmap, &p, color, 1.0, LineCap::Round, scale);
                    }
                }
            }
        }
    }
}

/// Draws a crisp distinct mini vector icon representing each of the 12 collapsed styles.
pub fn draw_collapsed_style_icon(
    pixmap: &mut Pixmap,
    style: HudCollapsedStyle,
    cx: f32,
    cy: f32,
    size: f32,
    color: Rgba,
    scale: f32,
) {
    let half = size * 0.5;
    match style {
        HudCollapsedStyle::E05 => {
            // Meniscus top dock rectangle
            if let Some(p) = notch_meniscus_path(
                RectF::new(cx - half, cy - half * 0.45, size, half * 0.9),
                2.2,
                2.2,
            ) {
                stroke_solid(pixmap, &p, color, 1.05, LineCap::Round, scale);
            }
        }
        HudCollapsedStyle::Island => {
            // Floating horizontal pill with right dot
            if let Some(p) = capsule_path(RectF::new(cx - half, cy - half * 0.45, size, half * 0.9))
            {
                stroke_solid(pixmap, &p, color, 1.05, LineCap::Round, scale);
            }
            if let Some(d) = circle_path(cx + half * 0.42, cy, 1.3) {
                fill_solid(pixmap, &d, color, scale);
            }
        }
        HudCollapsedStyle::E01 => {
            // Twin side-by-side pills
            let left = RectF::new(cx - half, cy - half * 0.38, size * 0.54, half * 0.76);
            let right = RectF::new(cx + size * 0.12, cy - half * 0.38, size * 0.38, half * 0.76);
            if let Some(p) = capsule_path(left) {
                fill_solid(pixmap, &p, color, scale);
            }
            if let Some(p) = capsule_path(right) {
                stroke_solid(pixmap, &p, color, 1.0, LineCap::Round, scale);
            }
        }
        HudCollapsedStyle::E02 => {
            // Concentric watch tile
            if let Some(outer) = build_rounded_rect_path(
                RectF::new(cx - half * 0.84, cy - half * 0.84, size * 0.84, size * 0.84),
                2.5,
            ) {
                stroke_solid(pixmap, &outer, color, 1.0, LineCap::Round, scale);
            }
            if let Some(inner) = circle_path(cx, cy, half * 0.36) {
                stroke_solid(pixmap, &inner, color, 1.0, LineCap::Round, scale);
            }
        }
        HudCollapsedStyle::E03 => {
            // Hourglass silhouette
            let mut pb = PathBuilder::new();
            pb.move_to(cx - half * 0.6, cy - half * 0.78);
            pb.line_to(cx + half * 0.6, cy - half * 0.78);
            pb.line_to(cx - half * 0.6, cy + half * 0.78);
            pb.line_to(cx + half * 0.6, cy + half * 0.78);
            pb.close();
            if let Some(p) = pb.finish() {
                stroke_solid(pixmap, &p, color, 1.0, LineCap::Round, scale);
            }
        }
        HudCollapsedStyle::E04 => {
            // Orbiting atom
            if let Some(ring) = circle_path(cx, cy, half * 0.72) {
                stroke_solid(
                    pixmap,
                    &ring,
                    color.mul_alpha(0.75),
                    0.95,
                    LineCap::Round,
                    scale,
                );
            }
            if let Some(core) = circle_path(cx, cy, 1.6) {
                fill_solid(pixmap, &core, color, scale);
            }
            if let Some(sat) = circle_path(cx + half * 0.52, cy - half * 0.48, 1.2) {
                fill_solid(pixmap, &sat, color, scale);
            }
        }
        HudCollapsedStyle::E06 => {
            // Vertical LED blade rack
            for (idx, h_fac) in [0.85f32, 0.65, 0.45].iter().enumerate() {
                let bx = cx + (idx as f32 - 1.0) * (size * 0.30);
                let bh = size * 0.82 * h_fac;
                let r = RectF::new(bx - 1.0, cy + half * 0.42 - bh, 2.0, bh);
                if let Some(p) = capsule_path(r) {
                    fill_solid(pixmap, &p, color, scale);
                }
            }
        }
        HudCollapsedStyle::E07 => {
            // 2-key macropad
            let kw = size * 0.42;
            let kh = size * 0.62;
            for dx in [-size * 0.25, size * 0.25] {
                if let Some(p) = build_rounded_rect_path(
                    RectF::new(cx + dx - kw * 0.5, cy - kh * 0.5, kw, kh),
                    1.5,
                ) {
                    stroke_solid(pixmap, &p, color, 1.0, LineCap::Round, scale);
                }
            }
        }
        HudCollapsedStyle::E08 => {
            // Sonar concentric arcs
            if let Some(r1) = circle_path(cx, cy, half * 0.78) {
                stroke_solid(
                    pixmap,
                    &r1,
                    color.mul_alpha(0.6),
                    0.95,
                    LineCap::Round,
                    scale,
                );
            }
            if let Some(r2) = arc_path(cx, cy, half * 0.42, -60.0, 220.0) {
                stroke_solid(pixmap, &r2, color, 1.05, LineCap::Round, scale);
            }
            if let Some(dot) = circle_path(cx, cy, 1.2) {
                fill_solid(pixmap, &dot, color, scale);
            }
        }
        HudCollapsedStyle::E09 => {
            // Orb + dual micro pills
            if let Some(orb) = circle_path(cx - half * 0.36, cy, half * 0.40) {
                fill_solid(pixmap, &orb, color, scale);
            }
            for dy in [-half * 0.28, half * 0.28] {
                if let Some(pill) = capsule_path(RectF::new(
                    cx + half * 0.14,
                    cy + dy - 1.2,
                    half * 0.76,
                    2.4,
                )) {
                    fill_solid(pixmap, &pill, color, scale);
                }
            }
        }
        HudCollapsedStyle::E10 => {
            // Segmented horizontal ledger bar
            let bar_y = cy + half * 0.22;
            if let Some(top) = capsule_path(RectF::new(
                cx - half * 0.85,
                cy - half * 0.36,
                size * 0.85,
                2.0,
            )) {
                fill_solid(pixmap, &top, color.mul_alpha(0.65), scale);
            }
            for i in 0..3 {
                let sx = cx - half * 0.85 + i as f32 * (size * 0.30);
                if let Some(seg) = capsule_path(RectF::new(sx, bar_y, size * 0.23, 2.2)) {
                    fill_solid(pixmap, &seg, color, scale);
                }
            }
        }
        HudCollapsedStyle::Capsule => {
            // Wide rounded capsule
            if let Some(p) = capsule_path(RectF::new(
                cx - half * 0.94,
                cy - half * 0.54,
                size * 0.94,
                size * 0.54,
            )) {
                stroke_solid(pixmap, &p, color, 1.1, LineCap::Round, scale);
            }
        }
    }
}

/// Draws `BeaconMiniActiveGlyph` (`!` when waiting, breathing rotating 4-point star when active, muted star when idle).
#[allow(clippy::too_many_arguments)]
pub fn draw_beacon_mini_active_glyph(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    is_active: bool,
    is_waiting: bool,
    palette: &ThemePalette,
    anim_time_secs: f64,
    alpha_mul: f32,
    scale: f32,
) {
    if is_waiting {
        draw_exclamation(
            pixmap,
            cx,
            cy,
            size * 0.92,
            palette.waiting_title_accent.mul_alpha(alpha_mul),
            scale,
        );
    } else if is_active {
        let wave = (0.5 + 0.5 * (anim_time_secs * 2.8).sin()) as f32;
        let cur_size = size * (0.84 + 0.28 * wave);
        let deg = 18.0 * wave;
        let op = (0.62 + 0.38 * wave) * alpha_mul;
        draw_starburst(
            pixmap,
            cx,
            cy,
            cur_size,
            deg,
            palette.swatch_color.with_alpha(op),
            None,
            scale,
        );
    } else {
        draw_starburst(
            pixmap,
            cx,
            cy,
            size * 0.88,
            0.0,
            palette.tertiary_text.mul_alpha(0.60 * alpha_mul),
            None,
            scale,
        );
    }
}

/// Draws `SessionStatusGlyph` (18×18 leading status indicator in session cards and classic capsule).
#[allow(clippy::too_many_arguments)]
pub fn draw_session_status_glyph(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    phase: SessionPhase,
    palette: &ThemePalette,
    style_mode: HudStyleMode,
    anim_time_secs: f64,
    alpha_mul: f32,
    scale: f32,
) {
    let accent = if style_mode == HudStyleMode::Aurora
        && phase.is_active()
        && phase != SessionPhase::Waiting
    {
        if phase == SessionPhase::Thinking {
            Rgba::rgb(0.49, 0.83, 0.99)
        } else {
            Rgba::rgb(0.43, 0.91, 0.72)
        }
    } else {
        palette.ring_color(phase)
    };

    match phase {
        SessionPhase::Completed => {
            if let Some(c) = circle_path(cx, cy, 9.0) {
                fill_solid(
                    pixmap,
                    &c,
                    palette.done_check_bg.mul_alpha(alpha_mul),
                    scale,
                );
            }
            draw_checkmark(
                pixmap,
                cx,
                cy,
                8.2,
                1.7,
                palette.done_check_fg.mul_alpha(alpha_mul),
                scale,
            );
        }
        SessionPhase::Waiting => {
            if let Some(c) = circle_path(cx, cy, 9.0) {
                let bg_alpha = if palette.is_light { 0.22 } else { 0.26 };
                fill_solid(pixmap, &c, accent.with_alpha(bg_alpha * alpha_mul), scale);
            }
            draw_exclamation(
                pixmap,
                cx,
                cy,
                9.5,
                palette.waiting_title_accent.mul_alpha(alpha_mul),
                scale,
            );
        }
        SessionPhase::Error => {
            if let Some(c) = circle_path(cx, cy, 9.0) {
                fill_solid(pixmap, &c, accent.with_alpha(0.22 * alpha_mul), scale);
            }
            draw_exclamation(pixmap, cx, cy, 9.0, accent.mul_alpha(alpha_mul), scale);
        }
        p if p.is_active() => {
            let wave = (0.5 * (1.0 + (anim_time_secs * 2.85).sin())) as f32;
            let op = (0.48 + 0.52 * wave) * alpha_mul;
            let star_size = 15.0 * (0.84 + 0.30 * wave);
            let deg = 18.0 * wave;
            draw_starburst(
                pixmap,
                cx,
                cy,
                star_size,
                deg,
                accent.with_alpha(op),
                Some((accent.with_alpha(0.38 * wave * alpha_mul), 3.5)),
                scale,
            );
        }
        _ => {
            draw_starburst(
                pixmap,
                cx,
                cy,
                11.0,
                0.0,
                palette.tertiary_text.mul_alpha(0.55 * alpha_mul),
                None,
                scale,
            );
        }
    }
}

/// Computes exact logical width of `StageMilestoneCapsules`.
pub fn measure_stage_milestone_capsules(session: &SessionSnapshot) -> f32 {
    if let Some(ts) = &session.task_stats {
        if ts.total > 0 && ts.total <= 8 {
            let total = ts.total as usize;
            let done = ts.done as usize;
            let active_idx = (total - 1).min(done);
            let mut w = 0.0f32;
            for idx in 0..total {
                if idx > 0 {
                    w += 3.0;
                }
                if idx < done {
                    w += 10.0;
                } else if idx == active_idx && session.phase.is_active() {
                    w += 18.0;
                } else {
                    w += 5.5;
                }
            }
            return w;
        }
    }
    let stage = session.lifecycle_stage().clamp(1, 4);
    let mut w = 0.0f32;
    for idx in 1..=4u8 {
        if idx > 1 {
            w += 3.0;
        }
        if idx < stage {
            w += 11.0;
        } else if idx == stage && session.phase.is_active() {
            w += 20.0;
        } else {
            w += 6.0;
        }
    }
    w
}

/// Draws `StageMilestoneCapsules` aligned with right edge at `right_x`, centered vertically at `center_y`.
#[allow(clippy::too_many_arguments)]
pub fn draw_stage_milestone_capsules(
    pixmap: &mut Pixmap,
    right_x: f32,
    center_y: f32,
    session: &SessionSnapshot,
    palette: &ThemePalette,
    style_mode: HudStyleMode,
    pulse_tick: bool,
    alpha_mul: f32,
    scale: f32,
) {
    let done_color = if style_mode == HudStyleMode::Aurora {
        Rgba::rgb(0.43, 0.91, 0.72)
    } else {
        palette.ring_color(session.phase)
    };
    let active_color = if style_mode == HudStyleMode::Aurora {
        Rgba::rgb(0.49, 0.83, 0.99)
    } else {
        palette.ring_color(session.phase)
    };
    let track = if style_mode == HudStyleMode::Aurora {
        Rgba::white(0.24)
    } else {
        palette.ring_track_color
    };

    let total_w = measure_stage_milestone_capsules(session);
    let mut x = right_x - total_w;
    let h = 3.5f32;
    let y = center_y - h * 0.5;
    let pulse_a = if pulse_tick { 1.0 } else { 0.56 };

    if let Some(ts) = &session.task_stats {
        if ts.total > 0 && ts.total <= 8 {
            let total = ts.total as usize;
            let done = ts.done as usize;
            let active_idx = (total - 1).min(done);
            for idx in 0..total {
                let (w, col) = if idx < done {
                    (10.0, done_color.with_alpha(0.92 * alpha_mul))
                } else if idx == active_idx && session.phase.is_active() {
                    (18.0, active_color.with_alpha(pulse_a * alpha_mul))
                } else {
                    (5.5, track.mul_alpha(alpha_mul))
                };
                if let Some(p) = capsule_path(RectF::new(x, y, w, h)) {
                    fill_solid(pixmap, &p, col, scale);
                }
                x += w + 3.0;
            }
            return;
        }
    }

    let stage = session.lifecycle_stage().clamp(1, 4);
    for idx in 1..=4u8 {
        let (w, col) = if idx < stage {
            (11.0, done_color.with_alpha(0.92 * alpha_mul))
        } else if idx == stage && session.phase.is_active() {
            (20.0, active_color.with_alpha(pulse_a * alpha_mul))
        } else {
            (6.0, track.mul_alpha(alpha_mul))
        };
        if let Some(p) = capsule_path(RectF::new(x, y, w, h)) {
            fill_solid(pixmap, &p, col, scale);
        }
        x += w + 3.0;
    }
}

/// Draws `GlassProgressWash` clipped to `clip_path` inside `rect`.
#[allow(clippy::too_many_arguments)]
pub fn draw_glass_progress_wash(
    pixmap: &mut Pixmap,
    rect: RectF,
    clip_path: &Path,
    session: &SessionSnapshot,
    palette: &ThemePalette,
    now: DateTime<Utc>,
    anim_time_secs: f64,
    alpha_mul: f32,
    scale: f32,
) {
    if alpha_mul <= 0.002 || rect.width <= 1.0 || rect.height <= 1.0 {
        return;
    }
    let is_waiting = session.phase == SessionPhase::Waiting;
    let accent = palette.ring_color(session.phase);
    let wash_alpha: f32 = if palette.is_light {
        if is_waiting {
            0.12
        } else {
            0.09
        }
    } else if is_waiting {
        0.16
    } else {
        0.12
    };
    let progress = (session.estimated_progress(now) as f32).clamp(0.18, 1.0);
    let breath = if is_waiting {
        (0.68 + 0.32 * 0.5 * (1.0 + (anim_time_secs * 2.4).sin())) as f32
    } else {
        1.0
    };
    let soft_end = (progress + 0.16).min(1.0);
    let eff = wash_alpha * breath * alpha_mul;

    let stops = vec![
        GradientStop::new(0.0, accent.with_alpha(eff * 0.85).to_skia()),
        GradientStop::new(
            (progress * 0.78).clamp(0.01, 0.98),
            accent.with_alpha(eff * 0.55).to_skia(),
        ),
        GradientStop::new(soft_end.clamp(0.02, 1.0), accent.with_alpha(0.0).to_skia()),
    ];

    if let Some(shader) = LinearGradient::new(
        Point::from_xy(rect.x, rect.mid_y()),
        Point::from_xy(rect.max_x(), rect.mid_y()),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        let paint = Paint {
            shader,
            anti_alias: true,
            force_hq_pipeline: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            clip_path,
            &paint,
            FillRule::Winding,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

/// Draws `LivingAuroraMeshView` (deep indigo `#131626` + 2 drifting radial ocean-blue & aurora-mint
/// blobs animated ONLY when `is_animating` is true) clipped strictly to `clip_path`.
#[allow(clippy::too_many_arguments)]
pub fn draw_living_aurora_mesh(
    pixmap: &mut Pixmap,
    rect: RectF,
    clip_path: &Path,
    is_animating: bool,
    anim_time_secs: f64,
    opacity: f32,
    scale: f32,
) {
    if opacity <= 0.002 || rect.width <= 1.0 || rect.height <= 1.0 {
        return;
    }

    let ocean_blue = Rgba::rgb(0.23, 0.51, 0.96);
    let aurora_mint = Rgba::rgb(0.06, 0.73, 0.51);
    let base_indigo = Rgba::new(0.075, 0.086, 0.15, opacity.clamp(0.0, 1.0));

    // Base deep indigo fill clipped by clip_path.
    fill_solid(pixmap, clip_path, base_indigo, scale);

    // Use a mask matching clip_path so both radial blobs clip cleanly to rounded corners.
    let Some(mut mask) = Mask::new(pixmap.width(), pixmap.height()) else {
        return;
    };
    mask.fill_path(
        clip_path,
        FillRule::Winding,
        true,
        Transform::from_scale(scale, scale),
    );

    if is_animating {
        let t = anim_time_secs;
        let dx1 = (t * 0.72).sin() as f32 * 28.0;
        let dy1 = (t * 0.54).cos() as f32 * 16.0;
        let sc1 = 1.0 + 0.12 * (t * 0.65).sin() as f32;

        let dx2 = (t * 0.64).cos() as f32 * -26.0;
        let dy2 = (t * 0.50).sin() as f32 * -18.0;
        let sc2 = 1.0 + 0.12 * (t * 0.58).cos() as f32;

        let c1 = (rect.x + 34.0 + dx1, rect.y + 24.0 + dy1);
        let r1 = 125.0 * sc1;
        draw_masked_radial(
            pixmap,
            &mask,
            clip_path,
            c1,
            r1,
            &[
                (0.0, ocean_blue.with_alpha(0.55 * opacity)),
                (0.5, ocean_blue.with_alpha(0.18 * opacity)),
                (1.0, ocean_blue.with_alpha(0.0)),
            ],
            scale,
        );

        let c2 = (rect.max_x() - 28.0 + dx2, rect.max_y() - 20.0 + dy2);
        let r2 = 125.0 * sc2;
        draw_masked_radial(
            pixmap,
            &mask,
            clip_path,
            c2,
            r2,
            &[
                (0.0, aurora_mint.with_alpha(0.52 * opacity)),
                (0.5, aurora_mint.with_alpha(0.16 * opacity)),
                (1.0, aurora_mint.with_alpha(0.0)),
            ],
            scale,
        );
    } else {
        draw_masked_radial(
            pixmap,
            &mask,
            clip_path,
            (rect.x, rect.y),
            165.0,
            &[
                (0.0, ocean_blue.with_alpha(0.36 * opacity)),
                (1.0, ocean_blue.with_alpha(0.0)),
            ],
            scale,
        );
        draw_masked_radial(
            pixmap,
            &mask,
            clip_path,
            (rect.max_x(), rect.max_y()),
            165.0,
            &[
                (0.0, aurora_mint.with_alpha(0.32 * opacity)),
                (1.0, aurora_mint.with_alpha(0.0)),
            ],
            scale,
        );
    }
}

fn draw_masked_radial(
    pixmap: &mut Pixmap,
    mask: &Mask,
    clip_path: &Path,
    center: (f32, f32),
    radius: f32,
    stops: &[(f32, Rgba)],
    scale: f32,
) {
    let grad_stops: Vec<GradientStop> = stops
        .iter()
        .map(|(p, c)| GradientStop::new(p.clamp(0.0, 1.0), c.to_skia()))
        .collect();
    if let Some(shader) = tiny_skia::RadialGradient::new(
        Point::from_xy(center.0, center.1),
        0.0,
        Point::from_xy(center.0, center.1),
        radius.max(1.0),
        grad_stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        let paint = Paint {
            shader,
            anti_alias: true,
            force_hq_pipeline: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            clip_path,
            &paint,
            FillRule::Winding,
            Transform::from_scale(scale, scale),
            Some(mask),
        );
    }
}

/// Helper to draw a small circular gem/dot at polar angle `deg` (0 deg = 12 o'clock clockwise).
#[allow(clippy::too_many_arguments)]
pub fn draw_orbit_dot(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    orbit_radius: f32,
    angle_from_top_deg: f32,
    dot_radius: f32,
    color: Rgba,
    glow_radius: f32,
    scale: f32,
) {
    let rad = (angle_from_top_deg - 90.0) * (PI / 180.0);
    let x = cx + orbit_radius * rad.cos();
    let y = cy + orbit_radius * rad.sin();
    if glow_radius > 0.1 {
        if let Some(g) = circle_path(x, y, dot_radius + glow_radius) {
            fill_radial_gradient(
                pixmap,
                &g,
                (x, y),
                dot_radius + glow_radius,
                &[(0.0, color.mul_alpha(0.75)), (1.0, color.with_alpha(0.0))],
                scale,
            );
        }
    }
    if let Some(d) = circle_path(x, y, dot_radius) {
        fill_solid(pixmap, &d, color, scale);
    }

    // Silence unused import warning if fill_linear_gradient is only needed elsewhere.
    let _ = fill_linear_gradient;
}
