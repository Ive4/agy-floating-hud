//! Color palettes for all 5 `HudTheme` variants, 8 `SessionPhase` accents,
//! and multi-layer translucent vector glass drawing helpers using `tiny-skia`.

use hud_core::{FlashBanner, HudStyleMode, HudTheme, RectF, SessionPhase};
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Pixmap, Point, RadialGradient, Shader, SpreadMode, Stroke, Transform,
};

/// Straight (non-premultiplied) sRGBA color with components in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    pub const fn white(a: f32) -> Self {
        Self {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a,
        }
    }

    pub const fn black(a: f32) -> Self {
        Self {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a,
        }
    }

    pub const fn clear() -> Self {
        Self {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }
    }

    pub fn with_alpha(self, a: f32) -> Self {
        Self {
            a: a.clamp(0.0, 1.0),
            ..self
        }
    }

    pub fn mul_alpha(self, factor: f32) -> Self {
        Self {
            a: (self.a * factor).clamp(0.0, 1.0),
            ..self
        }
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
            a: self.a + (other.a - self.a) * t,
        }
    }

    pub fn to_skia(self) -> Color {
        Color::from_rgba(
            self.r.clamp(0.0, 1.0),
            self.g.clamp(0.0, 1.0),
            self.b.clamp(0.0, 1.0),
            self.a.clamp(0.0, 1.0),
        )
        .unwrap_or(Color::TRANSPARENT)
    }

    pub fn to_rgba_u8(self) -> [u8; 4] {
        [
            (self.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }
}

/// Complete resolved color palette matching `HudTheme` in `AgyFloatingHud.swift`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemePalette {
    pub theme: HudTheme,
    pub is_light: bool,
    pub swatch_color: Rgba,
    pub glass_gradient: [Rgba; 2],
    pub outer_border: [Rgba; 2],
    pub primary_text: Rgba,
    pub secondary_text: Rgba,
    pub tertiary_text: Rgba,
    pub divider_color: Rgba,
    pub control_bg: Rgba,
    pub control_active_bg: Rgba,
    pub active_card_fill: Rgba,
    pub active_card_hover_fill: Rgba,
    pub active_card_border: Rgba,
    pub done_card_fill: Rgba,
    pub done_card_hover_fill: Rgba,
    pub waiting_card_fill: Rgba,
    pub waiting_card_border: Rgba,
    pub waiting_title_accent: Rgba,
    pub waiting_detail_color: Rgba,
    pub ring_track_color: Rgba,
    pub done_check_bg: Rgba,
    pub done_check_fg: Rgba,
}

