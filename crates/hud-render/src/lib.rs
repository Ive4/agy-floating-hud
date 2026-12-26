//! Pure-Rust 2D vector HUD renderer (`tiny-skia` + `cosmic-text`) providing
//! 1:1 visual parity with `macos/AgyFloatingHud.swift` across Windows, macOS, and Linux.

pub mod beacons;
pub mod expanded;
pub mod palette;
pub mod scene;
pub mod shapes;
pub mod springs;
pub mod text;

pub use beacons::{draw_beacon, measure_beacon, BeaconRenderContext};
pub use expanded::{
    draw_expanded, measure_expanded, ExpandedDimensions, ExpandedRenderContext,
    CLASSIC_PANEL_WIDTH, FRAMELESS_PANEL_WIDTH, ISLAND_PANEL_WIDTH, NOTCH_BODY_WIDTH,
};
pub use palette::{
    flash_banner_color, phase_accent_color, phase_progress_gradient, resolve_glass_alphas,
    BeaconVariant, Rgba, ThemePalette,
};
pub use scene::{
    render_headless_gallery, render_star_sprite_rgba, sample_gallery_snapshot, GpuStarOverlay,
    HitMap, HitRegion, HitTarget, HudRenderer, HudScene, RenderFrame, RenderInput,
};
pub use springs::{clamp01, FrameScheduleInput, FrameScheduler, HoverMorphState, Spring1D};
pub use text::{FontStyle, TextAlign, TextEngine};

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use chrono::Utc;
    use hud_core::{
        DisplayMetrics, FlashBanner, HudCanvasMetrics, HudCollapsedStyle, HudHoverMorph,
        HudSettings, HudStyleMode, HudTheme, NotchScreenMetrics, SessionPhase,
    };

    use super::*;

    fn has_non_transparent_pixels(rgba: &[u8]) -> bool {
        rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0)
    }

    fn verify_valid_premultiplied_rgba(rgba: &[u8]) {
        for px in rgba.as_chunks::<4>().0 {
            let a = px[3];
            assert!(
                px[0] <= a && px[1] <= a && px[2] <= a,
                "invalid premultiplied pixel {:?}: channel exceeds alpha",
                px
            );
        }
    }

    #[test]
    fn spring_1d_converges_and_auto_snaps_for_all_morphs() {
        for &morph in HudHoverMorph::ALL {
            let (exp_r, exp_d) = morph.expand_spring_params();
            let mut s = Spring1D::settled_at(0.0);
            s.retarget(1.0, exp_r, exp_d);
            assert!(!s.is_settled());

            let mut steps = 0;
            while !s.is_settled() && steps < 300 {
                s.step(1.0 / 60.0);
                steps += 1;
            }
            assert!(
                s.is_settled(),
                "expand spring for {:?} did not settle within 5s (pos={}, vel={})",
                morph,
                s.position,
                s.velocity
            );
            assert_eq!(s.position, 1.0);
            assert_eq!(s.velocity, 0.0);

            let (col_r, col_d) = morph.collapse_spring_params();
            s.retarget(0.0, col_r, col_d);
            steps = 0;
            while !s.is_settled() && steps < 300 {
                s.step(1.0 / 60.0);
                steps += 1;
            }
            assert!(
                s.is_settled(),
                "collapse spring for {:?} did not settle within 5s",
                morph
            );
            assert_eq!(s.position, 0.0);
            assert_eq!(s.velocity, 0.0);
        }
    }

    #[test]
    fn hover_morph_state_arming_dwell_exit_grace_and_done_pop() {
        let settings = HudSettings {
            hover_morph: Some("m3".to_string()),
            hover_delay: Some(0.05), // M3 enforces >= 90ms intent guard!
            ..HudSettings::default()
        };
        assert!(HoverMorphState::effective_dwell_duration(&settings) >= Duration::from_millis(90));

        let t0 = Instant::now();
        let mut morph = HoverMorphState::new(false);
        assert!(morph.is_fully_collapsed());
        assert!(!morph.is_spring_in_motion());

        // 0ms enter triggers immediate viscous peek arming
        morph.set_hovering(true, t0, &settings, false);
        assert!(morph.is_hover_arming);
        assert!(!morph.is_expanded());
        assert!(morph.is_spring_in_motion());

        // Mid-dwell (50ms): still arming, not expanded yet
        morph.step(t0 + Duration::from_millis(50), 0.05, &settings);
        assert!(morph.is_hover_arming);
        assert!(!morph.is_expanded());
        assert!(morph.width_progress() > 0.0);

        // After dwell (>= 90ms): expands cleanly
        morph.step(t0 + Duration::from_millis(100), 0.05, &settings);
        assert!(!morph.is_hover_arming);
        assert!(morph.is_expanded());

        // Advance until settled at 1.0
        let mut t = t0 + Duration::from_millis(100);
        for _ in 0..180 {
            t += Duration::from_millis(16);
            morph.step(t, 0.016, &settings);
        }
        assert!(!morph.is_spring_in_motion());
        assert!((morph.width_progress() - 1.0).abs() < 0.001);
        assert!((morph.height_progress() - 1.0).abs() < 0.001);

        // Pointer leaves -> 220ms exit grace keeps panel open until grace elapses
        morph.set_hovering(false, t, &settings, false);
        morph.step(t + Duration::from_millis(100), 0.016, &settings);
        assert!(morph.is_expanded());

        // Past 220ms grace -> begins collapse and settles back to 0.0
        t += Duration::from_millis(230);
        morph.step(t, 0.016, &settings);
        assert!(!morph.is_expanded());
        assert!(morph.is_spring_in_motion());
        for _ in 0..180 {
            t += Duration::from_millis(16);
            morph.step(t, 0.016, &settings);
        }
        assert!(morph.is_fully_collapsed());
        assert!(!morph.is_spring_in_motion());

        // Done-pop bounce animates > 1.0 and settles back to 1.0
        morph.trigger_done_pop(t);
        assert!(morph.is_spring_in_motion());
        t += Duration::from_millis(60);
        morph.step(t, 0.06, &settings);
        assert!(morph.done_pop_scale() > 1.02);
        for _ in 0..180 {
            t += Duration::from_millis(16);
            morph.step(t, 0.016, &settings);
        }
        assert!(!morph.is_spring_in_motion());
        assert!((morph.done_pop_scale() - 1.0).abs() < 0.002);
    }

    #[test]
    fn frame_scheduler_is_zero_fps_when_hidden_or_idle_and_respects_cadence_caps() {
        let now = Instant::now();

        // 1. Hidden -> None (0 fps) even if active or spring moving
        let hidden = FrameScheduleInput {
            visible: false,
            active_count: 3,
            timer_only_active: false,
            cpu_static_active: false,
            is_expanded: true,
            style_mode: HudStyleMode::Aurora,
            collapsed_style: HudCollapsedStyle::E01,
            spring_in_motion: true,
            has_flash_banner: true,
            flash_banner_expires_at: Some(now + Duration::from_secs(4)),
            next_state_timer: Some(now + Duration::from_millis(100)),
        };
        assert_eq!(FrameScheduler::next_frame_deadline(now, &hidden), None);

        // 2. Idle (0 active, settled springs, no flash, no pending hover timer) -> None (0 fps!)
        let idle = FrameScheduleInput {
            visible: true,
            active_count: 0,
            timer_only_active: false,
            cpu_static_active: false,
            is_expanded: false,
            style_mode: HudStyleMode::Aurora,
            collapsed_style: HudCollapsedStyle::Island,
            spring_in_motion: false,
            has_flash_banner: false,
            flash_banner_expires_at: None,
            next_state_timer: None,
        };
        assert_eq!(FrameScheduler::next_frame_deadline(now, &idle), None);

        // 3. Spring in motion -> 60 fps
        let mut spring_active = idle;
        spring_active.spring_in_motion = true;
        assert_eq!(
            FrameScheduler::next_frame_deadline(now, &spring_active),
            Some(now + FrameScheduler::INTERVAL_60FPS)
        );

        // 4. Expanded Aurora + active -> 20 fps max
        let aurora_exp = FrameScheduleInput {
            visible: true,
            active_count: 1,
            timer_only_active: false,
            cpu_static_active: false,
            is_expanded: true,
            style_mode: HudStyleMode::Aurora,
            collapsed_style: HudCollapsedStyle::E01,
            spring_in_motion: false,
            has_flash_banner: false,
            flash_banner_expires_at: None,
            next_state_timer: None,
        };
        assert_eq!(
            FrameScheduler::next_frame_deadline(now, &aurora_exp),
            Some(now + FrameScheduler::INTERVAL_20FPS)
        );

        // 5. Collapsed Aurora + active -> 15 fps (aurora mesh not driving 20fps when collapsed)
        let mut aurora_col = aurora_exp;
        aurora_col.is_expanded = false;
        assert_eq!(
            FrameScheduler::next_frame_deadline(now, &aurora_col),
            Some(now + FrameScheduler::INTERVAL_15FPS)
        );

        // 6. Active timer-only -> 1 fps
        let mut timer_only = aurora_col;
        timer_only.timer_only_active = true;
        assert_eq!(
            FrameScheduler::next_frame_deadline(now, &timer_only),
            Some(now + FrameScheduler::INTERVAL_1FPS)
        );
    }

    #[test]
    fn collapsed_skips_expanded_render_and_produces_tight_bounds() {
        let mut renderer = HudRenderer::new();
        let now = Utc::now();
        let mut snap = sample_gallery_snapshot(now);
        snap.settings.collapsed_style = Some("e01".to_string());
        let display = DisplayMetrics {
            scale_factor: 1.0,
            ..DisplayMetrics::default()
        };

        let collapsed = renderer.render(&RenderInput::collapsed(&snap, display, now));
        assert!(
            !collapsed.expanded_rendered,
            "expanded layout & paint must be skipped when collapsed"
        );
        assert!(collapsed.logical_bounds.width < 220.0);
        assert!(collapsed.logical_bounds.height < 80.0);
        assert!(collapsed.logical_bounds.max_x() <= HudCanvasMetrics::WIDTH);
        assert!(collapsed.logical_bounds.max_y() <= HudCanvasMetrics::HEIGHT);
        assert_eq!(
            collapsed
                .hit_map
                .hit_test(collapsed.active_rect.mid_x(), collapsed.active_rect.mid_y()),
            Some(&HitTarget::TapCollapsed)
        );
        assert_eq!(collapsed.bgra_pixels().len(), collapsed.rgba_pixels.len());
    }

    #[test]
    fn hit_map_accuracy_across_classic_frameless_notch_and_dismiss_buttons() {
        let mut renderer = HudRenderer::new();
        let now = Utc::now();
        let display = DisplayMetrics {
            scale_factor: 1.0,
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

        // 1. Classic expanded: verify all 5 header icons, session jump, dismiss button priority, and clear pill
        let mut snap = sample_gallery_snapshot(now);
        snap.settings.collapsed_style = Some("e01".to_string());
        snap.settings.style_mode = Some("classic".to_string());
        let classic = renderer.render(&RenderInput::expanded(&snap, display, now));
        assert!(classic.expanded_rendered);

        let expected_targets = [
            HitTarget::CycleStyle,
            HitTarget::CycleTheme,
            HitTarget::CycleCollapsed,
            HitTarget::TogglePin,
            HitTarget::HideHud,
            HitTarget::ClearCompleted,
            HitTarget::JumpSession("conv-active-rust".to_string()),
            HitTarget::DismissSession("conv-done-core".to_string()),
            HitTarget::DismissSession("conv-error-check".to_string()),
        ];
        for target in &expected_targets {
            let reg = classic
                .hit_map
                .regions
                .iter()
                .find(|r| &r.target == target)
                .unwrap_or_else(|| panic!("missing hit target {:?}", target));
            assert_eq!(
                classic.hit_map.hit_test(reg.rect.mid_x(), reg.rect.mid_y()),
                Some(target),
                "topmost hit test failed for {:?}",
                target
            );
        }

        // Active sessions must NOT have a dismiss button
        assert!(!classic
            .hit_map
            .regions
            .iter()
            .any(|r| r.target == HitTarget::DismissSession("conv-active-rust".to_string())));

        // 2. Frameless S10: transparent air gap between floating header pill and first session card must NOT be interactive!
        snap.settings.style_mode = Some("frameless".to_string());
        let frameless = renderer.render(&RenderInput::expanded(&snap, display, now));
        let first_card = frameless
            .hit_map
            .regions
            .iter()
            .find(|r| r.target == HitTarget::JumpSession("conv-active-rust".to_string()))
            .expect("frameless first session card");
        let gap_y = first_card.rect.y - 4.0; // midpoint of the 8px gap above the first card
        assert!(
            !frameless
                .hit_map
                .is_interactive_point(first_card.rect.mid_x(), gap_y),
            "frameless transparent gap should be click-through (non-interactive)"
        );

        // 3. Notch E05 expanded drawer: 3 header buttons (CycleCollapsed, TogglePin, HideHud) + sessions + clear
        snap.settings.collapsed_style = Some("e05".to_string());
        let notch_frame = renderer.render(&RenderInput::expanded(&snap, display, now));
        for target in [
            HitTarget::CycleCollapsed,
            HitTarget::TogglePin,
            HitTarget::HideHud,
            HitTarget::ClearCompleted,
        ] {
            let reg = notch_frame
                .hit_map
                .regions
                .iter()
                .find(|r| r.target == target)
                .unwrap_or_else(|| panic!("missing notch hit target {:?}", target));
            assert_eq!(
                notch_frame
                    .hit_map
                    .hit_test(reg.rect.mid_x(), reg.rect.mid_y()),
                Some(&target)
            );
        }
    }

    #[test]
    fn headless_matrix_all_12_beacons_x_3_styles_x_5_themes_with_cjk() {
        let mut renderer = HudRenderer::new();
        let now = Utc::now();
        let base_snap = sample_gallery_snapshot(now);
        let notch_display = DisplayMetrics {
            scale_factor: 1.0,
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
            scale_factor: 1.0,
            ..DisplayMetrics::default()
        };

        // Full 12 x 3 x 5 matrix for collapsed beacons + expanded styles
        for &cs in HudCollapsedStyle::ALL {
            let display = if cs == HudCollapsedStyle::E05 {
                notch_display
            } else {
                flat_display
            };
            for &style in HudStyleMode::ALL {
                for &theme in HudTheme::ALL {
                    let mut snap = base_snap.clone();
                    snap.settings.collapsed_style = Some(cs.as_str().to_string());
                    snap.settings.style_mode = Some(style.as_str().to_string());
                    snap.settings.theme = Some(theme.as_str().to_string());

                    let col = renderer.render(&RenderInput::collapsed(&snap, display, now));
                    assert!(!col.expanded_rendered);
                    assert!(!col.active_rect.is_empty());
                    assert!(col.width_px > 10 && col.height_px > 10);
                    assert!(has_non_transparent_pixels(&col.rgba_pixels));
                    verify_valid_premultiplied_rgba(&col.rgba_pixels);
                }
            }
        }

        // Expanded across all 3 styles x 5 themes + flash banner + PNG encode check
        let banner = FlashBanner::Waiting("重构跨平台 Rust 渲染引擎".to_string());
        for &style in HudStyleMode::ALL {
            for &theme in HudTheme::ALL {
                let mut snap = base_snap.clone();
                snap.settings.collapsed_style = Some("e01".to_string());
                snap.settings.style_mode = Some(style.as_str().to_string());
                snap.settings.theme = Some(theme.as_str().to_string());

                let mut input = RenderInput::expanded(&snap, flat_display, now);
                input.flash_banner = Some(&banner);
                let frame = renderer.render(&input);
                assert!(frame.expanded_rendered);
                assert!(frame.active_rect.width >= 330.0);
                assert!(frame.active_rect.height >= 160.0);
                assert!(has_non_transparent_pixels(&frame.rgba_pixels));
                verify_valid_premultiplied_rgba(&frame.rgba_pixels);

                let png_bytes = frame.encode_png_bytes().expect("png encode");
                assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
            }
        }

        // Verify mid-morph M1..M4 frames render cleanly without panics
        for &morph in HudHoverMorph::ALL {
            let mut snap = base_snap.clone();
            snap.settings.collapsed_style = Some("e02".to_string());
            snap.settings.hover_morph = Some(morph.as_str().to_string());
            let mut input = RenderInput::collapsed(&snap, flat_display, now);
            input.width_progress = 0.55;
            input.height_progress = 0.42;
            input.is_hover_arming = true;
            let frame = renderer.render(&input);
            assert!(frame.expanded_rendered);
            assert!(has_non_transparent_pixels(&frame.rgba_pixels));
            verify_valid_premultiplied_rgba(&frame.rgba_pixels);
        }

        // Also verify empty-session idle render across capsule & expanded classic
        let mut empty_snap = base_snap;
        empty_snap.sessions.clear();
        empty_snap.settings.collapsed_style = Some("capsule".to_string());
        let idle_col = renderer.render(&RenderInput::collapsed(&empty_snap, flat_display, now));
        assert!(has_non_transparent_pixels(&idle_col.rgba_pixels));
        let idle_exp = renderer.render(&RenderInput::expanded(&empty_snap, flat_display, now));
        assert!(has_non_transparent_pixels(&idle_exp.rgba_pixels));
    }

    #[test]
    fn render_headless_gallery_writes_valid_png_files() {
        let keep_dir = std::env::var_os("HUD_GALLERY_INSPECT_DIR").map(std::path::PathBuf::from);
        let dir = keep_dir.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!(
                "agy-hud-render-gallery-test-{}",
                std::process::id()
            ))
        });
        if keep_dir.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        let paths = render_headless_gallery(&dir).expect("render gallery");
        assert!(
            paths.len() >= 20,
            "expected >=20 gallery PNGs, got {}",
            paths.len()
        );
        for p in &paths {
            let bytes = std::fs::read(p).expect("read png");
            assert!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "file {} is not a valid PNG",
                p.display()
            );
            assert!(bytes.len() > 200, "PNG {} unexpectedly small", p.display());
        }
        if keep_dir.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn bgra_conversion_and_frame_local_hit_testing_and_m2_detached_stay() {
        let mut renderer = HudRenderer::new();
        let now = Utc::now();
        let mut snap = sample_gallery_snapshot(now);
        snap.settings.collapsed_style = Some("e01".to_string());
        snap.settings.hover_morph = Some("m2".to_string());
        snap.settings.pinned_expanded = false;
        let display = DisplayMetrics {
            scale_factor: 1.0,
            ..DisplayMetrics::default()
        };

        let frame = renderer.render(&RenderInput::expanded(&snap, display, now));
        assert!(frame.expanded_rendered);

        // BGRA pixel order swaps R and B channels while keeping G and A intact
        let bgra = frame.bgra_pixels();
        assert_eq!(bgra.len(), frame.rgba_pixels.len());
        for (rgba_px, bgra_px) in frame
            .rgba_pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(bgra.as_chunks::<4>().0.iter())
        {
            assert_eq!(bgra_px[0], rgba_px[2]);
            assert_eq!(bgra_px[1], rgba_px[1]);
            assert_eq!(bgra_px[2], rgba_px[0]);
            assert_eq!(bgra_px[3], rgba_px[3]);
        }

        // In M2 unpinned expanded mode, BOTH the beacon (TapCollapsed) AND expanded buttons exist
        let beacon_reg = frame
            .hit_map
            .regions
            .iter()
            .find(|r| r.target == HitTarget::TapCollapsed)
            .expect("M2 mode must keep collapsed beacon interactive");
        let clear_reg = frame
            .hit_map
            .regions
            .iter()
            .find(|r| r.target == HitTarget::ClearCompleted)
            .expect("M2 mode must render expanded drawer");

        // Verify frame-local hit test agrees with canvas hit test
        let local_x = clear_reg.rect.mid_x() - frame.logical_bounds.x;
        let local_y = clear_reg.rect.mid_y() - frame.logical_bounds.y;
        assert_eq!(
            frame
                .hit_map
                .hit_test_frame_local(local_x, local_y, frame.logical_bounds),
            Some(&HitTarget::ClearCompleted)
        );
        assert!(
            clear_reg.rect.y > beacon_reg.rect.max_y(),
            "top-anchored M2 drawer must appear below the beacon with 7px gap"
        );
    }

    #[test]
    fn text_engine_measures_and_truncates_cjk_and_latin() {
        let mut te = TextEngine::new();
        let sample = "重构跨平台 Rust 渲染引擎：支持 Windows、macOS、Linux 与中文混排";
        let (full_w, h) = te.measure_text(sample, 12.5, FontStyle::UiSemibold);
        assert!(
            full_w > 120.0,
            "expected non-trivial CJK width, got {full_w}"
        );
        assert!(h >= 14.0);

        let truncated = te.truncate_single_line(sample, 90.0, 12.5, FontStyle::UiSemibold);
        assert!(truncated.ends_with('…'));
        let (trunc_w, _) = te.measure_text(&truncated, 12.5, FontStyle::UiSemibold);
        assert!(
            trunc_w <= 91.0,
            "truncated width {trunc_w} exceeded 90px budget"
        );
    }

    #[test]
    fn palette_covers_all_themes_and_all_phases() {
        for &theme in HudTheme::ALL {
            let pal = ThemePalette::for_theme(theme);
            assert_eq!(pal.is_light, theme == HudTheme::Pewter);
            for &phase in SessionPhase::ALL {
                let rc = pal.ring_color(phase);
                assert!(rc.a > 0.0);
                let ac = phase_accent_color(phase);
                assert!(ac.a > 0.0);
                let grad = phase_progress_gradient(phase);
                assert!(grad[0].a > 0.0 && grad[1].a > 0.0);
            }
        }
    }

    #[test]
    fn text_engine_cache_consistency_across_eviction() {
        let mut te = TextEngine::new();
        let sample = "重构跨平台 Rust 渲染引擎：缓存命中与淘汰一致性校验 123456";
        let m1 = te.measure_text(sample, 12.0, FontStyle::UiMedium);
        let t1 = te.truncate_single_line(sample, 100.0, 12.0, FontStyle::UiMedium);

        // Repeated cache hit matches exactly
        let m2 = te.measure_text(sample, 12.0, FontStyle::UiMedium);
        let t2 = te.truncate_single_line(sample, 100.0, 12.0, FontStyle::UiMedium);
        assert_eq!(m1, m2);
        assert_eq!(t1, t2);
        assert!(t1.ends_with('…'));

        // Exceed MAX_TEXT_CACHE_ENTRIES (512) to force eviction
        for i in 0..600 {
            let s = format!("cache-entry-{i}-中文测试");
            let _ = te.measure_text(&s, 11.0, FontStyle::UiRegular);
            let _ = te.truncate_single_line(&s, 72.0, 11.0, FontStyle::UiRegular);
        }

        // Post-eviction recomputation matches original results exactly
        let m3 = te.measure_text(sample, 12.0, FontStyle::UiMedium);
        let t3 = te.truncate_single_line(sample, 100.0, 12.0, FontStyle::UiMedium);
        assert_eq!(m1, m3);
        assert_eq!(t1, t3);
    }

    #[test]
    fn frame_scheduler_anchored_deadline_prevents_starvation() {
        let t0 = Instant::now();
        let input = FrameScheduleInput {
            visible: true,
            active_count: 1,
            timer_only_active: false,
            cpu_static_active: false,
            is_expanded: true,
            style_mode: HudStyleMode::Aurora,
            collapsed_style: HudCollapsedStyle::E01,
            spring_in_motion: true,
            has_flash_banner: false,
            flash_banner_expires_at: None,
            next_state_timer: None,
        };

        let expected = t0 + FrameScheduler::INTERVAL_60FPS;
        assert_eq!(
            FrameScheduler::next_frame_deadline_anchored(t0, t0, &input),
            Some(expected)
        );
        // Advancing `now` by 5ms must NOT push the periodic deadline forward
        let t1 = t0 + Duration::from_millis(5);
        assert_eq!(
            FrameScheduler::next_frame_deadline_anchored(t1, t0, &input),
            Some(expected)
        );
        // Once past deadline, it clamps to `now`
        let t2 = t0 + Duration::from_millis(30);
        assert_eq!(
            FrameScheduler::next_frame_deadline_anchored(t2, t0, &input),
            Some(t2)
        );
    }

    #[test]
    fn mid_morph_progressive_frames_reuse_expanded_cache_and_stay_valid() {
        let mut renderer = HudRenderer::new();
        let now = Utc::now();
        let base_snap = sample_gallery_snapshot(now);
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

        // 1. E05 hardware-notch progressive morph (20 frames)
        let mut e05_snap = base_snap.clone();
        e05_snap.settings.collapsed_style = Some("e05".to_string());
        e05_snap.settings.style_mode = Some("aurora".to_string());
        let hits_before_e05 = renderer.morph_cache_hits();
        for step in 1..=20 {
            let t = step as f32 / 21.0; // strictly mid-morph (< 0.98)
            let mut input = RenderInput::collapsed(&e05_snap, notch_display, now);
            input.width_progress = (t * 1.15).min(0.96);
            input.height_progress = (0.20 + t * 0.74).min(0.96);
            input.is_hover_arming = step < 6;
            input.is_expanded = step >= 6;
            let frame = renderer.render(&input);
            assert!(frame.expanded_rendered);
            assert!(has_non_transparent_pixels(&frame.rgba_pixels));
            verify_valid_premultiplied_rgba(&frame.rgba_pixels);
        }
        let e05_hits = renderer.morph_cache_hits() - hits_before_e05;
        assert!(
            e05_hits >= 18,
            "expected >=18 E05 morph cache hits across 20 frames, got {e05_hits}"
        );

        // 2. Classic & Aurora progressive morph (20 frames each)
        for style in ["classic", "aurora"] {
            let mut snap = base_snap.clone();
            snap.settings.collapsed_style = Some("e01".to_string());
            snap.settings.style_mode = Some(style.to_string());
            let hits_before = renderer.morph_cache_hits();
            for step in 1..=20 {
                let t = step as f32 / 21.0;
                let mut input = RenderInput::collapsed(&snap, flat_display, now);
                input.width_progress = (t * 1.15).min(0.96);
                input.height_progress = (0.20 + t * 0.74).min(0.96);
                input.is_expanded = step >= 6;
                let frame = renderer.render(&input);
                assert!(frame.expanded_rendered);
                assert!(has_non_transparent_pixels(&frame.rgba_pixels));
                verify_valid_premultiplied_rgba(&frame.rgba_pixels);
            }
            let hits = renderer.morph_cache_hits() - hits_before;
            assert!(
                hits >= 18,
                "expected >=18 {style} morph cache hits across 20 frames, got {hits}"
            );
        }
        assert!(renderer.has_morph_cache());
        renderer.clear_morph_cache();
        assert!(!renderer.has_morph_cache());
    }

    #[test]
    fn gpu_star_offload_emits_overlay_only_for_active_non_waiting_e05_and_e01() {
        let now = Utc::now();
        let mut renderer = HudRenderer::new();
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

        // Active non-waiting -> Some(GpuStarOverlay) inside active_rect
        for (style_name, display) in [
            ("e05", notch_display),
            ("e05", flat_display),
            ("e01", flat_display),
        ] {
            let mut active_snap = sample_gallery_snapshot(now);
            active_snap
                .sessions
                .retain(|s| s.phase == SessionPhase::RunningTool);
            active_snap.settings.collapsed_style = Some(style_name.to_string());

            let mut input = RenderInput::collapsed(&active_snap, display, now);
            input.offload_collapsed_active_star = true;
            let frame = renderer.render(&input);
            let star = frame
                .gpu_star_overlay
                .unwrap_or_else(|| panic!("expected gpu_star_overlay for active {style_name}"));
            assert!(
                frame.active_rect.contains(star.canvas_cx, star.canvas_cy),
                "star ({}, {}) outside active_rect {:?}",
                star.canvas_cx,
                star.canvas_cy,
                frame.active_rect
            );
            let (sw, sh, pixels) = render_star_sprite_rgba(18.0, star.size, star.color, 2.0);
            assert!(sw > 0 && sh > 0 && has_non_transparent_pixels(&pixels));
            verify_valid_premultiplied_rgba(&pixels);

            // Waiting session -> None
            let mut waiting_snap = sample_gallery_snapshot(now);
            waiting_snap
                .sessions
                .retain(|s| s.phase == SessionPhase::Waiting);
            waiting_snap.settings.collapsed_style = Some(style_name.to_string());
            let mut w_input = RenderInput::collapsed(&waiting_snap, display, now);
            w_input.offload_collapsed_active_star = true;
            assert_eq!(renderer.render(&w_input).gpu_star_overlay, None);

            // Idle session -> None
            let mut idle_snap = sample_gallery_snapshot(now);
            idle_snap.sessions.clear();
            idle_snap.settings.collapsed_style = Some(style_name.to_string());
            let mut i_input = RenderInput::collapsed(&idle_snap, display, now);
            i_input.offload_collapsed_active_star = true;
            assert_eq!(renderer.render(&i_input).gpu_star_overlay, None);
        }

        // FrameScheduler returns None when cpu_static_active is true
        let static_sched = FrameScheduleInput {
            visible: true,
            active_count: 2,
            timer_only_active: false,
            cpu_static_active: true,
            is_expanded: false,
            style_mode: HudStyleMode::Aurora,
            collapsed_style: HudCollapsedStyle::E05,
            spring_in_motion: false,
            has_flash_banner: false,
            flash_banner_expires_at: None,
            next_state_timer: None,
        };
        assert_eq!(FrameScheduler::periodic_interval(&static_sched), None);
        assert_eq!(
            FrameScheduler::next_frame_deadline(Instant::now(), &static_sched),
            None
        );
    }
}
