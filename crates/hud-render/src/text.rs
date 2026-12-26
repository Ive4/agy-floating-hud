//! Single-initialization `cosmic-text` text engine (`FontSystem` + `SwashCache`)
//! with system UI + CJK + monospace discovery, width measurement, single-line ellipsis
//! truncation, and crisp premultiplied-alpha rasterization into `tiny_skia::Pixmap`.

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, Wrap,
};
use hud_core::RectF;
use tiny_skia::Pixmap;

use crate::palette::Rgba;

/// Typography style presets mirroring `AgyFloatingHud.swift` `.font(.system(...))`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontStyle {
    UiRegular,
    UiMedium,
    UiSemibold,
    UiBold,
    MonoRegular,
    MonoMedium,
    MonoSemibold,
    MonoBold,
    MonoHeavy,
}

impl FontStyle {
    pub const fn is_mono(self) -> bool {
        matches!(
            self,
            Self::MonoRegular
                | Self::MonoMedium
                | Self::MonoSemibold
                | Self::MonoBold
                | Self::MonoHeavy
        )
    }

    pub const fn weight(self) -> Weight {
        match self {
            Self::UiRegular | Self::MonoRegular => Weight::NORMAL,
            Self::UiMedium | Self::MonoMedium => Weight::MEDIUM,
            Self::UiSemibold | Self::MonoSemibold => Weight::SEMIBOLD,
            Self::UiBold | Self::MonoBold => Weight::BOLD,
            Self::MonoHeavy => Weight::EXTRA_BOLD,
        }
    }
}

/// Horizontal text alignment relative to the anchor `x` coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