impl ThemePalette {
    pub fn for_theme(theme: HudTheme) -> Self {
        let is_light = theme.is_light();

        let swatch_color = match theme {
            HudTheme::Smoked => Rgba::rgb(0.38, 0.65, 0.98),
            HudTheme::Cosmos => Rgba::rgb(0.51, 0.67, 1.00),
            HudTheme::Bamboo => Rgba::rgb(0.55, 0.90, 0.53),
            HudTheme::Sapphire => Rgba::rgb(0.33, 0.78, 1.00),
            HudTheme::Pewter => Rgba::rgb(0.06, 0.46, 0.43),
        };

        let glass_gradient = match theme {
            HudTheme::Smoked => [Rgba::rgb(0.26, 0.28, 0.33), Rgba::rgb(0.17, 0.19, 0.23)],
            HudTheme::Cosmos => [Rgba::rgb(0.12, 0.14, 0.26), Rgba::rgb(0.08, 0.10, 0.19)],
            HudTheme::Bamboo => [Rgba::rgb(0.14, 0.18, 0.15), Rgba::rgb(0.09, 0.13, 0.11)],
            HudTheme::Sapphire => [Rgba::rgb(0.15, 0.22, 0.36), Rgba::rgb(0.10, 0.15, 0.27)],
            HudTheme::Pewter => [Rgba::rgb(0.88, 0.89, 0.92), Rgba::rgb(0.81, 0.83, 0.87)],
        };

        let outer_border = match theme {
            HudTheme::Smoked => [Rgba::white(0.38), Rgba::white(0.16)],
            HudTheme::Cosmos => [
                Rgba::new(0.78, 0.82, 1.00, 0.38),
                Rgba::new(0.78, 0.82, 1.00, 0.15),
            ],
            HudTheme::Bamboo => [
                Rgba::new(0.73, 0.97, 0.82, 0.34),
                Rgba::new(0.73, 0.97, 0.82, 0.14),
            ],
            HudTheme::Sapphire => [
                Rgba::new(0.65, 0.85, 1.00, 0.42),
                Rgba::new(0.65, 0.85, 1.00, 0.18),
            ],
            HudTheme::Pewter => [Rgba::white(0.88), Rgba::white(0.52)],
        };

        let primary_text = if is_light {
            Rgba::rgb(0.07, 0.09, 0.15)
        } else {
            Rgba::white(1.0)
        };

        let secondary_text = match theme {
            HudTheme::Smoked => Rgba::rgb(0.86, 0.89, 0.94),
            HudTheme::Cosmos => Rgba::rgb(0.88, 0.91, 1.00),
            HudTheme::Bamboo => Rgba::rgb(0.86, 0.99, 0.91),
            HudTheme::Sapphire => Rgba::rgb(0.85, 0.93, 1.00),
            HudTheme::Pewter => Rgba::rgb(0.22, 0.25, 0.32),
        };

        let tertiary_text = match theme {
            HudTheme::Smoked => Rgba::new(0.78, 0.83, 0.90, 0.88),
            HudTheme::Cosmos => Rgba::rgb(0.65, 0.71, 0.99),
            HudTheme::Bamboo => Rgba::rgb(0.64, 0.81, 0.66),
            HudTheme::Sapphire => Rgba::rgb(0.65, 0.83, 0.97),
            HudTheme::Pewter => Rgba::rgb(0.32, 0.37, 0.44),
        };

        let divider_color = if is_light {
            Rgba::new(0.07, 0.09, 0.15, 0.10)
        } else {
            Rgba::white(0.13)
        };

        let control_bg = if is_light {
            Rgba::new(0.06, 0.09, 0.16, 0.08)
        } else {
            Rgba::white(0.11)
        };

        let control_active_bg = if is_light {
            Rgba::new(0.06, 0.46, 0.43, 0.16)
        } else {
            Rgba::white(0.22)
        };

        let active_card_fill = match theme {
            HudTheme::Smoked => Rgba::white(0.12),
            HudTheme::Cosmos => Rgba::new(0.78, 0.82, 1.00, 0.10),
            HudTheme::Bamboo => Rgba::white(0.09),
            HudTheme::Sapphire => Rgba::new(0.58, 0.77, 0.99, 0.13),
            HudTheme::Pewter => Rgba::white(0.58),
        };

        let active_card_hover_fill = if is_light {
            Rgba::white(0.76)
        } else {
            Rgba::white(0.16)
        };

        let active_card_border = match theme {
            HudTheme::Smoked => Rgba::white(0.20),
            HudTheme::Cosmos => Rgba::new(0.78, 0.82, 1.00, 0.20),
            HudTheme::Bamboo => Rgba::new(0.73, 0.97, 0.82, 0.18),
            HudTheme::Sapphire => Rgba::new(0.73, 0.90, 0.99, 0.24),
            HudTheme::Pewter => Rgba::white(0.82),
        };

        let done_card_fill = if is_light {
            Rgba::white(0.36)
        } else {
            Rgba::white(0.06)
        };

        let done_card_hover_fill = if is_light {
            Rgba::white(0.54)
        } else {
            Rgba::white(0.10)
        };

        let waiting_card_fill = if is_light {
            Rgba::new(1.00, 0.96, 0.86, 0.88)
        } else {
            Rgba::new(0.98, 0.75, 0.14, 0.18)
        };

        let waiting_card_border = if is_light {
            Rgba::new(0.92, 0.65, 0.15, 0.65)
        } else {
            Rgba::new(0.99, 0.83, 0.30, 0.46)
        };

        let waiting_title_accent = if is_light {
            Rgba::rgb(0.68, 0.32, 0.04)
        } else {
            Rgba::rgb(0.99, 0.90, 0.54)
        };

        let waiting_detail_color = if is_light {
            Rgba::rgb(0.52, 0.25, 0.06)
        } else {
            Rgba::rgb(0.99, 0.95, 0.78)
        };

        let ring_track_color = match theme {
            HudTheme::Smoked => Rgba::white(0.20),
            HudTheme::Cosmos => Rgba::new(0.88, 0.91, 1.00, 0.20),
            HudTheme::Bamboo => Rgba::new(0.86, 0.99, 0.91, 0.20),
            HudTheme::Sapphire => Rgba::new(0.73, 0.90, 0.99, 0.22),
            HudTheme::Pewter => Rgba::new(0.06, 0.09, 0.16, 0.15),
        };

        let done_check_bg = match theme {
            HudTheme::Smoked | HudTheme::Cosmos => Rgba::new(0.32, 0.88, 0.66, 0.24),
            HudTheme::Bamboo => Rgba::new(0.55, 0.90, 0.53, 0.24),
            HudTheme::Sapphire => Rgba::new(0.22, 0.74, 0.97, 0.24),
            HudTheme::Pewter => Rgba::new(0.06, 0.46, 0.43, 0.16),
        };

        let done_check_fg = match theme {
            HudTheme::Smoked | HudTheme::Cosmos => Rgba::rgb(0.43, 0.91, 0.72),
            HudTheme::Bamboo => Rgba::rgb(0.53, 0.94, 0.67),
            HudTheme::Sapphire => Rgba::rgb(0.49, 0.83, 0.99),
            HudTheme::Pewter => Rgba::rgb(0.06, 0.46, 0.43),
        };

        Self {
            theme,
            is_light,
            swatch_color,
            glass_gradient,
            outer_border,
            primary_text,
            secondary_text,
            tertiary_text,
            divider_color,
            control_bg,
            control_active_bg,
            active_card_fill,
            active_card_hover_fill,
            active_card_border,
            done_card_fill,
            done_card_hover_fill,
            waiting_card_fill,
            waiting_card_border,
            waiting_title_accent,
            waiting_detail_color,
            ring_track_color,
            done_check_bg,
            done_check_fg,
        }
    }

