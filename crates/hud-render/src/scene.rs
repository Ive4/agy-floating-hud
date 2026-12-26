//! Unified `HudRenderer` + `HudScene::render(...)` producing tightly bounded
//! premultiplied `Pixmap` frames, exact analytical `HitMap`, and `render_headless_gallery`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{Duration as ChronoDuration, Utc};
use hud_core::{
    DateTime, DisplayMetrics, FlashBanner, HorizontalZone, HudCanvasMetrics, HudCollapsedStyle,
    HudEngineSnapshot, HudHoverMorph, HudSettings, HudStyleMode, HudTheme, NotchScreenMetrics,
    RectF, SessionPhase, SessionSnapshot, TaskChecklistStats,
};
use tiny_skia::{
    BlendMode, FillRule, FilterQuality, LineCap, Mask, Path as SkiaPath, Pixmap, PixmapPaint,
    Transform,
};

use crate::beacons::{draw_beacon_with_overlay, measure_beacon, BeaconRenderContext};
use crate::expanded::{draw_expanded, measure_expanded, ExpandedRenderContext, NOTCH_BODY_WIDTH};
use crate::palette::{
    build_rounded_rect_path, draw_soft_shadow, fill_solid, fill_vector_glass, flash_banner_color,
    resolve_glass_alphas, stroke_linear_gradient, stroke_solid, Rgba, ThemePalette,
};
use crate::shapes::{draw_living_aurora_mesh, notch_meniscus_path, notch_meniscus_rim_path};
use crate::springs::clamp01;
use crate::text::TextEngine;

/// Interactive hit target inside a rendered HUD frame.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HitTarget {
    JumpSession(String),
    DismissSession(String),
    ClearCompleted,
    CycleStyle,
    CycleTheme,
    CycleCollapsed,
    TogglePin,
    HideHud,
    TapCollapsed,
    DragRegion,
}

/// Single interactive region in virtual `500x600` canvas logical coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct HitRegion {
    pub rect: RectF,
    pub target: HitTarget,
}

/// Exact analytical hit-test map emitted alongside every `RenderFrame`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HitMap {
    pub regions: Vec<HitRegion>,
}

impl HitMap {
    pub fn new() -> Self {
        Self {
            regions: Vec::new(),
        }
    }

    pub fn push(&mut self, rect: RectF, target: HitTarget) {
        if !rect.is_empty() {
            self.regions.push(HitRegion { rect, target });
        }
    }

    /// Hit-tests in virtual `500x600` canvas coordinates (last-drawn topmost control wins).
    pub fn hit_test(&self, canvas_x: f32, canvas_y: f32) -> Option<&HitTarget> {
        self.regions
            .iter()
            .rev()
            .find(|r| r.rect.contains(canvas_x, canvas_y))
            .map(|r| &r.target)
    }

    /// Hit-tests in tight frame-local logical coordinates (`0..logical_bounds.width`).
    pub fn hit_test_frame_local(
        &self,
        local_x: f32,
        local_y: f32,
        logical_bounds: RectF,
    ) -> Option<&HitTarget> {
        self.hit_test(local_x + logical_bounds.x, local_y + logical_bounds.y)
    }

    /// Returns `true` if `(canvas_x, canvas_y)` hits any interactive HUD surface.
    /// Transparent air gaps in S10 Frameless mode return `false`.
    pub fn is_interactive_point(&self, canvas_x: f32, canvas_y: f32) -> bool {
        self.hit_test(canvas_x, canvas_y).is_some()
    }

    /// Returns all interactive rectangles (useful for X11 `SHAPE` input mask union).
    pub fn interactive_rects(&self) -> Vec<RectF> {
        self.regions.iter().map(|r| r.rect).collect()
    }
}

/// Descriptor for a collapsed active starburst animated purely on the GPU (e.g. macOS `CALayer`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuStarOverlay {
    pub canvas_cx: f32,
    pub canvas_cy: f32,
    pub size: f32,
    pub color: Rgba,
}

/// Renders a standalone upright 4-point starburst sprite into a tight premultiplied RGBA8888 buffer.
pub fn render_star_sprite_rgba(
    box_size: f32,
    star_size: f32,
    color: Rgba,
    scale: f32,
) -> (u32, u32, Vec<u8>) {
    let safe_scale = scale.clamp(1.0, 4.0);
    let dim_px = (box_size * safe_scale).ceil().max(1.0) as u32;
    let mut pixmap =
        Pixmap::new(dim_px, dim_px).unwrap_or_else(|| Pixmap::new(1, 1).expect("1x1 pixmap"));
    let center = box_size * 0.5;
    crate::shapes::draw_starburst(
        &mut pixmap,
        center,
        center,
        star_size,
        0.0,
        color,
        None,
        safe_scale,
    );
    (dim_px, dim_px, pixmap.take())
}

/// Tightly bounded rendered HUD frame ready for native OS presentation.
#[derive(Debug, Clone)]
pub struct RenderFrame {
    pub width_px: u32,
    pub height_px: u32,
    pub scale_factor: f32,
    /// Tight bounding rectangle inside the `500x600` virtual canvas (includes shadow padding).
    pub logical_bounds: RectF,
    /// Tight visible interactive content bounds inside the `500x600` virtual canvas (excludes outer shadow bleed).
    pub active_rect: RectF,
    /// Tight premultiplied RGBA8888 pixel buffer (`width_px * height_px * 4` bytes).
    pub rgba_pixels: Arc<Vec<u8>>,
    /// Analytical hit map in virtual `500x600` canvas coordinates.
    pub hit_map: HitMap,
    /// Telemetry flag: guaranteed `false` when collapsed (`width_progress == 0 && height_progress == 0`).
    pub expanded_rendered: bool,
    /// Optional GPU-offloaded active starburst overlay positioned in virtual `500x600` canvas coordinates.
    pub gpu_star_overlay: Option<GpuStarOverlay>,
}

impl RenderFrame {
    /// Converts premultiplied RGBA8888 pixels to premultiplied BGRA8888
    /// (required by Windows `UpdateLayeredWindow` and X11 `PutImage`).
    pub fn bgra_pixels(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba_pixels.len());
        for px in self.rgba_pixels.as_chunks::<4>().0 {
            out.push(px[2]);
            out.push(px[1]);
            out.push(px[0]);
            out.push(px[3]);
        }
        out
    }

    /// Encodes the rendered frame as a standard straight-alpha RGBA PNG byte buffer.
    pub fn encode_png_bytes(&self) -> Result<Vec<u8>, String> {
        let mut buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut buf, self.width_px, self.height_px);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|e| format!("png header error: {e}"))?;

            // Unpremultiply RGBA8888 for standard PNG viewers.
            let mut straight = vec![0u8; self.rgba_pixels.len()];
            for (src, dst) in self
                .rgba_pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(straight.as_chunks_mut::<4>().0.iter_mut())
            {
                let a = src[3];
                if a == 0 {
                    *dst = [0, 0, 0, 0];
                } else if a == 255 {
                    *dst = *src;
                } else {
                    let af = a as f32 / 255.0;
                    dst[0] = (src[0] as f32 / af).round().clamp(0.0, 255.0) as u8;
                    dst[1] = (src[1] as f32 / af).round().clamp(0.0, 255.0) as u8;
                    dst[2] = (src[2] as f32 / af).round().clamp(0.0, 255.0) as u8;
                    dst[3] = a;
                }
            }
            writer
                .write_image_data(&straight)
                .map_err(|e| format!("png write error: {e}"))?;
        }
        Ok(buf)
    }

    /// Saves the rendered frame as a PNG image on disk.
    pub fn save_png(&self, path: &Path) -> Result<(), String> {
        let bytes = self.encode_png_bytes()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))
    }
}