/// Persistent `FontSystem` + `SwashCache` wrapper initialized once per `HudRenderer`.
pub struct TextEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
    ui_family: Option<String>,
    mono_family: Option<String>,
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEngine {
    /// Initializes system font discovery once, selecting preferred UI/CJK and monospace families.
    pub fn new() -> Self {
        let font_system = FontSystem::new();
        let ui_candidates: &[&str] = if cfg!(target_os = "macos") {
            &[
                "PingFang SC",
                "SF Pro Text",
                "Hiragino Sans GB",
                "Helvetica Neue",
            ]
        } else if cfg!(target_os = "windows") {
            &["Microsoft YaHei UI", "Segoe UI", "Microsoft YaHei", "Arial"]
        } else {
            &[
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "WenQuanYi Zen Hei",
                "DejaVu Sans",
                "Liberation Sans",
            ]
        };

        let mono_candidates: &[&str] = if cfg!(target_os = "macos") {
            &["SF Mono", "Menlo", "Monaco", "PingFang SC"]
        } else if cfg!(target_os = "windows") {
            &["Consolas", "Cascadia Mono", "Microsoft YaHei UI"]
        } else {
            &[
                "Noto Sans Mono CJK SC",
                "DejaVu Sans Mono",
                "Liberation Mono",
                "WenQuanYi Zen Hei Mono",
            ]
        };

        let ui_family = find_installed_family(&font_system, ui_candidates);
        let mono_family = find_installed_family(&font_system, mono_candidates);

        Self {
            font_system,
            swash_cache: SwashCache::new(),
            ui_family,
            mono_family,
        }
    }

    /// Returns the chosen system UI family name, if a preferred font was discovered.
    pub fn ui_family(&self) -> Option<&str> {
        self.ui_family.as_deref()
    }

    /// Returns the chosen system monospace family name, if a preferred font was discovered.
    pub fn mono_family(&self) -> Option<&str> {
        self.mono_family.as_deref()
    }

    fn attrs_for<'a>(&'a self, style: FontStyle) -> Attrs<'a> {
        let family = if style.is_mono() {
            match self.mono_family.as_deref() {
                Some(name) => Family::Name(name),
                None => Family::Monospace,
            }
        } else {
            match self.ui_family.as_deref() {
                Some(name) => Family::Name(name),
                None => Family::SansSerif,
            }
        };
        Attrs::new().family(family).weight(style.weight())
    }

    fn build_single_line_buffer(&mut self, text: &str, size_px: f32, style: FontStyle) -> Buffer {
        let safe_size = size_px.max(4.0);
        let line_height = (safe_size * 1.28).ceil();
        let metrics = Metrics::new(safe_size, line_height);
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, Some(line_height * 2.0));
        let attrs = self.attrs_for(style);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        buffer
    }

    /// Measures logical `(width, line_height)` of a single-line string.
    pub fn measure_text(&mut self, text: &str, size_px: f32, style: FontStyle) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, (size_px.max(4.0) * 1.28).ceil());
        }
        let buffer = self.build_single_line_buffer(text, size_px, style);
        let mut width = 0.0f32;
        let mut height = (size_px.max(4.0) * 1.28).ceil();
        if let Some(run) = buffer.layout_runs().next() {
            width = run.line_w;
            height = run.line_height;
        }
        (width, height)
    }

    /// Truncates a single line of text with a trailing `"…"` so it fits within `max_width`.
    pub fn truncate_single_line(
        &mut self,
        text: &str,
        max_width: f32,
        size_px: f32,
        style: FontStyle,
    ) -> String {
        if text.is_empty() || max_width <= 0.0 {
            return String::new();
        }
        let (full_w, _) = self.measure_text(text, size_px, style);
        if full_w <= max_width {
            return text.to_string();
        }

        let ellipsis = "…";
        let (ell_w, _) = self.measure_text(ellipsis, size_px, style);
        if ell_w >= max_width {
            return ellipsis.to_string();
        }

        let chars: Vec<char> = text.chars().collect();
        let mut lo = 0usize;
        let mut hi = chars.len();
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let mut candidate: String = chars[..mid].iter().collect();
            candidate.push('…');
            let (w, _) = self.measure_text(&candidate, size_px, style);
            if w <= max_width {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }

        let mut out: String = chars[..lo].iter().collect();
        let trimmed = out.trim_end().to_string();
        out = trimmed;
        out.push('…');
        out
    }

    /// Draws crisp alpha-blended single-line text vertically centered around `center_y`.
    /// If `max_width` is `Some(w)`, text is automatically ellipsized to fit inside `w`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_centered_y(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        anchor_x: f32,
        center_y: f32,
        max_width: Option<f32>,
        size_px: f32,
        style: FontStyle,
        color: Rgba,
        align: TextAlign,
        clip_logical: Option<RectF>,
        scale: f32,
    ) -> f32 {
        if text.is_empty() || color.a <= 0.002 {
            return 0.0;
        }
        let owned;
        let render_str = if let Some(limit) = max_width {
            owned = self.truncate_single_line(text, limit, size_px, style);
            owned.as_str()
        } else {
            text
        };
        if render_str.is_empty() {
            return 0.0;
        }

        let buffer = self.build_single_line_buffer(render_str, size_px, style);
        let Some(run) = buffer.layout_runs().next() else {
            return 0.0;
        };

        let line_w = run.line_w;
        let start_x = match align {
            TextAlign::Left => anchor_x,
            TextAlign::Center => anchor_x - line_w * 0.5,
            TextAlign::Right => anchor_x - line_w,
        };
        // Center glyph visual box around center_y (ascender sits ~0.35 * size above baseline center).
        let line_top = center_y - run.line_height * 0.5;
        let baseline_y = line_top + run.line_y;

        let clip_px = clip_logical.map(|r| {
            (
                (r.x * scale).floor() as i32,
                (r.y * scale).floor() as i32,
                (r.max_x() * scale).ceil() as i32,
                (r.max_y() * scale).ceil() as i32,
            )
        });

        let pm_w = pixmap.width() as i32;
        let pm_h = pixmap.height() as i32;
        let data = pixmap.data_mut();
        let src_rgb = color.to_rgba_u8();
        let base_alpha = color.a.clamp(0.0, 1.0);

        for glyph in run.glyphs.iter() {
            let physical = glyph.physical((start_x * scale, baseline_y * scale), scale);
            let Some(image) = self
                .swash_cache
                .get_image(&mut self.font_system, physical.cache_key)
                .as_ref()
            else {
                continue;
            };

            let gx = physical.x + image.placement.left;
            let gy = physical.y - image.placement.top;
            let gw = image.placement.width as i32;
            let gh = image.placement.height as i32;

            match image.content {
                SwashContent::Mask => {
                    let mut idx = 0usize;
                    for oy in 0..gh {
                        let py = gy + oy;
                        if py < 0 || py >= pm_h {
                            idx += gw as usize;
                            continue;
                        }
                        if let Some((_, cy0, _, cy1)) = clip_px {
                            if py < cy0 || py >= cy1 {
                                idx += gw as usize;
                                continue;
                            }
                        }
                        for ox in 0..gw {
                            let cov = image.data[idx];
                            idx += 1;
                            if cov == 0 {
                                continue;
                            }
                            let px = gx + ox;
                            if px < 0 || px >= pm_w {
                                continue;
                            }
                            if let Some((cx0, _, cx1, _)) = clip_px {
                                if px < cx0 || px >= cx1 {
                                    continue;
                                }
                            }
                            let eff_a = ((cov as f32 / 255.0) * base_alpha).clamp(0.0, 1.0);
                            blend_premul_pixel(
                                data,
                                (py * pm_w + px) as usize,
                                src_rgb[0],
                                src_rgb[1],
                                src_rgb[2],
                                eff_a,
                            );
                        }
                    }
                }
                SwashContent::Color => {
                    let mut idx = 0usize;
                    for oy in 0..gh {
                        let py = gy + oy;
                        if py < 0 || py >= pm_h {
                            idx += (gw as usize) * 4;
                            continue;
                        }
                        if let Some((_, cy0, _, cy1)) = clip_px {
                            if py < cy0 || py >= cy1 {
                                idx += (gw as usize) * 4;
                                continue;
                            }
                        }
                        for ox in 0..gw {
                            let r = image.data[idx];
                            let g = image.data[idx + 1];
                            let b = image.data[idx + 2];
                            let a = image.data[idx + 3];
                            idx += 4;
                            if a == 0 {
                                continue;
                            }
                            let px = gx + ox;
                            if px < 0 || px >= pm_w {
                                continue;
                            }
                            if let Some((cx0, _, cx1, _)) = clip_px {
                                if px < cx0 || px >= cx1 {
                                    continue;
                                }
                            }
                            let eff_a = ((a as f32 / 255.0) * base_alpha).clamp(0.0, 1.0);
                            blend_premul_pixel(data, (py * pm_w + px) as usize, r, g, b, eff_a);
                        }
                    }
                }
                SwashContent::SubpixelMask => {
                    let mut idx = 0usize;
                    for oy in 0..gh {
                        let py = gy + oy;
                        if py < 0 || py >= pm_h {
                            idx += (gw as usize) * 3;
                            continue;
                        }
                        for ox in 0..gw {
                            let cr = image.data[idx] as u16;
                            let cg = image.data[idx + 1] as u16;
                            let cb = image.data[idx + 2] as u16;
                            idx += 3;
                            let cov = ((cr + cg + cb) / 3) as u8;
                            if cov == 0 {
                                continue;
                            }
                            let px = gx + ox;
                            if px < 0 || px >= pm_w {
                                continue;
                            }
                            if let Some((cx0, cy0, cx1, cy1)) = clip_px {
                                if px < cx0 || px >= cx1 || py < cy0 || py >= cy1 {
                                    continue;
                                }
                            }
                            let eff_a = ((cov as f32 / 255.0) * base_alpha).clamp(0.0, 1.0);
                            blend_premul_pixel(
                                data,
                                (py * pm_w + px) as usize,
                                src_rgb[0],
                                src_rgb[1],
                                src_rgb[2],
                                eff_a,
                            );
                        }
                    }
                }
            }
        }

        line_w
    }
}

