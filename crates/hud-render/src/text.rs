//! Single-initialization `cosmic-text` text engine (`FontSystem` + `SwashCache`)
//! with system UI + CJK + monospace discovery, width measurement, single-line ellipsis
//! truncation, and crisp premultiplied-alpha rasterization into `tiny_skia::Pixmap`.

use std::collections::HashMap;
use std::sync::Arc;

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, LayoutGlyph, Metrics, Shaping, SwashCache, SwashContent,
    Weight, Wrap,
};
use hud_core::RectF;
use tiny_skia::Pixmap;

use crate::palette::Rgba;

const MAX_TEXT_CACHE_ENTRIES: usize = 2048;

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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ShapedKey {
    text: String,
    size_bits: u32,
    style: FontStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TruncKey {
    text: String,
    max_w_half_px: u32,
    size_bits: u32,
    style: FontStyle,
}

struct ShapedLine {
    line_w: f32,
    line_height: f32,
    line_y: f32,
    glyphs: Vec<LayoutGlyph>,
}

/// Persistent `FontSystem` + `SwashCache` wrapper initialized once per `HudRenderer`.
pub struct TextEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
    ui_family: Option<String>,
    mono_family: Option<String>,
    shaped_cache: HashMap<ShapedKey, Arc<ShapedLine>>,
    trunc_cache: HashMap<TruncKey, Arc<str>>,
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEngine {
    /// Initializes system font discovery once, selecting preferred UI/CJK and monospace families.
    pub fn new() -> Self {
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

        #[cfg(target_os = "macos")]
        let font_system = build_macos_minimal_font_system(ui_candidates, mono_candidates);
        #[cfg(target_os = "windows")]
        let font_system = build_windows_minimal_font_system(ui_candidates, mono_candidates);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let font_system = FontSystem::new();

        let ui_family = find_installed_family_in_db(font_system.db(), ui_candidates);
        let mono_family = find_installed_family_in_db(font_system.db(), mono_candidates);

        Self {
            font_system,
            swash_cache: SwashCache::new(),
            ui_family,
            mono_family,
            shaped_cache: HashMap::new(),
            trunc_cache: HashMap::new(),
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

    fn get_or_shape(&mut self, text: &str, size_px: f32, style: FontStyle) -> Arc<ShapedLine> {
        let safe_size = size_px.max(4.0);
        let key = ShapedKey {
            text: text.to_string(),
            size_bits: safe_size.to_bits(),
            style,
        };
        if let Some(cached) = self.shaped_cache.get(&key) {
            return Arc::clone(cached);
        }

        let buffer = self.build_single_line_buffer(text, safe_size, style);
        let default_lh = (safe_size * 1.28).ceil();
        let shaped = if let Some(run) = buffer.layout_runs().next() {
            Arc::new(ShapedLine {
                line_w: run.line_w,
                line_height: run.line_height,
                line_y: run.line_y,
                glyphs: run.glyphs.to_vec(),
            })
        } else {
            Arc::new(ShapedLine {
                line_w: 0.0,
                line_height: default_lh,
                line_y: 0.0,
                glyphs: Vec::new(),
            })
        };

        if self.shaped_cache.len() >= MAX_TEXT_CACHE_ENTRIES {
            self.shaped_cache.clear();
        }
        self.shaped_cache.insert(key, Arc::clone(&shaped));
        shaped
    }

    /// Measures logical `(width, line_height)` of a single-line string.
    pub fn measure_text(&mut self, text: &str, size_px: f32, style: FontStyle) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, (size_px.max(4.0) * 1.28).ceil());
        }
        let shaped = self.get_or_shape(text, size_px, style);
        (shaped.line_w, shaped.line_height)
    }

    fn truncate_cached(
        &mut self,
        text: &str,
        max_width: f32,
        size_px: f32,
        style: FontStyle,
    ) -> Arc<str> {
        if text.is_empty() || max_width <= 0.0 {
            return Arc::from("");
        }
        let safe_size = size_px.max(4.0);
        let max_w_half_px = (max_width.max(0.0) * 2.0).floor() as u32;
        let key = TruncKey {
            text: text.to_string(),
            max_w_half_px,
            size_bits: safe_size.to_bits(),
            style,
        };
        if let Some(cached) = self.trunc_cache.get(&key) {
            return Arc::clone(cached);
        }

        let effective_max = max_w_half_px as f32 * 0.5;
        let shaped = self.get_or_shape(text, safe_size, style);
        let result: Arc<str> =
            if shaped.line_w <= effective_max.max(max_width) && shaped.line_w <= max_width {
                Arc::from(text)
            } else {
                let ellipsis = "…";
                let ell_shaped = self.get_or_shape(ellipsis, safe_size, style);
                if ell_shaped.line_w >= max_width {
                    Arc::from(ellipsis)
                } else {
                    let target_w = max_width - ell_shaped.line_w;
                    let mut best_end = 0usize;
                    for glyph in &shaped.glyphs {
                        let glyph_end_x = glyph.x + glyph.w;
                        if glyph_end_x <= target_w {
                            let cand = glyph.end.min(text.len());
                            if cand > best_end && text.is_char_boundary(cand) {
                                best_end = cand;
                            }
                        } else if glyph.start > best_end {
                            break;
                        }
                    }

                    let mut cut = best_end;
                    let mut candidate = String::with_capacity(cut + ellipsis.len());
                    loop {
                        candidate.clear();
                        candidate.push_str(text[..cut].trim_end());
                        candidate.push_str(ellipsis);
                        let (w, _) = self.measure_text(&candidate, safe_size, style);
                        if w <= max_width || cut == 0 {
                            break;
                        }
                        // Step back by one UTF-8 scalar if ligatures/kerning pushed width over limit.
                        if let Some((prev_idx, _)) = text[..cut].char_indices().next_back() {
                            cut = prev_idx;
                        } else {
                            cut = 0;
                        }
                    }
                    Arc::from(candidate.as_str())
                }
            };

        if self.trunc_cache.len() >= MAX_TEXT_CACHE_ENTRIES {
            self.trunc_cache.clear();
        }
        self.trunc_cache.insert(key, Arc::clone(&result));
        result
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
        self.truncate_cached(text, max_width, size_px, style)
            .to_string()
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
        let trunc_owned;
        let render_str = if let Some(limit) = max_width {
            trunc_owned = self.truncate_cached(text, limit, size_px, style);
            &*trunc_owned
        } else {
            text
        };
        if render_str.is_empty() {
            return 0.0;
        }

        let shaped = self.get_or_shape(render_str, size_px, style);
        if shaped.glyphs.is_empty() {
            return 0.0;
        }

        let line_w = shaped.line_w;
        let start_x = match align {
            TextAlign::Left => anchor_x,
            TextAlign::Center => anchor_x - line_w * 0.5,
            TextAlign::Right => anchor_x - line_w,
        };
        // Center glyph visual box around center_y (ascender sits ~0.35 * size above baseline center).
        let line_top = center_y - shaped.line_height * 0.5;
        let baseline_y = line_top + shaped.line_y;

        let pm_w = pixmap.width() as i32;
        let pm_h = pixmap.height() as i32;
        let (clip_x0, clip_y0, clip_x1, clip_y1) = if let Some(r) = clip_logical {
            (
                ((r.x * scale).floor() as i32).clamp(0, pm_w),
                ((r.y * scale).floor() as i32).clamp(0, pm_h),
                ((r.max_x() * scale).ceil() as i32).clamp(0, pm_w),
                ((r.max_y() * scale).ceil() as i32).clamp(0, pm_h),
            )
        } else {
            (0, 0, pm_w, pm_h)
        };
        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            return line_w;
        }

        let data = pixmap.data_mut();
        let src_rgb = color.to_rgba_u8();
        let base_alpha_u32 = (color.a.clamp(0.0, 1.0) * 255.0).round() as u32;
        if base_alpha_u32 == 0 {
            return line_w;
        }

        for glyph in shaped.glyphs.iter() {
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
            if gw <= 0 || gh <= 0 {
                continue;
            }

            let oy_start = (clip_y0 - gy).max(0);
            let oy_end = (clip_y1 - gy).min(gh);
            let ox_start = (clip_x0 - gx).max(0);
            let ox_end = (clip_x1 - gx).min(gw);
            if oy_start >= oy_end || ox_start >= ox_end {
                continue;
            }

            match image.content {
                SwashContent::Mask => {
                    let row_stride = gw as usize;
                    for oy in oy_start..oy_end {
                        let py = gy + oy;
                        let row_base = oy as usize * row_stride;
                        let pm_row = py as usize * pm_w as usize;
                        for ox in ox_start..ox_end {
                            let cov = image.data[row_base + ox as usize] as u32;
                            if cov == 0 {
                                continue;
                            }
                            let eff_a = ((cov * base_alpha_u32 + 127) / 255) as u8;
                            if eff_a == 0 {
                                continue;
                            }
                            blend_premul_pixel_u8(
                                data,
                                pm_row + (gx + ox) as usize,
                                src_rgb[0],
                                src_rgb[1],
                                src_rgb[2],
                                eff_a,
                            );
                        }
                    }
                }
                SwashContent::Color => {
                    let row_stride = gw as usize * 4;
                    for oy in oy_start..oy_end {
                        let py = gy + oy;
                        let row_base = oy as usize * row_stride;
                        let pm_row = py as usize * pm_w as usize;
                        for ox in ox_start..ox_end {
                            let idx = row_base + ox as usize * 4;
                            let a = image.data[idx + 3] as u32;
                            if a == 0 {
                                continue;
                            }
                            let eff_a = ((a * base_alpha_u32 + 127) / 255) as u8;
                            if eff_a == 0 {
                                continue;
                            }
                            blend_premul_pixel_u8(
                                data,
                                pm_row + (gx + ox) as usize,
                                image.data[idx],
                                image.data[idx + 1],
                                image.data[idx + 2],
                                eff_a,
                            );
                        }
                    }
                }
                SwashContent::SubpixelMask => {
                    let row_stride = gw as usize * 3;
                    for oy in oy_start..oy_end {
                        let py = gy + oy;
                        let row_base = oy as usize * row_stride;
                        let pm_row = py as usize * pm_w as usize;
                        for ox in ox_start..ox_end {
                            let idx = row_base + ox as usize * 3;
                            let cr = image.data[idx] as u32;
                            let cg = image.data[idx + 1] as u32;
                            let cb = image.data[idx + 2] as u32;
                            let cov = (cr + cg + cb) / 3;
                            if cov == 0 {
                                continue;
                            }
                            let eff_a = ((cov * base_alpha_u32 + 127) / 255) as u8;
                            if eff_a == 0 {
                                continue;
                            }
                            blend_premul_pixel_u8(
                                data,
                                pm_row + (gx + ox) as usize,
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

/// Fast integer Porter-Duff source-over blending into `tiny_skia::Pixmap`'s premultiplied RGBA8888 buffer.
#[inline]
fn blend_premul_pixel_u8(data: &mut [u8], pixel_index: usize, sr: u8, sg: u8, sb: u8, sa: u8) {
    let base = pixel_index * 4;
    if base + 3 >= data.len() || sa == 0 {
        return;
    }
    let sa32 = sa as u32;
    let inv_sa = 255 - sa32;
    let src_r = (sr as u32 * sa32 + 127) / 255;
    let src_g = (sg as u32 * sa32 + 127) / 255;
    let src_b = (sb as u32 * sa32 + 127) / 255;

    let dst_r = data[base] as u32;
    let dst_g = data[base + 1] as u32;
    let dst_b = data[base + 2] as u32;
    let dst_a = data[base + 3] as u32;

    data[base] = (src_r + (dst_r * inv_sa + 127) / 255).min(255) as u8;
    data[base + 1] = (src_g + (dst_g * inv_sa + 127) / 255).min(255) as u8;
    data[base + 2] = (src_b + (dst_b * inv_sa + 127) / 255).min(255) as u8;
    data[base + 3] = (sa32 + (dst_a * inv_sa + 127) / 255).min(255) as u8;
}

#[cfg(target_os = "macos")]
fn find_macos_pingfang_path() -> Option<std::path::PathBuf> {
    let direct = std::path::Path::new("/System/Library/Fonts/PingFang.ttc");
    if direct.is_file() {
        return Some(direct.to_path_buf());
    }
    let assets_root = std::path::Path::new("/System/Library/AssetsV2");
    let entries = std::fs::read_dir(assets_root).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("com_apple_MobileAsset_Font") {
            continue;
        }
        let Ok(sub_entries) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for sub in sub_entries.flatten() {
            let candidate = sub.path().join("AssetData").join("PingFang.ttc");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn build_macos_minimal_font_system(ui_candidates: &[&str], mono_candidates: &[&str]) -> FontSystem {
    let mut db = cosmic_text::fontdb::Database::new();

    if let Some(pingfang) = find_macos_pingfang_path() {
        let _ = db.load_font_file(pingfang);
    }

    const FIXED_PATHS: &[&str] = &[
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/SFNSMono.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "/System/Library/Fonts/HelveticaNeue.ttc",
        "/System/Library/Fonts/CJKSymbolsFallback.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
    ];
    for p in FIXED_PATHS {
        let path = std::path::Path::new(p);
        if path.is_file() {
            let _ = db.load_font_file(path);
        }
    }

    let mut ui_found = find_installed_family_in_db(&db, ui_candidates);
    let mut mono_found = find_installed_family_in_db(&db, mono_candidates);
    if db.is_empty() || ui_found.is_none() {
        db.load_system_fonts();
        ui_found = find_installed_family_in_db(&db, ui_candidates);
        mono_found = find_installed_family_in_db(&db, mono_candidates);
    }

    if let Some(ref ui) = ui_found {
        db.set_sans_serif_family(ui.clone());
    }
    if let Some(ref mono) = mono_found {
        db.set_monospace_family(mono.clone());
    }

    FontSystem::new_with_locale_and_db("zh-Hans".to_string(), db)
}

#[cfg(target_os = "windows")]
fn build_windows_minimal_font_system(
    ui_candidates: &[&str],
    mono_candidates: &[&str],
) -> FontSystem {
    let mut db = cosmic_text::fontdb::Database::new();

    let fonts_dir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("Fonts");

    const FIXED_FILES: &[&str] = &[
        "msyh.ttc",
        "msyhbd.ttc",
        "msyhl.ttc",
        "segoeui.ttf",
        "segoeuib.ttf",
        "seguisb.ttf",
        "segoeuil.ttf",
        "consola.ttf",
        "consolab.ttf",
        "arial.ttf",
        "arialbd.ttf",
        "seguisym.ttf",
    ];
    for file in FIXED_FILES {
        let path = fonts_dir.join(file);
        if path.is_file() {
            let _ = db.load_font_file(path);
        }
    }

    let mut ui_found = find_installed_family_in_db(&db, ui_candidates);
    let mut mono_found = find_installed_family_in_db(&db, mono_candidates);
    if db.is_empty() || ui_found.is_none() {
        db.load_system_fonts();
        ui_found = find_installed_family_in_db(&db, ui_candidates);
        mono_found = find_installed_family_in_db(&db, mono_candidates);
    }

    if let Some(ref ui) = ui_found {
        db.set_sans_serif_family(ui.clone());
    }
    if let Some(ref mono) = mono_found {
        db.set_monospace_family(mono.clone());
    }

    FontSystem::new_with_locale_and_db("zh-Hans".to_string(), db)
}

fn find_installed_family_in_db(
    db: &cosmic_text::fontdb::Database,
    candidates: &[&str],
) -> Option<String> {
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