    pub fn ring_color(&self, phase: SessionPhase) -> Rgba {
        match phase {
            SessionPhase::Thinking | SessionPhase::RunningTool => self.swatch_color,
            SessionPhase::Streaming => match self.theme {
                HudTheme::Smoked | HudTheme::Cosmos => Rgba::rgb(0.37, 0.92, 0.83),
                HudTheme::Bamboo => Rgba::rgb(0.65, 0.95, 0.64),
                HudTheme::Sapphire => Rgba::rgb(0.49, 0.91, 0.99),
                HudTheme::Pewter => Rgba::rgb(0.05, 0.58, 0.53),
            },
            SessionPhase::Waiting => {
                if self.is_light {
                    Rgba::rgb(0.85, 0.47, 0.02)
                } else {
                    Rgba::rgb(0.99, 0.83, 0.30)
                }
            }
            SessionPhase::Completed => self.done_check_fg,
            SessionPhase::Error => {
                if self.is_light {
                    Rgba::rgb(0.86, 0.15, 0.15)
                } else {
                    Rgba::rgb(0.98, 0.44, 0.52)
                }
            }
            SessionPhase::Canceled | SessionPhase::Idle => self.tertiary_text,
        }
    }

    pub fn beacon_emerald_fg(&self) -> Rgba {
        if self.is_light {
            Rgba::rgb(0.05, 0.48, 0.38)
        } else {
            Rgba::rgb(0.43, 0.93, 0.72)
        }
    }

    pub fn beacon_emerald_ring(&self) -> Rgba {
        if self.is_light {
            Rgba::rgb(0.06, 0.54, 0.42)
        } else {
            Rgba::rgb(0.25, 0.88, 0.64)
        }
    }
}

/// Exact `SessionPhase.accentColor` from `AgyFloatingHud.swift`.
pub fn phase_accent_color(phase: SessionPhase) -> Rgba {
    match phase {
        SessionPhase::Thinking => Rgba::rgb(0.38, 0.76, 1.00),
        SessionPhase::RunningTool => Rgba::rgb(0.50, 0.64, 1.00),
        SessionPhase::Waiting => Rgba::rgb(1.00, 0.80, 0.30),
        SessionPhase::Streaming => Rgba::rgb(0.34, 0.86, 0.78),
        SessionPhase::Completed => Rgba::rgb(0.32, 0.84, 0.54),
        SessionPhase::Error => Rgba::rgb(1.00, 0.42, 0.45),
        SessionPhase::Canceled => Rgba::rgb(0.66, 0.66, 0.66),
        SessionPhase::Idle => Rgba::rgb(0.62, 0.62, 0.62),
    }
}