/// Complete immutable frame input passed to `HudScene::render`.
pub struct RenderInput<'a> {
    pub snapshot: &'a HudEngineSnapshot,
    pub display: DisplayMetrics,
    pub now: DateTime<Utc>,
    pub anim_time_secs: f64,
    pub pulse_tick: bool,
    pub width_progress: f32,
    pub height_progress: f32,
    pub done_pop_scale: f32,
    pub is_hover_arming: bool,
    pub is_expanded: bool,
    pub flash_banner: Option<&'a FlashBanner>,
    pub jumping_session_id: Option<&'a str>,
    pub hovered_target: Option<&'a HitTarget>,
    pub is_all_idle_for_long: bool,
    pub offload_collapsed_active_star: bool,
}

impl<'a> RenderInput<'a> {
    /// Convenience constructor for collapsed steady-state rendering.
    pub fn collapsed(
        snapshot: &'a HudEngineSnapshot,
        display: DisplayMetrics,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            snapshot,
            display,
            now,
            anim_time_secs: 0.5,
            pulse_tick: true,
            width_progress: 0.0,
            height_progress: 0.0,
            done_pop_scale: 1.0,
            is_hover_arming: false,
            is_expanded: false,
            flash_banner: None,
            jumping_session_id: None,
            hovered_target: None,
            is_all_idle_for_long: false,
            offload_collapsed_active_star: false,
        }
    }

    /// Convenience constructor for fully expanded steady-state rendering.
    pub fn expanded(
        snapshot: &'a HudEngineSnapshot,
        display: DisplayMetrics,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            snapshot,
            display,
            now,
            anim_time_secs: 0.5,
            pulse_tick: true,
            width_progress: 1.0,
            height_progress: 1.0,
            done_pop_scale: 1.0,
            is_hover_arming: false,
            is_expanded: true,
            flash_banner: None,
            jumping_session_id: None,
            hovered_target: None,
            is_all_idle_for_long: false,
            offload_collapsed_active_star: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct MorphExpandedKey {
    collapsed_style: HudCollapsedStyle,
    style_mode: HudStyleMode,
    effective_theme: HudTheme,
    scale_bits: u32,
    norm_op_bits: u32,
    blur_alpha_bits: u32,
    tint_alpha_bits: u32,
    needs_attention: bool,
    draw_backdrop: bool,
    has_hardware_notch: bool,
    notch_width_bits: u32,
    notch_height_bits: u32,
    exp_w_bits: u32,
    exp_h_bits: u32,
    pinned_expanded: bool,
    max_sessions_shown: usize,
    flash_banner: Option<FlashBanner>,
    jumping_session_id: Option<String>,
    hovered_target: Option<HitTarget>,
    pulse_tick: bool,
    anim_bucket: u64,
    time_sec: i64,
    sessions: Vec<SessionSnapshot>,
}

struct MorphExpandedEntry {
    key: MorphExpandedKey,
    pixmap: Pixmap,
    hit_map: HitMap,
}

#[derive(Default)]
struct MorphExpandedCache {
    entry: Option<MorphExpandedEntry>,
    hits: u64,
}

impl MorphExpandedCache {
    fn make_key(
        ctx: &ExpandedRenderContext<'_>,
        exp_dims: crate::expanded::ExpandedDimensions,
        scale: f32,
        draw_backdrop: bool,
    ) -> MorphExpandedKey {
        let anim_bucket = if ctx.active_count > 0 {
            (ctx.anim_time_secs * 15.0).floor() as u64
        } else {
            0
        };
        MorphExpandedKey {
            collapsed_style: ctx.collapsed_style,
            style_mode: ctx.style_mode,
            effective_theme: ctx.effective_theme,
            scale_bits: scale.to_bits(),
            norm_op_bits: ctx.norm_op.to_bits(),
            blur_alpha_bits: ctx.blur_alpha.to_bits(),
            tint_alpha_bits: ctx.tint_alpha.to_bits(),
            needs_attention: ctx.needs_attention,
            draw_backdrop,
            has_hardware_notch: ctx.notch.has_hardware_notch,
            notch_width_bits: ctx.notch.notch_width.to_bits(),
            notch_height_bits: ctx.notch.notch_height.to_bits(),
            exp_w_bits: exp_dims.width.to_bits(),
            exp_h_bits: exp_dims.height.to_bits(),
            pinned_expanded: ctx.settings.pinned_expanded,
            max_sessions_shown: ctx.settings.max_sessions_shown,
            flash_banner: ctx.flash_banner.cloned(),
            jumping_session_id: ctx.jumping_session_id.map(str::to_owned),
            hovered_target: ctx.hovered_target.cloned(),
            pulse_tick: ctx.pulse_tick,
            anim_bucket,
            time_sec: ctx.now.timestamp(),
            sessions: ctx.sessions.to_vec(),
        }
    }

    fn get_or_render(
        &mut self,
        text: &mut TextEngine,
        ctx_base: &ExpandedRenderContext<'_>,
        exp_dims: crate::expanded::ExpandedDimensions,
        scale: f32,
        draw_backdrop: bool,
        pad: (f32, f32, f32, f32),
    ) -> (&Pixmap, &HitMap) {
        let key = Self::make_key(ctx_base, exp_dims, scale, draw_backdrop);
        let is_hit = self.entry.as_ref().is_some_and(|e| e.key == key);
        if is_hit {
            self.hits += 1;
        } else {
            let (pixmap, hit_map) =
                render_expanded_to_pixmap(text, ctx_base, exp_dims, scale, draw_backdrop, pad);
            self.entry = Some(MorphExpandedEntry {
                key,
                pixmap,
                hit_map,
            });
        }
        let entry = self.entry.as_ref().expect("morph cache populated");
        (&entry.pixmap, &entry.hit_map)
    }
}

fn render_expanded_to_pixmap(
    text: &mut TextEngine,
    ctx_base: &ExpandedRenderContext<'_>,
    exp_dims: crate::expanded::ExpandedDimensions,
    scale: f32,
    draw_backdrop: bool,
    pad: (f32, f32, f32, f32),
) -> (Pixmap, HitMap) {
    let (pad_l, pad_t, pad_r, pad_b) = pad;
    let total_w = exp_dims.width + pad_l + pad_r;
    let total_h = exp_dims.height + pad_t + pad_b;
    let width_px = (total_w * scale).ceil().max(1.0) as u32;
    let height_px = (total_h * scale).ceil().max(1.0) as u32;
    let mut pixmap =
        Pixmap::new(width_px, height_px).unwrap_or_else(|| Pixmap::new(1, 1).expect("1x1 pixmap"));
    let mut hit_map = HitMap::new();
    let e_ctx = ExpandedRenderContext {
        sessions: ctx_base.sessions,
        settings: ctx_base.settings,
        active_count: ctx_base.active_count,
        waiting_count: ctx_base.waiting_count,
        clearable_count: ctx_base.clearable_count,
        collapsed_style: ctx_base.collapsed_style,
        style_mode: ctx_base.style_mode,
        effective_theme: ctx_base.effective_theme,
        norm_op: ctx_base.norm_op,
        blur_alpha: ctx_base.blur_alpha,
        tint_alpha: ctx_base.tint_alpha,
        needs_attention: ctx_base.needs_attention,
        attention_color: ctx_base.attention_color,
        flash_banner: ctx_base.flash_banner,
        jumping_session_id: ctx_base.jumping_session_id,
        hovered_target: ctx_base.hovered_target,
        now: ctx_base.now,
        anim_time_secs: ctx_base.anim_time_secs,
        pulse_tick: ctx_base.pulse_tick,
        notch: ctx_base.notch,
        alpha_mul: 1.0,
        content_alpha: 1.0,
        interactive: true,
        draw_backdrop,
    };
    let local_rect = RectF::new(pad_l, pad_t, exp_dims.width, exp_dims.height);
    draw_expanded(
        &mut pixmap,
        local_rect,
        (-pad_l, -pad_t),
        &e_ctx,
        text,
        &mut hit_map,
        scale,
    );
    (pixmap, hit_map)
}

#[allow(clippy::too_many_arguments)]
fn composite_expanded_cached(
    dst: &mut Pixmap,
    text: &mut TextEngine,
    morph_cache: Option<&mut MorphExpandedCache>,
    ctx_base: &ExpandedRenderContext<'_>,
    exp_dims: crate::expanded::ExpandedDimensions,
    content_x: f32,
    content_y: f32,
    logical_bounds_origin: (f32, f32),
    clip_path: Option<&SkiaPath>,
    opacity: f32,
    draw_backdrop: bool,
    pad: (f32, f32, f32, f32),
    interactive: bool,
    hit_map: &mut HitMap,
    scale: f32,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.002 {
        return;
    }
    let mask = clip_path.and_then(|path| {
        let mut m = Mask::new(dst.width(), dst.height())?;
        m.fill_path(
            path,
            FillRule::Winding,
            true,
            Transform::from_scale(scale, scale),
        );
        Some(m)
    });
    let paint = PixmapPaint {
        opacity,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Nearest,
    };
    let tx = ((content_x - pad.0) * scale).round() as i32;
    let ty = ((content_y - pad.1) * scale).round() as i32;
    let hit_dx = logical_bounds_origin.0 + content_x;
    let hit_dy = logical_bounds_origin.1 + content_y;

    if let Some(cache) = morph_cache {
        let (cached_pm, cached_hits) =
            cache.get_or_render(text, ctx_base, exp_dims, scale, draw_backdrop, pad);
        dst.draw_pixmap(
            tx,
            ty,
            cached_pm.as_ref(),
            &paint,
            Transform::identity(),
            mask.as_ref(),
        );
        if interactive {
            for r in &cached_hits.regions {
                hit_map.push(
                    RectF::new(
                        r.rect.x + hit_dx,
                        r.rect.y + hit_dy,
                        r.rect.width,
                        r.rect.height,
                    ),
                    r.target.clone(),
                );
            }
        }
    } else {
        let (rendered_pm, rendered_hits) =
            render_expanded_to_pixmap(text, ctx_base, exp_dims, scale, draw_backdrop, pad);
        dst.draw_pixmap(
            tx,
            ty,
            rendered_pm.as_ref(),
            &paint,
            Transform::identity(),
            mask.as_ref(),
        );
        if interactive {
            for r in rendered_hits.regions {
                hit_map.push(
                    RectF::new(
                        r.rect.x + hit_dx,
                        r.rect.y + hit_dy,
                        r.rect.width,
                        r.rect.height,
                    ),
                    r.target,
                );
            }
        }
    }
}

/// Stateful HUD vector renderer holding the single initialized `TextEngine`.
pub struct HudRenderer {
    text: TextEngine,
    morph_cache: MorphExpandedCache,
}

impl Default for HudRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl HudRenderer {
    pub fn new() -> Self {
        Self {
            text: TextEngine::new(),
            morph_cache: MorphExpandedCache::default(),
        }
    }

    pub fn text_engine(&mut self) -> &mut TextEngine {
        &mut self.text
    }

    /// Returns the total number of mid-morph expanded cache hits recorded by this renderer.
    pub fn morph_cache_hits(&self) -> u64 {
        self.morph_cache.hits
    }

    /// Returns whether a cached mid-morph expanded pixmap is currently retained in memory.
    pub fn has_morph_cache(&self) -> bool {
        self.morph_cache.entry.is_some()
    }

    /// Drops the cached mid-morph expanded pixmap to reclaim memory while idle.
    pub fn clear_morph_cache(&mut self) {
        self.morph_cache.entry = None;
    }

    pub fn render(&mut self, input: &RenderInput<'_>) -> RenderFrame {
        HudScene::render_inner(&mut self.text, Some(&mut self.morph_cache), input)
    }
}

/// Stateless entry point that renders a `RenderInput` using a shared `TextEngine`.
pub struct HudScene;

impl HudScene {
    /// Renders the HUD into a tightly bounded premultiplied `Pixmap` with an analytical `HitMap`.
    /// When `width_progress <= 0.001 && height_progress <= 0.001` (collapsed), expanded layout and
    /// painting are **completely skipped**.
    pub fn render(text: &mut TextEngine, input: &RenderInput<'_>) -> RenderFrame {
        Self::render_inner(text, None, input)
    }

    fn render_inner(
        text: &mut TextEngine,
        morph_cache: Option<&mut MorphExpandedCache>,
        input: &RenderInput<'_>,
    ) -> RenderFrame {
        let settings = &input.snapshot.settings;
        let has_notch = input.display.has_hardware_notch();
        let scale = input.display.scale_factor.clamp(1.0, 4.0);
        let collapsed_style = settings.resolved_collapsed_style_for(has_notch);
        let style_mode = settings.resolved_style_mode();
        let base_theme = settings.resolved_theme();
        let effective_theme = if style_mode == HudStyleMode::Aurora {
            HudTheme::Cosmos
        } else {
            base_theme
        };
        let palette = ThemePalette::for_theme(effective_theme);
        let morph = settings.resolved_hover_morph();

        let clamped_op = settings.clamped_opacity();
        let (norm_op, blur_alpha, tint_alpha) = resolve_glass_alphas(clamped_op, palette.is_light);
        let panel_alpha = compute_panel_alpha(
            collapsed_style,
            clamped_op,
            input.flash_banner.is_some(),
            input.is_all_idle_for_long,
            input.is_expanded,
        );

        let primary_session = input.snapshot.primary_session();
        let active_count = input.snapshot.active_count();
        let waiting_count = input.snapshot.waiting_count();
        let clearable_count = input.snapshot.clearable_count();

        let needs_attention = input.flash_banner.is_some()
            || primary_session
                .map(|s| s.phase == SessionPhase::Waiting)
                .unwrap_or(false);
        let attention_color = input
            .flash_banner
            .map(flash_banner_color)
            .unwrap_or_else(|| palette.ring_color(SessionPhase::Waiting));

        let is_bottom = settings.is_bottom_anchored(has_notch);
        let h_zone = settings.resolved_horizontal_zone(has_notch);

        let w_p = input.width_progress.max(0.0);
        let h_p = input.height_progress.max(0.0);

        let is_collapsed_fast = w_p <= 0.001 && h_p <= 0.001;
        let offload_star = is_collapsed_fast
            && input.offload_collapsed_active_star
            && active_count > 0
            && waiting_count == 0
            && matches!(
                collapsed_style,
                HudCollapsedStyle::E05 | HudCollapsedStyle::E01
            );

        let beacon_ctx = BeaconRenderContext {
            primary_session,
            active_count,
            waiting_count,
            clearable_count,
            palette,
            style_mode,
            blur_alpha,
            tint_alpha,
            needs_attention,
            attention_color,
            flash_banner: input.flash_banner,
            now: input.now,
            anim_time_secs: input.anim_time_secs,
            pulse_tick: input.pulse_tick,
            done_pop_scale: input.done_pop_scale.clamp(0.75, 1.35),
            is_hover_arming: input.is_hover_arming,
            notch: input.display.notch,
            alpha_mul: panel_alpha,
            draw_backdrop: true,
            skip_active_star: offload_star,
        };

        let (bw, bh) = measure_beacon(collapsed_style, &beacon_ctx, text);

        // FAST PATH: Completely skip expanded layout & paint when collapsed!
        if is_collapsed_fast {
            let active_rect = anchor_rect_in_canvas(bw, bh, collapsed_style, is_bottom, h_zone);
            let pad_top = if collapsed_style == HudCollapsedStyle::E05 {
                0.0
            } else {
                10.0
            };
            let logical_bounds = expand_and_clamp_bounds(active_rect, 12.0, pad_top, 12.0, 14.0);
            let (mut pixmap, width_px, height_px) = allocate_pixmap(logical_bounds, scale);
            let local_rect = RectF::new(
                active_rect.x - logical_bounds.x,
                active_rect.y - logical_bounds.y,
                active_rect.width,
                active_rect.height,
            );
            let gpu_star_overlay = draw_beacon_with_overlay(
                &mut pixmap,
                collapsed_style,
                local_rect,
                &beacon_ctx,
                text,
                scale,
            )
            .map(|mut star| {
                star.canvas_cx += logical_bounds.x;
                star.canvas_cy += logical_bounds.y;
                star
            });
            let mut hit_map = HitMap::new();
            hit_map.push(active_rect, HitTarget::TapCollapsed);

            return RenderFrame {
                width_px,
                height_px,
                scale_factor: scale,
                logical_bounds,
                active_rect,
                rgba_pixels: Arc::new(pixmap.take()),
                hit_map,
                expanded_rendered: false,
                gpu_star_overlay,
            };
        }

        // EXPANDED OR MORPH IN FLIGHT
        let exp_ctx_base = ExpandedRenderContext {
            sessions: &input.snapshot.sessions,
            settings,
            active_count,
            waiting_count,
            clearable_count,
            collapsed_style,
            style_mode,
            effective_theme,
            norm_op,
            blur_alpha,
            tint_alpha,
            needs_attention,
            attention_color,
            flash_banner: input.flash_banner,
            jumping_session_id: input.jumping_session_id,
            hovered_target: input.hovered_target,
            now: input.now,
            anim_time_secs: input.anim_time_secs,
            pulse_tick: input.pulse_tick,
            notch: input.display.notch,
            alpha_mul: panel_alpha,
            content_alpha: 1.0,
            interactive: input.is_expanded,
            draw_backdrop: true,
        };
        let exp_dims = measure_expanded(&exp_ctx_base);

        // 1. E05 Notch Unified Dual-Axis Morph
        if collapsed_style == HudCollapsedStyle::E05 {
            let notch_bridge_w = if has_notch {
                ((input.display.notch.notch_width + 8.0) / 2.0).ceil() * 2.0
            } else {
                0.0
            };
            let collapsed_body_w = if has_notch {
                notch_bridge_w + 120.0
            } else {
                164.0
            };
            let cur_body_w =
                (collapsed_body_w + (NOTCH_BODY_WIDTH - collapsed_body_w) * w_p).max(140.0);
            let cur_shoulder = 10.0 + 4.0 * w_p.min(1.1);
            let cur_outer_w = cur_body_w + cur_shoulder * 2.0;

            let collapsed_h = bh;
            let cur_h = (collapsed_h + (exp_dims.height - collapsed_h) * h_p).max(collapsed_h);

            let active_rect = anchor_rect_in_canvas(
                cur_outer_w,
                cur_h,
                HudCollapsedStyle::E05,
                false,
                HorizontalZone::Center,
            );
            let logical_bounds = expand_and_clamp_bounds(active_rect, 18.0, 0.0, 18.0, 22.0);
            let (mut pixmap, width_px, height_px) = allocate_pixmap(logical_bounds, scale);
            let local_rect = RectF::new(
                active_rect.x - logical_bounds.x,
                active_rect.y - logical_bounds.y,
                active_rect.width,
                active_rect.height,
            );
            let mut hit_map = HitMap::new();

            if w_p >= 0.98 && h_p >= 0.98 {
                draw_expanded(
                    &mut pixmap,
                    local_rect,
                    (logical_bounds.x, logical_bounds.y),
                    &exp_ctx_base,
                    text,
                    &mut hit_map,
                    scale,
                );
            } else {
                let p01 = clamp01((w_p * 0.5).max(h_p));
                let peek_glow = clamp01(w_p / 0.22) * (1.0 - clamp01((h_p - 0.14) / 0.28));
                let card_alpha = clamp01((h_p - 0.14) / 0.68);
                let header_cross = clamp01((w_p - 0.26) / 0.52);
                let cur_bottom_r = 14.0 + 13.0 * h_p.min(1.05);

                draw_soft_shadow(
                    &mut pixmap,
                    scale,
                    Rgba::black((0.20 + 0.30 * p01) * panel_alpha),
                    5.0 + 10.0 * p01,
                    0.0,
                    2.0 + 4.0 * p01,
                    |e| {
                        notch_meniscus_path(
                            RectF::new(
                                local_rect.x - e * 0.55,
                                local_rect.y,
                                local_rect.width + e * 1.1,
                                local_rect.height + e * 0.65,
                            ),
                            cur_shoulder,
                            cur_bottom_r,
                        )
                    },
                );
                let shell_path = notch_meniscus_path(local_rect, cur_shoulder, cur_bottom_r);
                if let Some(ref bg) = shell_path {
                    fill_solid(&mut pixmap, bg, Rgba::black(panel_alpha), scale);
                }
                let rim_col = if peek_glow > 0.05 {
                    Rgba::new(0.51, 0.69, 1.00, 0.32 + 0.46 * peek_glow)
                } else if waiting_count > 0 {
                    Rgba::new(1.00, 0.78, 0.22, 0.66)
                } else {
                    Rgba::white(0.17 + 0.04 * p01)
                };
                if let Some(rim) =
                    notch_meniscus_rim_path(local_rect.inset(0.45, 0.0), cur_shoulder, cur_bottom_r)
                {
                    stroke_solid(
                        &mut pixmap,
                        &rim,
                        rim_col.mul_alpha(panel_alpha),
                        if peek_glow > 0.05 { 1.20 } else { 0.95 },
                        LineCap::Round,
                        scale,
                    );
                }

                // Crossfade collapsed ears out while drawer fades in
                if 1.0 - header_cross > 0.02 {
                    let mut b_ctx = beacon_ctx;
                    b_ctx.alpha_mul = panel_alpha * (1.0 - header_cross);
                    b_ctx.draw_backdrop = false;
                    let top_bar = RectF::new(local_rect.x, local_rect.y, local_rect.width, bh);
                    draw_beacon_with_overlay(
                        &mut pixmap,
                        HudCollapsedStyle::E05,
                        top_bar,
                        &b_ctx,
                        text,
                        scale,
                    );
                }
                if card_alpha > 0.02 {
                    let content_x = local_rect.mid_x() - exp_dims.width * 0.5;
                    let content_y = local_rect.y;
                    composite_expanded_cached(
                        &mut pixmap,
                        text,
                        morph_cache,
                        &exp_ctx_base,
                        exp_dims,
                        content_x,
                        content_y,
                        (logical_bounds.x, logical_bounds.y),
                        shell_path.as_ref(),
                        panel_alpha * card_alpha,
                        false,
                        (0.0, 0.0, 0.0, 0.0),
                        input.is_expanded,
                        &mut hit_map,
                        scale,
                    );
                }
                if !input.is_expanded {
                    hit_map.push(active_rect, HitTarget::TapCollapsed);
                }
            }

            return RenderFrame {
                width_px,
                height_px,
                scale_factor: scale,
                logical_bounds,
                active_rect,
                rgba_pixels: Arc::new(pixmap.take()),
                hit_map,
                expanded_rendered: true,
                gpu_star_overlay: None,
            };
        }

        // 2. Floating Obsidian Pill Dynamic Island (`island`) Dual-Axis Morph
        if collapsed_style == HudCollapsedStyle::Island {
            let cur_w = (bw + (exp_dims.width - bw) * w_p).max(124.0);
            let cur_h = (bh + (exp_dims.height - bh) * h_p).max(34.0);
            let active_rect =
                anchor_rect_in_canvas(cur_w, cur_h, collapsed_style, is_bottom, h_zone);
            let logical_bounds = expand_and_clamp_bounds(active_rect, 18.0, 14.0, 18.0, 22.0);
            let (mut pixmap, width_px, height_px) = allocate_pixmap(logical_bounds, scale);
            let local_rect = RectF::new(
                active_rect.x - logical_bounds.x,
                active_rect.y - logical_bounds.y,
                active_rect.width,
                active_rect.height,
            );
            let mut hit_map = HitMap::new();

            if w_p >= 0.98 && h_p >= 0.98 {
                draw_expanded(
                    &mut pixmap,
                    local_rect,
                    (logical_bounds.x, logical_bounds.y),
                    &exp_ctx_base,
                    text,
                    &mut hit_map,
                    scale,
                );
            } else {
                let p01 = clamp01((w_p * 0.5).max(h_p));
                let peek_glow = clamp01(w_p / 0.22) * (1.0 - clamp01((h_p - 0.14) / 0.28));
                let cross_out = clamp01((w_p - 0.24) / 0.42);
                let cross_in = clamp01((h_p - 0.14) / 0.66);
                let cur_r = 17.0 + 7.0 * h_p.min(1.05);

                draw_soft_shadow(
                    &mut pixmap,
                    scale,
                    Rgba::black((0.24 + 0.28 * p01) * panel_alpha),
                    6.0 + 11.0 * p01,
                    0.0,
                    3.0 + 6.0 * p01,
                    |e| build_rounded_rect_path(local_rect.inset(-e, -e), cur_r + e),
                );
                let shell_path = build_rounded_rect_path(local_rect, cur_r);
                if let Some(ref bg) = shell_path {
                    fill_solid(
                        &mut pixmap,
                        bg,
                        Rgba::new(0.025, 0.035, 0.06, panel_alpha),
                        scale,
                    );
                }
                let rim_col = if peek_glow > 0.05 {
                    Rgba::new(0.51, 0.69, 1.00, 0.32 + 0.46 * peek_glow)
                } else if needs_attention {
                    attention_color.with_alpha(0.72)
                } else {
                    Rgba::white(0.19)
                };
                if let Some(rim) =
                    build_rounded_rect_path(local_rect.inset(0.5, 0.5), (cur_r - 0.5).max(1.0))
                {
                    stroke_solid(
                        &mut pixmap,
                        &rim,
                        rim_col.mul_alpha(panel_alpha),
                        if peek_glow > 0.05 { 1.15 } else { 0.95 },
                        LineCap::Round,
                        scale,
                    );
                }

                if 1.0 - cross_out > 0.02 {
                    let mut b_ctx = beacon_ctx;
                    b_ctx.alpha_mul = panel_alpha * (1.0 - cross_out);
                    b_ctx.draw_backdrop = false;
                    let pill_y = if is_bottom {
                        local_rect.max_y() - bh
                    } else {
                        local_rect.y
                    };
                    let pill_rect = RectF::new(local_rect.mid_x() - bw * 0.5, pill_y, bw, bh);
                    draw_beacon_with_overlay(
                        &mut pixmap,
                        HudCollapsedStyle::Island,
                        pill_rect,
                        &b_ctx,
                        text,
                        scale,
                    );
                }
                if cross_in > 0.02 {
                    let content_x = local_rect.mid_x() - exp_dims.width * 0.5;
                    let content_y = if is_bottom {
                        local_rect.max_y() - exp_dims.height
                    } else {
                        local_rect.y
                    };
                    composite_expanded_cached(
                        &mut pixmap,
                        text,
                        morph_cache,
                        &exp_ctx_base,
                        exp_dims,
                        content_x,
                        content_y,
                        (logical_bounds.x, logical_bounds.y),
                        shell_path.as_ref(),
                        panel_alpha * cross_in,
                        false,
                        (0.0, 0.0, 0.0, 0.0),
                        input.is_expanded,
                        &mut hit_map,
                        scale,
                    );
                }
                if !input.is_expanded {
                    hit_map.push(active_rect, HitTarget::TapCollapsed);
                }
            }

            return RenderFrame {
                width_px,
                height_px,
                scale_factor: scale,
                logical_bounds,
                active_rect,
                rgba_pixels: Arc::new(pixmap.take()),
                hit_map,
                expanded_rendered: true,
                gpu_star_overlay: None,
            };
        }

        // 3. M2 Beacon Stay + Detached Drawer (7px gap)
        let is_m2_detached = morph == HudHoverMorph::M2 && !settings.pinned_expanded;
        if is_m2_detached {
            let gap = 7.0f32;
            let card_alpha = clamp01((h_p - 0.12) / 0.66);
            let total_w = bw.max(exp_dims.width);
            let total_h = bh + gap + exp_dims.height;
            let group_rect =
                anchor_rect_in_canvas(total_w, total_h, collapsed_style, is_bottom, h_zone);

            let align_x = |w: f32| -> f32 {
                match h_zone {
                    HorizontalZone::Left => group_rect.x,
                    HorizontalZone::Center => group_rect.mid_x() - w * 0.5,
                    HorizontalZone::Right => group_rect.max_x() - w,
                }
            };

            let (beacon_canvas, exp_canvas) = if is_bottom {
                let exp_r = RectF::new(
                    align_x(exp_dims.width),
                    group_rect.y,
                    exp_dims.width,
                    exp_dims.height,
                );
                let bcn_r = RectF::new(align_x(bw), exp_r.max_y() + gap, bw, bh);
                (bcn_r, exp_r)
            } else {
                let bcn_r = RectF::new(align_x(bw), group_rect.y, bw, bh);
                let exp_r = RectF::new(
                    align_x(exp_dims.width),
                    bcn_r.max_y() + gap,
                    exp_dims.width,
                    exp_dims.height,
                );
                (bcn_r, exp_r)
            };

            let active_rect = if card_alpha > 0.02 {
                beacon_canvas.union(exp_canvas)
            } else {
                beacon_canvas
            };
            let logical_bounds = expand_and_clamp_bounds(active_rect, 18.0, 14.0, 18.0, 22.0);
            let (mut pixmap, width_px, height_px) = allocate_pixmap(logical_bounds, scale);
            let mut hit_map = HitMap::new();

            let local_bcn = RectF::new(
                beacon_canvas.x - logical_bounds.x,
                beacon_canvas.y - logical_bounds.y,
                beacon_canvas.width,
                beacon_canvas.height,
            );
            draw_beacon_with_overlay(
                &mut pixmap,
                collapsed_style,
                local_bcn,
                &beacon_ctx,
                text,
                scale,
            );
            hit_map.push(beacon_canvas, HitTarget::TapCollapsed);

            if card_alpha > 0.02 {
                let slide_y = (if is_bottom { 12.0 } else { -12.0 }) * (1.0 - h_p.min(1.0));
                let local_exp_x = exp_canvas.x - logical_bounds.x;
                let local_exp_y = exp_canvas.y - logical_bounds.y + slide_y;
                composite_expanded_cached(
                    &mut pixmap,
                    text,
                    morph_cache,
                    &exp_ctx_base,
                    exp_dims,
                    local_exp_x,
                    local_exp_y,
                    (logical_bounds.x, logical_bounds.y),
                    None,
                    panel_alpha * card_alpha,
                    true,
                    (18.0, 14.0, 18.0, 22.0),
                    input.is_expanded,
                    &mut hit_map,
                    scale,
                );
            }

            return RenderFrame {
                width_px,
                height_px,
                scale_factor: scale,
                logical_bounds,
                active_rect,
                rgba_pixels: Arc::new(pixmap.take()),
                hit_map,
                expanded_rendered: true,
                gpu_star_overlay: None,
            };
        }

        // 4. S10 Frameless Levitating Stack
        if style_mode == HudStyleMode::Frameless {
            let bcn_fade = clamp01((w_p - 0.22) / 0.36);
            let card_alpha = clamp01((h_p - 0.12) / 0.66);
            let exp_canvas = anchor_rect_in_canvas(
                exp_dims.width,
                exp_dims.height,
                collapsed_style,
                is_bottom,
                h_zone,
            );
            let bcn_canvas = anchor_rect_in_canvas(bw, bh, collapsed_style, is_bottom, h_zone);
            let active_rect = if w_p >= 0.98 && h_p >= 0.98 {
                exp_canvas
            } else {
                exp_canvas.union(bcn_canvas)
            };
            let logical_bounds = expand_and_clamp_bounds(active_rect, 18.0, 14.0, 18.0, 22.0);
            let (mut pixmap, width_px, height_px) = allocate_pixmap(logical_bounds, scale);
            let mut hit_map = HitMap::new();

            if card_alpha > 0.02 {
                let slide_y = (if is_bottom { 10.0 } else { -10.0 }) * (1.0 - h_p.min(1.0));
                let local_exp_x = exp_canvas.x - logical_bounds.x;
                let local_exp_y = exp_canvas.y - logical_bounds.y + slide_y;
                composite_expanded_cached(
                    &mut pixmap,
                    text,
                    morph_cache,
                    &exp_ctx_base,
                    exp_dims,
                    local_exp_x,
                    local_exp_y,
                    (logical_bounds.x, logical_bounds.y),
                    None,
                    panel_alpha * card_alpha,
                    true,
                    (18.0, 14.0, 18.0, 22.0),
                    input.is_expanded,
                    &mut hit_map,
                    scale,
                );
            }
            if 1.0 - bcn_fade > 0.02 {
                let mut b_ctx = beacon_ctx;
                b_ctx.alpha_mul = panel_alpha * (1.0 - bcn_fade);
                let local_bcn = RectF::new(
                    bcn_canvas.x - logical_bounds.x,
                    bcn_canvas.y - logical_bounds.y,
                    bcn_canvas.width,
                    bcn_canvas.height,
                );
                draw_beacon_with_overlay(
                    &mut pixmap,
                    collapsed_style,
                    local_bcn,
                    &b_ctx,
                    text,
                    scale,
                );
                if !input.is_expanded {
                    hit_map.push(bcn_canvas, HitTarget::TapCollapsed);
                }
            }

            return RenderFrame {
                width_px,
                height_px,
                scale_factor: scale,
                logical_bounds,
                active_rect,
                rgba_pixels: Arc::new(pixmap.take()),
                hit_map,
                expanded_rendered: true,
                gpu_star_overlay: None,
            };
        }

        // 5. Corner-Locked Liquid Glass Morph (`M1` / `M3` / `M4` on `Classic` & `Aurora`)
        let cur_w = (bw + (exp_dims.width - bw) * w_p).max(36.0);
        let cur_h = (bh + (exp_dims.height - bh) * h_p).max(28.0);
        let active_rect = anchor_rect_in_canvas(cur_w, cur_h, collapsed_style, is_bottom, h_zone);
        let logical_bounds = expand_and_clamp_bounds(active_rect, 18.0, 14.0, 18.0, 22.0);
        let (mut pixmap, width_px, height_px) = allocate_pixmap(logical_bounds, scale);
        let local_rect = RectF::new(
            active_rect.x - logical_bounds.x,
            active_rect.y - logical_bounds.y,
            active_rect.width,
            active_rect.height,
        );
        let mut hit_map = HitMap::new();

        if w_p >= 0.98 && h_p >= 0.98 {
            draw_expanded(
                &mut pixmap,
                local_rect,
                (logical_bounds.x, logical_bounds.y),
                &exp_ctx_base,
                text,
                &mut hit_map,
                scale,
            );
        } else {
            let p01 = clamp01((w_p * 0.5).max(h_p));
            let shell_alpha = clamp01((w_p - 0.08) / 0.28);
            let bcn_fade = clamp01((w_p - 0.22) / 0.36);
            let card_alpha = clamp01((h_p - 0.14) / 0.64);
            let collapsed_r = collapsed_corner_radius(collapsed_style);
            let expanded_r = if style_mode == HudStyleMode::Aurora {
                22.0
            } else {
                20.0
            };
            let cur_r = collapsed_r + (expanded_r - collapsed_r) * w_p.min(1.0);

            let shell_path = build_rounded_rect_path(local_rect, cur_r);
            if shell_alpha > 0.02 {
                draw_soft_shadow(
                    &mut pixmap,
                    scale,
                    Rgba::black((0.16 + 0.24 * p01) * panel_alpha * shell_alpha),
                    5.0 + 11.0 * p01,
                    0.0,
                    2.5 + 6.0 * p01,
                    |e| build_rounded_rect_path(local_rect.inset(-e, -e), cur_r + e),
                );
                if let Some(ref bg) = shell_path {
                    if style_mode == HudStyleMode::Aurora {
                        draw_living_aurora_mesh(
                            &mut pixmap,
                            local_rect,
                            bg,
                            active_count > 0,
                            input.anim_time_secs,
                            (0.68 + 0.26 * norm_op) * panel_alpha * shell_alpha,
                            scale,
                        );
                    } else {
                        let glow_a = if palette.is_light { 0.16 } else { 0.13 };
                        fill_vector_glass(
                            &mut pixmap,
                            bg,
                            local_rect,
                            palette.glass_gradient,
                            palette.is_light,
                            blur_alpha,
                            tint_alpha,
                            Some((palette.swatch_color.with_alpha(glow_a), 210.0)),
                            panel_alpha * shell_alpha,
                            scale,
                        );
                    }
                }
                if let Some(border) =
                    build_rounded_rect_path(local_rect.inset(0.5, 0.5), (cur_r - 0.5).max(1.0))
                {
                    let cols = if needs_attention {
                        [
                            attention_color.with_alpha(0.82),
                            attention_color.with_alpha(0.28),
                        ]
                    } else if style_mode == HudStyleMode::Aurora {
                        [Rgba::white(0.32), Rgba::new(0.43, 0.91, 0.72, 0.20)]
                    } else {
                        palette.outer_border
                    };
                    stroke_linear_gradient(
                        &mut pixmap,
                        &border,
                        local_rect,
                        [
                            cols[0].mul_alpha(panel_alpha * shell_alpha),
                            cols[1].mul_alpha(panel_alpha * shell_alpha),
                        ],
                        if needs_attention { 1.2 } else { 1.0 },
                        scale,
                    );
                }
            }

            if card_alpha > 0.02 {
                let content_x = match h_zone {
                    HorizontalZone::Left => local_rect.x,
                    HorizontalZone::Center => local_rect.mid_x() - exp_dims.width * 0.5,
                    HorizontalZone::Right => local_rect.max_x() - exp_dims.width,
                };
                let content_y = if is_bottom {
                    local_rect.max_y() - exp_dims.height
                } else {
                    local_rect.y
                };
                let draw_bg = shell_alpha <= 0.02;
                let pad = if draw_bg {
                    (18.0, 14.0, 18.0, 22.0)
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                };
                composite_expanded_cached(
                    &mut pixmap,
                    text,
                    morph_cache,
                    &exp_ctx_base,
                    exp_dims,
                    content_x,
                    content_y,
                    (logical_bounds.x, logical_bounds.y),
                    if draw_bg { None } else { shell_path.as_ref() },
                    panel_alpha * card_alpha,
                    draw_bg,
                    pad,
                    input.is_expanded,
                    &mut hit_map,
                    scale,
                );
            }

            if 1.0 - bcn_fade > 0.02 {
                let mut b_ctx = beacon_ctx;
                // M4 softens beacon fade slightly faster for optical depth focus
                let m4_factor = if morph == HudHoverMorph::M4 {
                    (1.0 - bcn_fade).powf(1.35)
                } else {
                    1.0 - bcn_fade
                };
                b_ctx.alpha_mul = panel_alpha * m4_factor;
                let bcn_x = match h_zone {
                    HorizontalZone::Left => local_rect.x,
                    HorizontalZone::Center => local_rect.mid_x() - bw * 0.5,
                    HorizontalZone::Right => local_rect.max_x() - bw,
                };
                let bcn_y = if is_bottom {
                    local_rect.max_y() - bh
                } else {
                    local_rect.y
                };
                draw_beacon_with_overlay(
                    &mut pixmap,
                    collapsed_style,
                    RectF::new(bcn_x, bcn_y, bw, bh),
                    &b_ctx,
                    text,
                    scale,
                );
            }

            if !input.is_expanded {
                hit_map.push(active_rect, HitTarget::TapCollapsed);
            }
        }

        RenderFrame {
            width_px,
            height_px,
            scale_factor: scale,
            logical_bounds,
            active_rect,
            rgba_pixels: Arc::new(pixmap.take()),
            hit_map,
            expanded_rendered: true,
            gpu_star_overlay: None,
        }
    }
}

fn collapsed_corner_radius(style: HudCollapsedStyle) -> f32 {
    match style {
        HudCollapsedStyle::E01 | HudCollapsedStyle::Capsule | HudCollapsedStyle::Island => 20.0,
        HudCollapsedStyle::E04 | HudCollapsedStyle::E08 => 26.0,
        HudCollapsedStyle::E02 | HudCollapsedStyle::E03 => 14.0,
        _ => 12.0,
    }
}

fn compute_panel_alpha(
    cs: HudCollapsedStyle,
    clamped_opacity: f64,
    has_flash: bool,
    is_all_idle_for_long: bool,
    is_expanded: bool,
) -> f32 {
    if cs == HudCollapsedStyle::E05 {
        return 1.0;
    }
    let base = clamped_opacity as f32;
    if cs == HudCollapsedStyle::Island {
        return base.max(0.95);
    }
    if has_flash {
        return base.max(0.92);
    }
    if is_all_idle_for_long && !is_expanded {
        if cs == HudCollapsedStyle::Capsule {
            return (base * 0.65).max(0.32);
        }
        return (base * 0.92).max(0.85);
    }
    base
}

fn anchor_rect_in_canvas(
    width: f32,
    height: f32,
    collapsed_style: HudCollapsedStyle,
    is_bottom: bool,
    h_zone: HorizontalZone,
) -> RectF {
    let cw = HudCanvasMetrics::WIDTH;
    let ch = HudCanvasMetrics::HEIGHT;
    let w = width.min(cw);
    let h = height.min(ch);

    if collapsed_style == HudCollapsedStyle::E05 {
        return RectF::new(((cw - w) * 0.5).max(0.0), 0.0, w, h);
    }

    let x = match h_zone {
        HorizontalZone::Left => HudCanvasMetrics::H_PAD,
        HorizontalZone::Center => ((cw - w) * 0.5).max(0.0),
        HorizontalZone::Right => (cw - HudCanvasMetrics::H_PAD - w).max(0.0),
    };
    let y = if is_bottom {
        (ch - HudCanvasMetrics::V_PAD - h).max(0.0)
    } else {
        HudCanvasMetrics::V_PAD
    };
    RectF::new(x, y, w, h)
}

fn expand_and_clamp_bounds(rect: RectF, pad_l: f32, pad_t: f32, pad_r: f32, pad_b: f32) -> RectF {
    let x0 = (rect.x - pad_l).floor().max(0.0);
    let y0 = (rect.y - pad_t).floor().max(0.0);
    let x1 = (rect.max_x() + pad_r).ceil().min(HudCanvasMetrics::WIDTH);
    let y1 = (rect.max_y() + pad_b).ceil().min(HudCanvasMetrics::HEIGHT);
    RectF::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
}

fn allocate_pixmap(logical_bounds: RectF, scale: f32) -> (Pixmap, u32, u32) {
    let width_px = (logical_bounds.width * scale).ceil().max(1.0) as u32;
    let height_px = (logical_bounds.height * scale).ceil().max(1.0) as u32;
    let pixmap =
        Pixmap::new(width_px, height_px).unwrap_or_else(|| Pixmap::new(1, 1).expect("1x1 pixmap"));
    (pixmap, width_px, height_px)
}

/// Builds a rich multilingual (CJK + ASCII) sample snapshot for `--headless-dump` and CI PNG tests.
pub fn sample_gallery_snapshot(now: DateTime<Utc>) -> HudEngineSnapshot {
    let sessions = vec![
        SessionSnapshot {
            id: "conv-active-rust".to_string(),
            short_id: "rust01".to_string(),
            project_id: "proj-hud".to_string(),
            conversation_title: "重构跨平台 Rust 渲染引擎".to_string(),
            workspace_name: "agy-floating-hud".to_string(),
            model_short_name: "gemini-3-pro".to_string(),
            prompt_title: "实现 tiny-skia 矢量玻璃与 12 种信标".to_string(),
            phase: SessionPhase::RunningTool,
            detail_text: "终端: cargo test -p hud-render".to_string(),
            step_count: 14,
            turn_tool_count: 6,
            turn_tool_mix: "4 edit · 2 cmd".to_string(),
            task_stats: Some(TaskChecklistStats {
                done: 3,
                in_progress: 1,
                total: 5,
                percent: 60,
                current_item: "实现 12 种收起态信标与 3 种展开态".to_string(),
            }),
            turn_started_at: now - ChronoDuration::seconds(94),
            updated_at: now - ChronoDuration::seconds(2),
            completed_at: None,
        },
        SessionSnapshot {
            id: "conv-waiting-review".to_string(),
            short_id: "wait02".to_string(),
            project_id: "proj-hud".to_string(),
            conversation_title: "等待确认发布方案与签名配置".to_string(),
            workspace_name: "agy-floating-hud".to_string(),
            model_short_name: "gemini-3-pro".to_string(),
            prompt_title: "请确认 release workflow 签名选项".to_string(),
            phase: SessionPhase::Waiting,
            detail_text: "等待你回答确认选项…".to_string(),
            step_count: 8,
            turn_tool_count: 3,
            turn_tool_mix: "3 read".to_string(),
            task_stats: None,
            turn_started_at: now - ChronoDuration::seconds(42),
            updated_at: now - ChronoDuration::seconds(5),
            completed_at: None,
        },
        SessionSnapshot {
            id: "conv-done-core".to_string(),
            short_id: "done03".to_string(),
            project_id: "proj-hud".to_string(),
            conversation_title: "SQLite WAL 只读引擎与 Hook 迁移".to_string(),
            workspace_name: "agy-floating-hud".to_string(),
            model_short_name: "gemini-3-pro".to_string(),
            prompt_title: "完成 hud-core 单元测试".to_string(),
            phase: SessionPhase::Completed,
            detail_text: "本轮已完成".to_string(),
            step_count: 22,
            turn_tool_count: 9,
            turn_tool_mix: "5 edit · 4 cmd".to_string(),
            task_stats: None,
            turn_started_at: now - ChronoDuration::seconds(320),
            updated_at: now - ChronoDuration::seconds(140),
            completed_at: Some(now - ChronoDuration::seconds(140)),
        },
        SessionSnapshot {
            id: "conv-error-check".to_string(),
            short_id: "err04".to_string(),
            project_id: "proj-hud".to_string(),
            conversation_title: "CI 矩阵构建检查".to_string(),
            workspace_name: "agy-floating-hud".to_string(),
            model_short_name: "gemini-3-flash".to_string(),
            prompt_title: "排查 Windows 编译警告".to_string(),
            phase: SessionPhase::Error,
            detail_text: "clippy 发现未使用的变量".to_string(),
            step_count: 5,
            turn_tool_count: 2,
            turn_tool_mix: "2 cmd".to_string(),
            task_stats: None,
            turn_started_at: now - ChronoDuration::seconds(180),
            updated_at: now - ChronoDuration::seconds(65),
            completed_at: Some(now - ChronoDuration::seconds(65)),
        },
    ];

    HudEngineSnapshot {
        sessions,
        settings: HudSettings::default(),
        alerts: Vec::new(),
        generated_at: now,
    }
}

/// Renders a full headless PNG gallery into `out_dir` covering ALL 12 collapsed beacons,
/// ALL 3 expanded styles + OLED drawers, and ALL 5 color themes (with CJK text).
/// Used by `agy-floating-hud --headless-dump` and CI visual smoke tests.
pub fn render_headless_gallery(out_dir: &Path) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(out_dir)
        .map_err(|e| format!("failed to create gallery dir {}: {e}", out_dir.display()))?;

    let mut renderer = HudRenderer::new();
    let now = Utc::now();
    let base_snap = sample_gallery_snapshot(now);
    let mut outputs = Vec::new();

    let notch_display = DisplayMetrics {
        scale_factor: 2.0,
        notch: NotchScreenMetrics {
            has_hardware_notch: true,
            notch_width: 186.0,
            notch_height: 34.0,
            notch_center_x: 720.0,
            menu_bar_height: 38.0,
            ..NotchScreenMetrics::default()
        },
        ..DisplayMetrics::default()
    };
    let flat_display = DisplayMetrics {
        scale_factor: 2.0,
        ..DisplayMetrics::default()
    };

    // 1. All 12 collapsed styles (plus hardware notch variant for e05)
    for &cs in HudCollapsedStyle::ALL {
        let mut snap = base_snap.clone();
        snap.settings.collapsed_style = Some(cs.as_str().to_string());
        snap.settings.theme = Some("cosmos".to_string());
        snap.settings.style_mode = Some("classic".to_string());

        let display = if cs == HudCollapsedStyle::E05 {
            notch_display
        } else {
            flat_display
        };
        let frame = renderer.render(&RenderInput::collapsed(&snap, display, now));
        let path = out_dir.join(format!("collapsed_{}.png", cs.as_str()));
        frame.save_png(&path)?;
        outputs.push(path);

        if cs == HudCollapsedStyle::E05 {
            let chin_frame = renderer.render(&RenderInput::collapsed(&snap, flat_display, now));
            let chin_path = out_dir.join("collapsed_e05_non_notch.png");
            chin_frame.save_png(&chin_path)?;
            outputs.push(chin_path);
        }
    }

    // 2. All 3 expanded styles (classic, aurora, frameless) + OLED e05 & island drawers
    for &style in HudStyleMode::ALL {
        let mut snap = base_snap.clone();
        snap.settings.collapsed_style = Some("e01".to_string());
        snap.settings.style_mode = Some(style.as_str().to_string());
        snap.settings.theme = Some("cosmos".to_string());
        let banner = FlashBanner::Completed("hud-core".to_string());
        let mut input = RenderInput::expanded(&snap, flat_display, now);
        input.flash_banner = Some(&banner);
        let frame = renderer.render(&input);
        let path = out_dir.join(format!("expanded_{}.png", style.as_str()));
        frame.save_png(&path)?;
        outputs.push(path);
    }

    for &(cs, name, disp) in &[
        (
            HudCollapsedStyle::E05,
            "expanded_e05_notch.png",
            notch_display,
        ),
        (
            HudCollapsedStyle::Island,
            "expanded_island.png",
            flat_display,
        ),
    ] {
        let mut snap = base_snap.clone();
        snap.settings.collapsed_style = Some(cs.as_str().to_string());
        let frame = renderer.render(&RenderInput::expanded(&snap, disp, now));
        let path = out_dir.join(name);
        frame.save_png(&path)?;
        outputs.push(path);
    }

    // 3. All 5 themes (classic expanded)
    for &theme in HudTheme::ALL {
        let mut snap = base_snap.clone();
        snap.settings.collapsed_style = Some("e01".to_string());
        snap.settings.style_mode = Some("classic".to_string());
        snap.settings.theme = Some(theme.as_str().to_string());
        let frame = renderer.render(&RenderInput::expanded(&snap, flat_display, now));
        let path = out_dir.join(format!("theme_{}.png", theme.as_str()));
        frame.save_png(&path)?;
        outputs.push(path);
    }

    Ok(outputs)
}