/// Porter-Duff source-over blending into `tiny_skia::Pixmap`'s premultiplied RGBA8888 buffer.
#[inline]
fn blend_premul_pixel(data: &mut [u8], pixel_index: usize, sr: u8, sg: u8, sb: u8, sa: f32) {
    let base = pixel_index * 4;
    if base + 3 >= data.len() || sa <= 0.001 {
        return;
    }
    let inv_sa = 1.0 - sa;
    let src_r = sr as f32 * sa;
    let src_g = sg as f32 * sa;
    let src_b = sb as f32 * sa;
    let src_a = 255.0 * sa;

    let dst_r = data[base] as f32;
    let dst_g = data[base + 1] as f32;
    let dst_b = data[base + 2] as f32;
    let dst_a = data[base + 3] as f32;

    data[base] = (src_r + dst_r * inv_sa).round().clamp(0.0, 255.0) as u8;
    data[base + 1] = (src_g + dst_g * inv_sa).round().clamp(0.0, 255.0) as u8;
    data[base + 2] = (src_b + dst_b * inv_sa).round().clamp(0.0, 255.0) as u8;
    data[base + 3] = (src_a + dst_a * inv_sa).round().clamp(0.0, 255.0) as u8;
}

fn find_installed_family(font_system: &FontSystem, candidates: &[&str]) -> Option<String> {
    let db = font_system.db();
    for &wanted in candidates {
        for face in db.faces() {
            if face
                .families
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(wanted))
            {
                return Some(wanted.to_string());
            }
        }
    }
    None
}