/// Exact `SessionPhase.progressGradientColors` from `AgyFloatingHud.swift`.
pub fn phase_progress_gradient(phase: SessionPhase) -> [Rgba; 2] {
    match phase {
        SessionPhase::Thinking => [Rgba::rgb(0.30, 0.66, 0.98), Rgba::rgb(0.52, 0.84, 1.00)],
        SessionPhase::RunningTool => [Rgba::rgb(0.42, 0.56, 0.98), Rgba::rgb(0.62, 0.74, 1.00)],
        SessionPhase::Waiting => [Rgba::rgb(0.94, 0.68, 0.20), Rgba::rgb(1.00, 0.84, 0.40)],
        SessionPhase::Streaming => [Rgba::rgb(0.26, 0.78, 0.72), Rgba::rgb(0.46, 0.92, 0.82)],
        SessionPhase::Completed => [Rgba::rgb(0.28, 0.78, 0.52), Rgba::rgb(0.42, 0.88, 0.60)],
        SessionPhase::Error => [Rgba::rgb(0.94, 0.36, 0.40), Rgba::rgb(1.00, 0.52, 0.54)],
        SessionPhase::Canceled | SessionPhase::Idle => {
            [Rgba::rgb(0.56, 0.56, 0.56), Rgba::rgb(0.72, 0.72, 0.72)]
        }
    }
}

/// Exact `FlashBanner.color` from `AgyFloatingHud.swift`.
pub fn flash_banner_color(banner: &FlashBanner) -> Rgba {
    match banner {
        FlashBanner::Completed(_) => Rgba::rgb(0.32, 0.84, 0.54),
        FlashBanner::Waiting(_) => Rgba::rgb(1.00, 0.80, 0.30),
        FlashBanner::Error(_) => Rgba::rgb(1.00, 0.42, 0.45),
    }
}

/// Beacon surface tint variant matching `BeaconSurfaceModifier.Variant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeaconVariant {
    Primary,
    Emerald,
    Amber,
}

/// Computes normalized opacity parameters matching `HudRootView`.
pub fn resolve_glass_alphas(clamped_opacity: f64, is_light: bool) -> (f32, f32, f32) {
    let norm = ((clamped_opacity - 0.20) / (1.00 - 0.20)).clamp(0.0, 1.0) as f32;
    let blur_alpha = 0.45 + 0.55 * norm;
    let tint_alpha = if is_light {
        0.56 + 0.34 * norm
    } else {
        0.52 + 0.38 * norm
    };
    (norm, blur_alpha, tint_alpha)
}

/// Draws a multi-step soft drop shadow behind any path builder that accepts an expansion inset.
pub fn draw_soft_shadow<F>(
    pixmap: &mut Pixmap,
    scale: f32,
    color: Rgba,
    blur_radius: f32,
    offset_x: f32,
    offset_y: f32,
    build_expanded: F,
) where
    F: Fn(f32) -> Option<Path>,
{
    if color.a <= 0.002 || blur_radius <= 0.01 {
        return;
    }
    let steps = 10usize;
    let base_alpha = color.a;
    for i in (0..steps).rev() {
        let t = (i as f32 + 1.0) / steps as f32;
        let expand = blur_radius * t * 0.80;
        let falloff = (1.0 - t).powf(1.65);
        let step_alpha = base_alpha * (0.04 + 0.24 * falloff) * (5.0 / steps as f32);
        if step_alpha <= 0.001 {
            continue;
        }
        if let Some(path) = build_expanded(expand) {
            let mut paint = Paint::default();
            paint.set_color(color.with_alpha(step_alpha).to_skia());
            paint.anti_alias = true;
            let xf = Transform::from_translate(offset_x, offset_y).post_scale(scale, scale);
            pixmap.fill_path(&path, &paint, FillRule::Winding, xf, None);
        }
    }
}

/// Fills a path with a linear gradient from `start` to `end` in logical coordinates.
pub fn fill_linear_gradient(
    pixmap: &mut Pixmap,
    path: &Path,
    start: (f32, f32),
    end: (f32, f32),
    stops: &[(f32, Rgba)],
    scale: f32,
) {
    let grad_stops: Vec<GradientStop> = stops
        .iter()
        .map(|(pos, c)| GradientStop::new(pos.clamp(0.0, 1.0), c.to_skia()))
        .collect();
    if let Some(shader) = LinearGradient::new(
        Point::from_xy(start.0, start.1),
        Point::from_xy(end.0, end.1),
        grad_stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        let mut paint = Paint {
            shader,
            anti_alias: true,
            ..Paint::default()
        };
        paint.force_hq_pipeline = true;
        pixmap.fill_path(
            path,
            &paint,
            FillRule::Winding,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

/// Fills a path with a radial gradient centered at `(cx, cy)` with radius `r`.
pub fn fill_radial_gradient(
    pixmap: &mut Pixmap,
    path: &Path,
    center: (f32, f32),
    radius: f32,
    stops: &[(f32, Rgba)],
    scale: f32,
) {
    if radius <= 0.1 {
        return;
    }
    let grad_stops: Vec<GradientStop> = stops
        .iter()
        .map(|(pos, c)| GradientStop::new(pos.clamp(0.0, 1.0), c.to_skia()))
        .collect();
    if let Some(shader) = RadialGradient::new(
        Point::from_xy(center.0, center.1),
        0.0,
        Point::from_xy(center.0, center.1),
        radius,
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
            path,
            &paint,
            FillRule::Winding,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

/// Fills a path with a solid RGBA color.
pub fn fill_solid(pixmap: &mut Pixmap, path: &Path, color: Rgba, scale: f32) {
    if color.a <= 0.001 {
        return;
    }
    let mut paint = Paint::default();
    paint.set_color(color.to_skia());
    paint.anti_alias = true;
    pixmap.fill_path(
        path,
        &paint,
        FillRule::Winding,
        Transform::from_scale(scale, scale),
        None,
    );
}

/// Strokes a path with a solid RGBA color.
pub fn stroke_solid(
    pixmap: &mut Pixmap,
    path: &Path,
    color: Rgba,
    width: f32,
    cap: LineCap,
    scale: f32,
) {
    if color.a <= 0.001 || width <= 0.01 {
        return;
    }
    let mut paint = Paint::default();
    paint.set_color(color.to_skia());
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: cap,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(
        path,
        &paint,
        &stroke,
        Transform::from_scale(scale, scale),
        None,
    );
}

/// Strokes a path with a diagonal linear gradient (`topLeading -> bottomTrailing`).
pub fn stroke_linear_gradient(
    pixmap: &mut Pixmap,
    path: &Path,
    rect: RectF,
    colors: [Rgba; 2],
    width: f32,
    scale: f32,
) {
    if width <= 0.01 {
        return;
    }
    let stops = vec![
        GradientStop::new(0.0, colors[0].to_skia()),
        GradientStop::new(1.0, colors[1].to_skia()),
    ];
    let shader = LinearGradient::new(
        Point::from_xy(rect.x, rect.y),
        Point::from_xy(rect.max_x(), rect.max_y()),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap_or_else(|| Shader::SolidColor(colors[0].to_skia()));

    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(
        path,
        &paint,
        &stroke,
        Transform::from_scale(scale, scale),
        None,
    );
}

/// Renders a full multi-layer translucent vector glass fill (frosted backing +
/// diagonal theme gradient + subtle top specular highlight + optional ambient radial glow).
#[allow(clippy::too_many_arguments)]
pub fn fill_vector_glass(
    pixmap: &mut Pixmap,
    path: &Path,
    rect: RectF,
    fill_colors: [Rgba; 2],
    is_light: bool,
    blur_alpha: f32,
    tint_alpha: f32,
    ambient_glow: Option<(Rgba, f32)>,
    alpha_mul: f32,
    scale: f32,
) {
    if alpha_mul <= 0.002 {
        return;
    }

    // 1. Frosted neutral backdrop layer (emulates dense popover material without GPU blur).
    let frosted_base = if is_light {
        Rgba::new(0.92, 0.93, 0.96, (0.34 * blur_alpha * alpha_mul).min(0.95))
    } else {
        Rgba::new(0.06, 0.07, 0.11, (0.42 * blur_alpha * alpha_mul).min(0.96))
    };
    fill_solid(pixmap, path, frosted_base, scale);

    // 2. Primary theme diagonal linear gradient.
    let eff_tint = (tint_alpha * alpha_mul).clamp(0.0, 1.0);
    fill_linear_gradient(
        pixmap,
        path,
        (rect.x, rect.y),
        (rect.max_x(), rect.max_y()),
        &[
            (0.0, fill_colors[0].with_alpha(eff_tint)),
            (1.0, fill_colors[1].with_alpha(eff_tint)),
        ],
        scale,
    );

    // 3. Optional ambient top-left radial glow (classic expanded card accent).
    if let Some((glow_color, radius)) = ambient_glow {
        fill_radial_gradient(
            pixmap,
            path,
            (rect.x + rect.width * 0.08, rect.y + rect.height * 0.08),
            radius,
            &[
                (0.0, glow_color.mul_alpha(alpha_mul)),
                (1.0, glow_color.with_alpha(0.0)),
            ],
            scale,
        );
    }

    // 4. Subtle top-edge specular highlight for VisionOS-style luminous glass rim.
    let spec_top = if is_light {
        Rgba::white(0.32 * alpha_mul)
    } else {
        Rgba::white(0.11 * alpha_mul)
    };
    let spec_height = (rect.height * 0.35).clamp(6.0, 26.0);
    fill_linear_gradient(
        pixmap,
        path,
        (rect.x, rect.y),
        (rect.x, rect.y + spec_height),
        &[(0.0, spec_top), (1.0, Rgba::white(0.0))],
        scale,
    );
}

/// Resolves beacon fill colors and border colors matching `BeaconSurfaceModifier`.
pub fn beacon_surface_colors(
    palette: &ThemePalette,
    style_mode: HudStyleMode,
    variant: BeaconVariant,
) -> ([Rgba; 2], [Rgba; 2], f32) {
    let emerald_fill = if palette.is_light {
        [Rgba::rgb(0.86, 0.96, 0.92), Rgba::rgb(0.78, 0.92, 0.87)]
    } else {
        [Rgba::rgb(0.07, 0.22, 0.19), Rgba::rgb(0.04, 0.14, 0.13)]
    };
    let amber_fill = if palette.is_light {
        [Rgba::rgb(0.99, 0.94, 0.82), Rgba::rgb(0.96, 0.88, 0.70)]
    } else {
        [Rgba::rgb(0.25, 0.17, 0.07), Rgba::rgb(0.16, 0.11, 0.05)]
    };

    let fill = match variant {
        BeaconVariant::Primary => palette.glass_gradient,
        BeaconVariant::Emerald => emerald_fill,
        BeaconVariant::Amber => amber_fill,
    };

    let border = match variant {
        BeaconVariant::Primary => {
            if style_mode == HudStyleMode::Aurora {
                [Rgba::white(0.34), Rgba::new(0.43, 0.91, 0.72, 0.24)]
            } else {
                palette.outer_border
            }
        }
        BeaconVariant::Emerald => {
            if palette.is_light {
                [
                    Rgba::new(0.06, 0.58, 0.45, 0.50),
                    Rgba::new(0.06, 0.58, 0.45, 0.22),
                ]
            } else {
                [
                    Rgba::new(0.25, 0.88, 0.64, 0.48),
                    Rgba::new(0.25, 0.88, 0.64, 0.20),
                ]
            }
        }
        BeaconVariant::Amber => [
            Rgba::new(0.99, 0.76, 0.20, 0.68),
            Rgba::new(0.99, 0.76, 0.20, 0.26),
        ],
    };

    let line_width = if variant == BeaconVariant::Amber {
        1.15
    } else {
        1.0
    };

    (fill, border, line_width)
}

/// Builds a rounded rectangle path with continuous corner curves.
pub fn build_rounded_rect_path(rect: RectF, radius: f32) -> Option<Path> {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let r = radius.clamp(0.0, rect.width.min(rect.height) * 0.5);
    if r <= 0.01 {
        let mut pb = PathBuilder::new();
        pb.move_to(rect.x, rect.y);
        pb.line_to(rect.max_x(), rect.y);
        pb.line_to(rect.max_x(), rect.max_y());
        pb.line_to(rect.x, rect.max_y());
        pb.close();
        return pb.finish();
    }

    // Cubic approximation of quarter-circle with slight superellipse fullness (k = 0.56).
    let k = r * 0.56;
    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.max_x();
    let y1 = rect.max_y();

    let mut pb = PathBuilder::new();
    pb.move_to(x0 + r, y0);
    pb.line_to(x1 - r, y0);
    pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x0 + r, y1);
    pb.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
    pb.line_to(x0, y0 + r);
    pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
    pb.close();
    pb.finish()
}
