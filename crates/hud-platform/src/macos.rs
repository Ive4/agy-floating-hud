//! Thin native macOS AppKit + CoreAnimation HUD shell (`objc2 0.6` + `objc2-app-kit` /
//! `objc2-foundation` / `objc2-core-graphics` / `objc2-quartz-core 0.3` + `block2 0.6`).
//!
//! Architectural highlights (eliminating all Swift bottlenecks):
//! - `NSApp.setActivationPolicy(Accessory)` — no Dock icon, no `NSStatusItem` menu bar clutter
//! - Custom `NSPanel` subclass (`define_class!`) with `Borderless | NonactivatingPanel`,
//!   `floatingPanel = true`, `hidesOnDeactivate = false`, `canBecomeKey = false`,
//!   `canBecomeMain = false`, unconstrained `constrainFrameRect`, `CanJoinAllSpaces |
//!   FullScreenAuxiliary | Stationary`, `StatusWindow` (`StatusWindow + 1` in `e05` notch mode)
//! - Exact hardware notch geometry from `NSScreen.safeAreaInsets.top` +
//!   `auxiliaryTopLeftArea` / `auxiliaryTopRightArea`
//! - Transparent `500x600` panel holding a tightly positioned child `CALayer` updated via
//!   `CGImage` from `tiny-skia` premultiplied RGBA pixels (ZERO `NSVisualEffectView`,
//!   ZERO `NSHostingView`)
//! - ZERO 25Hz `hoverPollTimer`: event-only `NSEvent` global & local monitors + `NSTrackingArea`
//!   toggling `ignoresMouseEvents` only on actual pointer movement/clicks; custom `NSView`
//!   returning `true` from `acceptsFirstMouse:`
//! - One-shot `NSTimer` scheduled ONLY for `FrameScheduler::next_frame_deadline` (invalidated
//!   when `None` -> 0 fps idle!)
//! - Native AppKit `NSMenu` on right-click from shared `MenuModel`; `NSSound` (`Glass`/`Tink`/`Basso`);
//!   `NSRunningApplication` activation + `/Applications/Antigravity.app` fallback

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use chrono::Utc;
use hud_core::{
    snapshot_once, spawn_engine_watcher, AlertSound, DisplayMetrics, EngineHandle, EngineUpdate,
    HudCanvasMetrics, HudPaths, NotchScreenMetrics, RectF, WakeCallback,
};
use hud_render::{render_star_sprite_rgba, GpuStarOverlay, RenderFrame};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, ClassType, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSApplicationDidChangeScreenParametersNotification, NSBackingStoreType,
    NSColor, NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSEventMask, NSEventType,
    NSMenu, NSMenuItem, NSPanel, NSResponder, NSRunningApplication, NSScreen, NSSound,
    NSStatusWindowLevel, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowLevel, NSWindowStyleMask, NSWorkspace,
    NSWorkspaceOpenConfiguration,
};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo, CGWindowLevelForKey, CGWindowLevelKey,
};
use objc2_foundation::{
    NSActivityOptions, NSArray, NSInteger, NSNotification, NSNotificationCenter, NSNumber,
    NSObjectNSThreadPerformAdditions, NSObjectProtocol, NSPoint, NSProcessInfo, NSRect, NSRunLoop,
    NSRunLoopCommonModes, NSSize, NSString, NSTimer, NSURL,
};
use objc2_quartz_core::{
    kCAMediaTimingFunctionEaseInEaseOut, CAAnimation, CAAnimationGroup, CABasicAnimation,
    CADisplayLink, CAFrameRateRange, CALayer, CAMediaTiming, CAMediaTimingFunction, CATransaction,
};

use crate::controller::{ControllerEffects, HudController};
use crate::menu::{MenuCommand, MenuEntry, MenuModel};
use crate::singleton::SingletonGuard;

thread_local! {
    static MAC_RUNTIME: RefCell<Option<MacRuntime>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: `NSPanel` subclassing overrides only documented safe AppKit customization points;
    // no `Drop` implementation is declared.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgyFloatingHudPanel"]
    struct FloatingHudPanel;

    impl FloatingHudPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            false
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }

        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain_frame_rect(
            &self,
            frame_rect: NSRect,
            _screen: Option<&NSScreen>,
        ) -> NSRect {
            // Allow hardware-notch Dynamic Island & transparent canvas margins to span screen edges freely
            frame_rect
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            match event.r#type() {
                NSEventType::LeftMouseDown => {
                    MacRuntime::with_active(|rt| rt.handle_left_mouse_down());
                }
                NSEventType::LeftMouseDragged | NSEventType::MouseMoved => {
                    MacRuntime::with_active(|rt| rt.handle_pointer_motion());
                }
                NSEventType::LeftMouseUp => {
                    MacRuntime::with_active(|rt| rt.handle_left_mouse_up());
                }
                NSEventType::RightMouseDown => {
                    show_context_menu_for_event(event);
                }
                NSEventType::MouseEntered => {
                    MacRuntime::with_active(|rt| rt.handle_pointer_motion());
                }
                NSEventType::MouseExited => {
                    MacRuntime::with_active(|rt| rt.handle_pointer_exit());
                }
                _ => {
                    // SAFETY: forwarding unhandled events to `NSPanel`'s `sendEvent:`.
                    let _: () = unsafe { msg_send![super(self), sendEvent: event] };
                }
            }
        }
    }
);

impl FloatingHudPanel {
    fn new(mtm: MainThreadMarker, rect: NSRect) -> Retained<Self> {
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let this = mtm.alloc::<Self>().set_ivars(());
        // SAFETY: standard designated initializer on `NSPanel` superclass.
        unsafe {
            msg_send![
                super(this),
                initWithContentRect: rect,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        }
    }
}

define_class!(
    // SAFETY: `NSView` subclassing overrides only `acceptsFirstMouse:` and `NSResponder`
    // tracking callbacks; no `Drop` implementation is declared.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgyHudContentView"]
    struct HudContentView;

    impl HudContentView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            MacRuntime::with_active(|rt| rt.handle_pointer_motion());
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            MacRuntime::with_active(|rt| rt.handle_pointer_exit());
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, _event: &NSEvent) {
            MacRuntime::with_active(|rt| rt.handle_pointer_motion());
        }
    }
);

impl HudContentView {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(());
        // SAFETY: standard designated initializer on `NSView` superclass.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

define_class!(
    // SAFETY: `NSObject` delegate subclass running solely on the main thread; no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgyFloatingHudAppDelegate"]
    struct MacAppDelegate;

    unsafe impl NSObjectProtocol for MacAppDelegate {}

    unsafe impl NSApplicationDelegate for MacAppDelegate {
        #[allow(non_snake_case)]
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn applicationDidFinishLaunching(&self, _notification: &NSNotification) {
            let mtm = self.mtm();
            setup_runtime(mtm, self);
        }
    }

    impl MacAppDelegate {
        #[unsafe(method(onEngineWake:))]
        fn on_engine_wake(&self, _sender: Option<&AnyObject>) {
            MacRuntime::with_active(|rt| {
                let now = Instant::now();
                let fx = rt.drain_engine_updates(now);
                rt.sync_and_present(fx, now);
            });
        }

        #[unsafe(method(onAnimTimer:))]
        fn on_anim_timer(&self, _timer: Option<&NSTimer>) {
            MacRuntime::with_active(|rt| {
                rt.anim_timer = None;
                rt.scheduled_timer_deadline = None;
                let now = Instant::now();
                let fx = rt.controller.tick(now, Utc::now());
                rt.sync_and_present(fx, now);
            });
        }

        #[unsafe(method(onDisplayLink:))]
        fn on_display_link(&self, _link: Option<&CADisplayLink>) {
            MacRuntime::with_active(|rt| {
                if rt.is_context_menu_open {
                    return;
                }
                let now = Instant::now();
                let fx = rt.controller.tick(now, Utc::now());
                rt.sync_and_present(fx, now);
            });
        }

        #[unsafe(method(onScreenParamsChanged:))]
        fn on_screen_params_changed(&self, _note: Option<&NSNotification>) {
            MacRuntime::with_active(|rt| {
                if let Some(link) = rt.display_link.take() {
                    link.invalidate();
                    rt.display_link_active = false;
                }
                let (displays, primary_h) = query_macos_displays(rt.mtm);
                rt.primary_screen_height = primary_h;
                let now = Instant::now();
                let fx = rt.controller.update_displays(displays);
                rt.sync_and_present(fx, now);
            });
        }

        #[unsafe(method(onMenuCommand:))]
        fn on_menu_command(&self, sender: &NSMenuItem) {
            let Some(cmd) = u16::try_from(sender.tag())
                .ok()
                .and_then(MenuCommand::from_menu_id)
            else {
                return;
            };
            let should_quit = MacRuntime::with_active(|rt| {
                let now = Instant::now();
                let fx = rt.controller.execute_menu_command(cmd, now);
                let quit = fx.quit || rt.controller.should_quit();
                if !quit {
                    rt.sync_and_present(fx, now);
                }
                quit
            })
            .unwrap_or(false);

            if should_quit {
                teardown_and_terminate(self.mtm());
            }
        }
    }
);

impl MacAppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(());
        // SAFETY: `NSObject::init` on freshly allocated subclass.
        unsafe { msg_send![super(this), init] }
    }
}

struct MacRuntime {
    mtm: MainThreadMarker,
    delegate: Retained<MacAppDelegate>,
    panel: Retained<FloatingHudPanel>,
    content_view: Retained<HudContentView>,
    hud_layer: Retained<CALayer>,
    star_layer: Retained<CALayer>,
    star_layer_visible: bool,
    last_star_image_key: Option<(u32, [u8; 4], u32)>,
    last_star_pos: Option<NSPoint>,
    last_star_box: Option<f64>,
    controller: HudController,
    engine_handle: Option<EngineHandle>,
    engine_rx: Receiver<EngineUpdate>,
    wake_alive: Arc<AtomicBool>,
    primary_screen_height: f64,
    global_monitor: Option<Retained<AnyObject>>,
    anim_timer: Option<Retained<NSTimer>>,
    scheduled_timer_deadline: Option<Instant>,
    display_link: Option<Retained<CADisplayLink>>,
    display_link_active: bool,
    latency_activity: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    srgb_color_space: Option<Retained<CGColorSpace>>,
    last_panel_level: Option<NSWindowLevel>,
    last_panel_frame: Option<NSRect>,
    last_layer_frame: Option<NSRect>,
    last_contents_scale: Option<f64>,
    last_panel_visible: bool,
    last_ignores_mouse: bool,
    is_context_menu_open: bool,
    _singleton: SingletonGuard,
}

impl MacRuntime {
    fn with_active<R>(f: impl FnOnce(&mut MacRuntime) -> R) -> Option<R> {
        MAC_RUNTIME.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else {
                return None;
            };
            guard.as_mut().map(f)
        })
    }

    fn mouse_top_down(&self) -> (f32, f32) {
        let p = NSEvent::mouseLocation();
        (p.x as f32, (self.primary_screen_height - p.y) as f32)
    }

    fn set_ignores_mouse_cached(&mut self, ignore: bool) {
        if self.last_ignores_mouse != ignore {
            self.panel.setIgnoresMouseEvents(ignore);
            self.last_ignores_mouse = ignore;
        }
    }

    fn drain_engine_updates(&mut self, now: Instant) -> ControllerEffects {
        let mut fx = ControllerEffects::default();
        while let Ok(EngineUpdate::Snapshot(snap)) = self.engine_rx.try_recv() {
            fx.merge(self.controller.apply_engine_snapshot(snap, now));
        }
        fx
    }

    fn evaluate_mouse_hover_only(&mut self) {
        if !self.controller.is_visible() || !self.last_panel_visible {
            self.set_ignores_mouse_cached(true);
            return;
        }
        if self.is_context_menu_open
            || self.controller.is_dragging()
            || ((NSEvent::pressedMouseButtons() & 1) != 0 && !self.last_ignores_mouse)
        {
            return;
        }
        let (mx, my) = self.mouse_top_down();
        let inside = self.controller.is_screen_point_in_hit_zone(mx, my);
        self.set_ignores_mouse_cached(!inside);
    }

    fn handle_pointer_motion(&mut self) {
        if !self.controller.is_visible() || !self.last_panel_visible {
            self.set_ignores_mouse_cached(true);
            if self.controller.is_pointer_engaged() {
                let now = Instant::now();
                let fx = self.controller.on_pointer_leave(now);
                if fx.has_any_effect() {
                    self.sync_and_present(fx, now);
                }
            }
            return;
        }
        if self.is_context_menu_open {
            return;
        }

        let (mx, my) = self.mouse_top_down();
        let dragging = self.controller.is_dragging();
        let inside = self.controller.is_screen_point_in_hit_zone(mx, my);

        // Fast path: cursor moving outside the HUD while disengaged does zero clock, render, or timer work.
        if !dragging && !inside && !self.controller.is_pointer_engaged() {
            self.set_ignores_mouse_cached(true);
            return;
        }

        let now = Instant::now();
        let fx = self.controller.on_pointer_move(mx, my, now);
        if !dragging && ((NSEvent::pressedMouseButtons() & 1) == 0 || self.last_ignores_mouse) {
            self.set_ignores_mouse_cached(!inside);
        }
        if fx.has_any_effect() {
            self.sync_and_present(fx, now);
        }
    }

    fn handle_pointer_exit(&mut self) {
        if self.is_context_menu_open || self.controller.is_dragging() {
            return;
        }
        let now = Instant::now();
        let fx = self.controller.on_pointer_leave(now);
        self.evaluate_mouse_hover_only();
        if fx.has_any_effect() {
            self.sync_and_present(fx, now);
        }
    }

    fn handle_left_mouse_down(&mut self) {
        if self.is_context_menu_open {
            return;
        }
        self.set_ignores_mouse_cached(false);
        let (mx, my) = self.mouse_top_down();
        let now = Instant::now();
        let fx = self.controller.on_pointer_down(mx, my);
        if fx.has_any_effect() {
            self.sync_and_present(fx, now);
        }
    }

    fn handle_left_mouse_up(&mut self) {
        let (mx, my) = self.mouse_top_down();
        let now = Instant::now();
        let fx = self.controller.on_pointer_up(mx, my, now);
        if fx.has_any_effect() {
            self.sync_and_present(fx, now);
        }
        self.evaluate_mouse_hover_only();
    }

    fn sync_and_present(&mut self, effects: ControllerEffects, now: Instant) {
        let utc_now = Utc::now();
        if let Some(ref handle) = self.engine_handle {
            effects.dispatch_to_engine(handle);
        }

        if let Some(sound) = effects.sound_to_play {
            play_macos_sound(sound);
        }
        if effects.focus_antigravity {
            activate_antigravity_macos();
        }
        if effects.quit || self.controller.should_quit() {
            self.sync_gpu_star_layer(None, 1.0);
            self.set_display_link_running(false);
            self.set_latency_activity(false);
            self.invalidate_timer();
            return;
        }

        if !self.controller.is_visible() {
            self.set_ignores_mouse_cached(true);
            if self.last_panel_visible {
                self.panel.orderOut(None);
                self.last_panel_visible = false;
            }
            self.sync_gpu_star_layer(None, 1.0);
            self.set_display_link_running(false);
            self.set_latency_activity(false);
            self.invalidate_timer();
            return;
        }

        // Update panel window level (`StatusWindow + 1` in `e05` notch mode, `StatusWindow` otherwise)
        let target_level: NSWindowLevel = if self.controller.elevate_for_notch() {
            CGWindowLevelForKey(CGWindowLevelKey::StatusWindowLevelKey) as NSWindowLevel + 1
        } else {
            NSStatusWindowLevel
        };
        if self.last_panel_level != Some(target_level) {
            self.panel.setLevel(target_level);
            self.last_panel_level = Some(target_level);
        }

        // Update fixed 500x600 panel position in Cocoa bottom-up coordinates
        let (cx, cy) = self.controller.canvas_origin();
        let cw = f64::from(HudCanvasMetrics::WIDTH);
        let ch = f64::from(HudCanvasMetrics::HEIGHT);
        let cocoa_origin_y = self.primary_screen_height - (f64::from(cy) + ch);
        let target_frame = NSRect::new(
            NSPoint::new(f64::from(cx).round(), cocoa_origin_y.round()),
            NSSize::new(cw, ch),
        );
        if self.last_panel_frame != Some(target_frame) {
            if self
                .last_panel_frame
                .is_some_and(|prev| prev.size == target_frame.size)
            {
                self.panel.setFrameOrigin(target_frame.origin);
            } else {
                self.panel
                    .setFrame_display_animate(target_frame, false, false);
            }
            self.last_panel_frame = Some(target_frame);
        }

        // Render and upload tight CGImage to child CALayer (zero NSVisualEffectView / NSHostingView)
        let mut presented = false;
        let star_update = self.controller.render_if_needed(now, utc_now).map(|frame| {
            present_calayer(
                &self.hud_layer,
                frame,
                self.srgb_color_space.as_deref(),
                &mut self.last_layer_frame,
                &mut self.last_contents_scale,
            );
            (frame.gpu_star_overlay, frame.scale_factor)
        });
        if let Some((overlay, scale_factor)) = star_update {
            self.sync_gpu_star_layer(overlay, scale_factor);
            presented = true;
        }

        if !self.last_panel_visible {
            self.panel.orderFrontRegardless();
            self.last_panel_visible = true;
        }
        if presented || effects.needs_present || effects.visibility_changed || effects.window_moved
        {
            self.evaluate_mouse_hover_only();
        }
        self.reschedule_timer(now, utc_now);
    }

    fn sync_gpu_star_layer(&mut self, overlay: Option<GpuStarOverlay>, scale_factor: f32) {
        let Some(spec) = overlay else {
            if self.star_layer_visible {
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                let key = NSString::from_str("hudStarBreath");
                self.star_layer.removeAnimationForKey(&key);
                self.star_layer.setHidden(true);
                CATransaction::commit();
                self.star_layer_visible = false;
            }
            return;
        };

        let box_size_f32 = (spec.size * 1.4).ceil().max(18.0);
        let box_size = f64::from(box_size_f32);
        let img_key = (
            spec.size.to_bits(),
            spec.color.to_rgba_u8(),
            scale_factor.to_bits(),
        );
        let pos = NSPoint::new(
            f64::from(spec.canvas_cx),
            f64::from(HudCanvasMetrics::HEIGHT - spec.canvas_cy),
        );

        CATransaction::begin();
        CATransaction::setDisableActions(true);

        if self.last_star_image_key != Some(img_key) {
            let (w, h, rgba) =
                render_star_sprite_rgba(box_size_f32, spec.size, spec.color, scale_factor);
            if let Some(image) = create_bgra_cgimage(
                w as usize,
                h as usize,
                &rgba,
                self.srgb_color_space.as_deref(),
            ) {
                // SAFETY: `CGImage` is toll-free bridged to `AnyObject` for `CALayer.contents`.
                unsafe {
                    let image_any = &*((&*image as *const CGImage).cast::<AnyObject>());
                    self.star_layer.setContents(Some(image_any));
                }
                self.star_layer.setContentsScale(f64::from(scale_factor));
                self.last_star_image_key = Some(img_key);
            }
        }

        if self.last_star_box != Some(box_size) {
            self.star_layer.setBounds(NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(box_size, box_size),
            ));
            self.last_star_box = Some(box_size);
        }

        if self.last_star_pos != Some(pos) {
            self.star_layer.setPosition(pos);
            self.last_star_pos = Some(pos);
        }

        if !self.star_layer_visible {
            self.star_layer.setHidden(false);
            let group = build_star_breath_animation();
            let anim_key = NSString::from_str("hudStarBreath");
            self.star_layer
                .addAnimation_forKey(group.as_super(), Some(&anim_key));
            self.star_layer_visible = true;
        }

        CATransaction::commit();
    }

    fn set_latency_activity(&mut self, active: bool) {
        if active {
            if self.latency_activity.is_none() {
                let options = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep
                    | NSActivityOptions::LatencyCritical;
                let reason = NSString::from_str("HUD spring animation");
                let token =
                    NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason);
                self.latency_activity = Some(token);
            }
        } else if let Some(token) = self.latency_activity.take() {
            // SAFETY: ending token returned by `beginActivityWithOptions_reason`.
            unsafe {
                NSProcessInfo::processInfo().endActivity(&token);
            }
        }
    }

    fn ensure_display_link(&mut self) -> bool {
        if self.display_link.is_some() {
            return true;
        }
        // SAFETY: querying selector availability for macOS 14+ `NSView.displayLink(target:selector:)`.
        let supported: bool = unsafe {
            msg_send![
                &*self.content_view,
                respondsToSelector: sel!(displayLinkWithTarget:selector:)
            ]
        };
        if !supported {
            return false;
        }
        let target: &AnyObject = self.delegate.as_ref();
        // SAFETY: `target` stays retained for the lifetime of `MacRuntime`; `onDisplayLink:` matches signature.
        let link = unsafe {
            self.content_view
                .displayLinkWithTarget_selector(target, sel!(onDisplayLink:))
        };
        link.setPreferredFrameRateRange(CAFrameRateRange::new(60.0, 120.0, 120.0));
        link.setPaused(true);
        let run_loop = NSRunLoop::mainRunLoop();
        // SAFETY: scheduling display link on main run loop in common modes.
        unsafe {
            link.addToRunLoop_forMode(&run_loop, NSRunLoopCommonModes);
        }
        self.display_link = Some(link);
        true
    }

    fn set_display_link_running(&mut self, running: bool) -> bool {
        if running {
            if !self.ensure_display_link() {
                return false;
            }
            if !self.display_link_active {
                if let Some(ref link) = self.display_link {
                    link.setPaused(false);
                }
                self.display_link_active = true;
            }
            true
        } else {
            if self.display_link_active {
                if let Some(ref link) = self.display_link {
                    link.setPaused(true);
                }
                self.display_link_active = false;
            }
            false
        }
    }

    fn invalidate_timer(&mut self) {
        self.scheduled_timer_deadline = None;
        if let Some(timer) = self.anim_timer.take() {
            timer.invalidate();
        }
    }

    fn reschedule_timer(&mut self, _pre_render_now: Instant, utc_now: chrono::DateTime<Utc>) {
        let spring_active = self.controller.is_visible() && self.controller.is_spring_in_motion();
        self.set_latency_activity(spring_active);
        if spring_active && self.set_display_link_running(true) {
            self.invalidate_timer();
            return;
        }
        self.set_display_link_running(false);

        let now = Instant::now();
        let Some(deadline) = self.controller.next_frame_deadline(now, utc_now) else {
            self.invalidate_timer();
            return;
        };
        if self.anim_timer.is_some()
            && self.scheduled_timer_deadline.is_some_and(|prev| {
                let diff = if prev >= deadline {
                    prev.saturating_duration_since(deadline)
                } else {
                    deadline.saturating_duration_since(prev)
                };
                diff <= Duration::from_millis(2)
            })
        {
            return;
        }
        self.invalidate_timer();
        let secs = deadline
            .saturating_duration_since(now)
            .as_secs_f64()
            .max(0.001);
        let target: &AnyObject = self.delegate.as_ref();
        // SAFETY: one-shot non-repeating timer targeting our live `MacAppDelegate` selector.
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                secs,
                target,
                sel!(onAnimTimer:),
                None,
                false,
            )
        };
        let tight_timing = spring_active || self.controller.has_pending_interaction_timer();
        let tolerance = if tight_timing {
            0.0
        } else {
            (secs * 0.15).min(0.1)
        };
        timer.setTolerance(tolerance);
        let run_loop = NSRunLoop::mainRunLoop();
        // SAFETY: adding timer to `NSRunLoopCommonModes` on the main run loop.
        unsafe {
            run_loop.addTimer_forMode(&timer, NSRunLoopCommonModes);
        }
        self.anim_timer = Some(timer);
        self.scheduled_timer_deadline = Some(deadline);
    }
}

/// Entrypoint for the native macOS AppKit + CoreAnimation Floating HUD.
pub fn run() -> Result<(), String> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| "agy-floating-hud must be started on the macOS main thread".to_string())?;

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let delegate = MacAppDelegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    Ok(())
}

fn setup_runtime(mtm: MainThreadMarker, delegate: &MacAppDelegate) {
    let paths = HudPaths::resolve();
    let singleton = match SingletonGuard::acquire(&paths.lock_file) {
        Ok(Some(guard)) => guard,
        Ok(None) | Err(_) => {
            let app = NSApplication::sharedApplication(mtm);
            app.terminate(None);
            return;
        }
    };

    let (displays, primary_screen_height) = query_macos_displays(mtm);
    let has_hardware_notch = displays.iter().any(|d| d.has_hardware_notch());

    // Thread-safe wake callback routing from background watcher thread back to main run loop
    let wake_alive = Arc::new(AtomicBool::new(true));
    let wake_alive_cb = Arc::clone(&wake_alive);
    let delegate_ptr = (delegate.as_super() as *const NSObject) as usize;
    let wake_cb: WakeCallback = Arc::new(move || {
        if !wake_alive_cb.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: `delegate` stays retained in `MacRuntime` until after `engine_handle.shutdown()`
        // and `wake_alive` is set to `false` prior to teardown.
        unsafe {
            let obj = &*(delegate_ptr as *const NSObject);
            let modes = NSArray::from_slice(&[NSRunLoopCommonModes]);
            obj.performSelectorOnMainThread_withObject_waitUntilDone_modes(
                sel!(onEngineWake:),
                None,
                false,
                Some(&modes),
            );
        }
    });

    let (engine_handle, engine_rx) =
        spawn_engine_watcher(paths.clone(), has_hardware_notch, Some(wake_cb));
    let initial_snapshot = match engine_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(EngineUpdate::Snapshot(snap)) => snap,
        Err(_) => snapshot_once(&paths, has_hardware_notch),
    };

    let initial_rect = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(
            f64::from(HudCanvasMetrics::WIDTH),
            f64::from(HudCanvasMetrics::HEIGHT),
        ),
    );
    let panel = FloatingHudPanel::new(mtm, initial_rect);
    panel.setFloatingPanel(true);
    panel.setLevel(NSStatusWindowLevel);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    panel.setOpaque(false);
    let clear_color = NSColor::clearColor();
    panel.setBackgroundColor(Some(&clear_color));
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(true);
    panel.setMovableByWindowBackground(false);
    panel.setHidesOnDeactivate(false);
    panel.setAlphaValue(1.0);

    let content_view = HudContentView::new(mtm, initial_rect);
    content_view.setWantsLayer(true);
    let root_layer = content_view.layer().unwrap_or_else(|| {
        let created = CALayer::layer();
        content_view.setLayer(Some(&created));
        created
    });
    let hud_layer = CALayer::layer();
    root_layer.addSublayer(&hud_layer);
    let star_layer = CALayer::layer();
    star_layer.setHidden(true);
    root_layer.addSublayer(&star_layer);

    let tracking_opts = NSTrackingAreaOptions::ActiveAlways
        | NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::MouseMoved
        | NSTrackingAreaOptions::InVisibleRect;
    let owner_any: &AnyObject = content_view.as_ref();
    // SAFETY: `owner_any` is `content_view`, which owns the tracking area.
    let tracking_area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            mtm.alloc(),
            initial_rect,
            tracking_opts,
            Some(owner_any),
            None,
        )
    };
    content_view.addTrackingArea(&tracking_area);
    panel.setContentView(Some(content_view.as_super()));

    // Observe screen/display topology changes (notch/external display connect)
    let center = NSNotificationCenter::defaultCenter();
    let observer_any: &AnyObject = delegate.as_ref();
    // SAFETY: `delegate` stays retained until `teardown_and_terminate` removes observer.
    unsafe {
        center.addObserver_selector_name_object(
            observer_any,
            sel!(onScreenParamsChanged:),
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
        );
    }

    // Event-only global NSEvent monitor (ZERO 25Hz hoverPollTimer, no duplicate local monitor)
    let global_mask =
        NSEventMask::MouseMoved | NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
    let global_block = RcBlock::new(|event: NonNull<NSEvent>| {
        // SAFETY: AppKit passes a valid `NSEvent` reference for the duration of the monitor callback.
        let ev_type = unsafe { event.as_ref() }.r#type();
        MacRuntime::with_active(|rt| {
            if ev_type == NSEventType::LeftMouseUp {
                if rt.controller.is_pointer_pressed() {
                    rt.handle_left_mouse_up();
                } else {
                    rt.handle_pointer_motion();
                }
            } else {
                rt.handle_pointer_motion();
            }
        });
    });
    let global_monitor =
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(global_mask, &global_block);

    let now = Instant::now();
    let mut controller = HudController::new(&paths, initial_snapshot, displays, now);
    controller.set_gpu_star_offload(true);
    let delegate_retained = delegate.retain();

    // SAFETY: `kCGColorSpaceSRGB` is an extern CoreGraphics constant.
    let srgb_color_space: Option<Retained<CGColorSpace>> = {
        let srgb = unsafe { kCGColorSpaceSRGB };
        CGColorSpace::with_name(Some(srgb))
            .or_else(CGColorSpace::new_device_rgb)
            .map(Into::into)
    };

    let mut runtime = MacRuntime {
        mtm,
        delegate: delegate_retained,
        panel,
        content_view,
        hud_layer,
        star_layer,
        star_layer_visible: false,
        last_star_image_key: None,
        last_star_pos: None,
        last_star_box: None,
        controller,
        engine_handle: Some(engine_handle),
        engine_rx,
        wake_alive,
        primary_screen_height,
        global_monitor,
        anim_timer: None,
        scheduled_timer_deadline: None,
        display_link: None,
        display_link_active: false,
        latency_activity: None,
        srgb_color_space,
        last_panel_level: Some(NSStatusWindowLevel),
        last_panel_frame: Some(initial_rect),
        last_layer_frame: None,
        last_contents_scale: None,
        last_panel_visible: false,
        last_ignores_mouse: true,
        is_context_menu_open: false,
        _singleton: singleton,
    };

    runtime.sync_and_present(
        ControllerEffects {
            needs_present: true,
            visibility_changed: true,
            ..ControllerEffects::default()
        },
        now,
    );

    MAC_RUNTIME.with(|cell| {
        *cell.borrow_mut() = Some(runtime);
    });
}

fn teardown_and_terminate(mtm: MainThreadMarker) {
    let runtime_opt = MAC_RUNTIME.with(|cell| cell.borrow_mut().take());
    if let Some(mut rt) = runtime_opt {
        rt.wake_alive.store(false, Ordering::Release);
        rt.invalidate_timer();
        rt.sync_gpu_star_layer(None, 1.0);
        if let Some(link) = rt.display_link.take() {
            link.invalidate();
            rt.display_link_active = false;
        }
        rt.set_latency_activity(false);
        if let Some(mon) = rt.global_monitor.take() {
            // SAFETY: removing monitor token returned by `addGlobalMonitorForEventsMatchingMask_handler`.
            unsafe {
                NSEvent::removeMonitor(&mon);
            }
        }
        let center = NSNotificationCenter::defaultCenter();
        let observer_any: &AnyObject = rt.delegate.as_ref();
        // SAFETY: unregistering our observer before dropping `delegate`.
        unsafe {
            center.removeObserver(observer_any);
        }
        if let Some(handle) = rt.engine_handle.take() {
            handle.shutdown();
        }
        rt.panel.orderOut(None);
    }
    let app = NSApplication::sharedApplication(mtm);
    app.terminate(None);
}

fn show_context_menu_for_event(event: &NSEvent) {
    // Build menu while holding RefCell borrow, then release borrow BEFORE blocking `popUpContextMenu`
    // so `onMenuCommand:` / `onEngineWake:` / `onAnimTimer:` can borrow cleanly without re-entrancy panic.
    let prepared = MacRuntime::with_active(|rt| {
        rt.is_context_menu_open = true;
        let model = rt.controller.build_menu_model();
        let menu = build_nsmenu(rt.mtm, &model, &rt.delegate);
        let view = rt.content_view.clone();
        (menu, view)
    });

    if let Some((menu, view)) = prepared {
        NSMenu::popUpContextMenu_withEvent_forView(&menu, event, view.as_super());
        MacRuntime::with_active(|rt| {
            rt.is_context_menu_open = false;
            rt.evaluate_mouse_hover_only();
        });
    }
}

fn build_nsmenu(
    mtm: MainThreadMarker,
    model: &MenuModel,
    delegate: &MacAppDelegate,
) -> Retained<NSMenu> {
    let title = NSString::from_str("");
    let menu = NSMenu::initWithTitle(mtm.alloc(), &title);
    populate_nsmenu(mtm, &menu, &model.items, delegate);
    menu
}

fn populate_nsmenu(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    entries: &[MenuEntry],
    delegate: &MacAppDelegate,
) {
    let target_any: &AnyObject = delegate.as_ref();
    for entry in entries {
        match entry {
            MenuEntry::Action {
                label,
                shortcut,
                command,
                enabled,
            } => {
                let title = NSString::from_str(label);
                let key = shortcut
                    .map(|c| NSString::from_str(&c.to_string()))
                    .unwrap_or_else(|| NSString::from_str(""));
                // SAFETY: selector `onMenuCommand:` is implemented by `MacAppDelegate`.
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &title,
                        Some(sel!(onMenuCommand:)),
                        &key,
                    )
                };
                unsafe {
                    item.setTarget(Some(target_any));
                }
                item.setTag(command.to_menu_id() as NSInteger);
                item.setEnabled(*enabled);
                menu.addItem(&item);
            }
            MenuEntry::Check {
                label,
                shortcut,
                checked,
                command,
                enabled,
            } => {
                let title = NSString::from_str(label);
                let key = shortcut
                    .map(|c| NSString::from_str(&c.to_string()))
                    .unwrap_or_else(|| NSString::from_str(""));
                // SAFETY: selector `onMenuCommand:` is implemented by `MacAppDelegate`.
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &title,
                        Some(sel!(onMenuCommand:)),
                        &key,
                    )
                };
                unsafe {
                    item.setTarget(Some(target_any));
                }
                item.setTag(command.to_menu_id() as NSInteger);
                item.setState(if *checked {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                item.setEnabled(*enabled);
                menu.addItem(&item);
            }
            MenuEntry::Label { label } => {
                let title = NSString::from_str(label);
                let empty = NSString::from_str("");
                // SAFETY: non-interactive disabled section header item.
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &title,
                        None,
                        &empty,
                    )
                };
                item.setEnabled(false);
                menu.addItem(&item);
            }
            MenuEntry::Submenu { label, items } => {
                let title = NSString::from_str(label);
                let empty = NSString::from_str("");
                // SAFETY: submenu container item with no direct action.
                let parent = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &title,
                        None,
                        &empty,
                    )
                };
                let sub = NSMenu::initWithTitle(mtm.alloc(), &title);
                populate_nsmenu(mtm, &sub, items, delegate);
                parent.setSubmenu(Some(&sub));
                menu.addItem(&parent);
            }
            MenuEntry::Separator => {
                let sep = NSMenuItem::separatorItem(mtm);
                menu.addItem(&sep);
            }
        }
    }
}

unsafe extern "C-unwind" fn release_rgba_arc(
    info: *mut c_void,
    _data: NonNull<c_void>,
    _size: usize,
) {
    if !info.is_null() {
        // SAFETY: `info` was created via `Arc::into_raw(Arc::clone(&frame.rgba_pixels))` in `present_calayer`.
        unsafe {
            drop(Arc::from_raw(info.cast::<Vec<u8>>()));
        }
    }
}

fn rgba_to_bgra_arc(rgba: &[u8]) -> Arc<Vec<u8>> {
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(px[3]);
    }
    Arc::new(bgra)
}

fn build_star_breath_animation() -> Retained<CAAnimationGroup> {
    let opacity_key = NSString::from_str("opacity");
    let opacity_anim = CABasicAnimation::animationWithKeyPath(Some(&opacity_key));
    let op_from = NSNumber::numberWithDouble(0.62);
    let op_to = NSNumber::numberWithDouble(1.0);
    // SAFETY: `NSNumber` is valid value type for `opacity` animation key path.
    unsafe {
        opacity_anim.setFromValue(Some(op_from.as_ref()));
        opacity_anim.setToValue(Some(op_to.as_ref()));
    }

    let scale_key = NSString::from_str("transform.scale");
    let scale_anim = CABasicAnimation::animationWithKeyPath(Some(&scale_key));
    let sc_from = NSNumber::numberWithDouble(0.84);
    let sc_to = NSNumber::numberWithDouble(1.12);
    // SAFETY: `NSNumber` is valid value type for `transform.scale`.
    unsafe {
        scale_anim.setFromValue(Some(sc_from.as_ref()));
        scale_anim.setToValue(Some(sc_to.as_ref()));
    }

    let rot_key = NSString::from_str("transform.rotation.z");
    let rot_anim = CABasicAnimation::animationWithKeyPath(Some(&rot_key));
    let rot_from = NSNumber::numberWithDouble(0.0);
    let rot_to = NSNumber::numberWithDouble(-18.0_f64.to_radians());
    // SAFETY: `NSNumber` is valid value type for `transform.rotation.z`.
    unsafe {
        rot_anim.setFromValue(Some(rot_from.as_ref()));
        rot_anim.setToValue(Some(rot_to.as_ref()));
    }

    let group = CAAnimationGroup::animation();
    group.setDuration(1.12);
    group.setAutoreverses(true);
    group.setRepeatCount(f32::INFINITY);
    group.setRemovedOnCompletion(false);
    // SAFETY: `kCAMediaTimingFunctionEaseInEaseOut` is a QuartzCore extern constant.
    let tf =
        CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseInEaseOut });
    group.setTimingFunction(Some(&tf));
    let animations: Retained<NSArray<CAAnimation>> = NSArray::from_slice(&[
        opacity_anim.as_super().as_super(),
        scale_anim.as_super().as_super(),
        rot_anim.as_super().as_super(),
    ]);
    group.setAnimations(Some(&animations));
    group
}

fn create_bgra_cgimage(
    w: usize,
    h: usize,
    rgba: &[u8],
    color_space: Option<&CGColorSpace>,
) -> Option<Retained<CGImage>> {
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }

    let pixels_arc = rgba_to_bgra_arc(&rgba[..w * h * 4]);
    let data_ptr = pixels_arc.as_ptr().cast::<c_void>();
    let data_len = pixels_arc.len();
    let info_ptr = Arc::into_raw(pixels_arc).cast_mut().cast::<c_void>();

    // SAFETY: `data_ptr` lives inside `pixels_arc` until CoreGraphics calls `release_rgba_arc`.
    let Some(provider) = (unsafe {
        CGDataProvider::with_data(info_ptr, data_ptr, data_len, Some(release_rgba_arc))
    }) else {
        // SAFETY: provider creation failed, reclaim Arc strong count to prevent leak.
        unsafe {
            drop(Arc::from_raw(info_ptr.cast::<Vec<u8>>()));
        }
        return None;
    };

    let bitmap_info = CGBitmapInfo(
        CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
    );

    // SAFETY: valid dimensions, 8bpc/32bpp BGRA premultiplied little-endian, valid color space & data provider.
    let cg_image = unsafe {
        CGImage::new(
            w,
            h,
            8,
            32,
            w * 4,
            color_space,
            bitmap_info,
            Some(&provider),
            ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    };
    cg_image.map(Into::into)
}

/// Uploads the tightly bounded premultiplied RGBA `RenderFrame` as native macOS BGRA8888
/// (`PremultipliedFirst | Order32Little`) directly to the child `CALayer`.
fn present_calayer(
    layer: &CALayer,
    frame: &RenderFrame,
    color_space: Option<&CGColorSpace>,
    last_layer_frame: &mut Option<NSRect>,
    last_contents_scale: &mut Option<f64>,
) {
    let w = frame.width_px as usize;
    let h = frame.height_px as usize;
    let Some(image) = create_bgra_cgimage(w, h, &frame.rgba_pixels, color_space) else {
        return;
    };

    // Position tight CALayer inside bottom-up 500x600 NSView (isFlipped = false -> CGImage upright)
    let lb = frame.logical_bounds;
    let layer_frame = NSRect::new(
        NSPoint::new(
            f64::from(lb.x),
            f64::from(HudCanvasMetrics::HEIGHT - lb.max_y()),
        ),
        NSSize::new(f64::from(lb.width), f64::from(lb.height)),
    );
    let scale = f64::from(frame.scale_factor);

    CATransaction::begin();
    CATransaction::setDisableActions(true);
    if *last_layer_frame != Some(layer_frame) {
        layer.setFrame(layer_frame);
        *last_layer_frame = Some(layer_frame);
    }
    if *last_contents_scale != Some(scale) {
        layer.setContentsScale(scale);
        *last_contents_scale = Some(scale);
    }
    // SAFETY: `CGImage` is toll-free bridged to `id` (`AnyObject`) for `CALayer.contents`.
    unsafe {
        let image_any = &*((&*image as *const CGImage).cast::<AnyObject>());
        layer.setContents(Some(image_any));
    }
    CATransaction::commit();
}

/// Queries all `NSScreen`s, converting Cocoa bottom-up coordinates to unified top-down logical
/// coordinates and extracting exact hardware camera notch metrics (`safeAreaInsets.top` +
/// `auxiliaryTopLeftArea` / `auxiliaryTopRightArea`).
fn query_macos_displays(mtm: MainThreadMarker) -> (Vec<DisplayMetrics>, f64) {
    let screens = NSScreen::screens(mtm);
    if screens.is_empty() {
        return (vec![DisplayMetrics::default()], 900.0);
    }

    let primary_height = screens
        .iter()
        .next()
        .map(|s| s.frame().size.height)
        .unwrap_or(900.0);

    let mut out = Vec::with_capacity(screens.len());
    for screen in screens.iter() {
        let full_cocoa = screen.frame();
        let vis_cocoa = screen.visibleFrame();
        let scale = (screen.backingScaleFactor() as f32).clamp(1.0, 4.0);

        let full_top = primary_height - (full_cocoa.origin.y + full_cocoa.size.height);
        let vis_top = primary_height - (vis_cocoa.origin.y + vis_cocoa.size.height);

        let full_frame = RectF::new(
            full_cocoa.origin.x as f32,
            full_top as f32,
            full_cocoa.size.width as f32,
            full_cocoa.size.height as f32,
        );
        let work_area = RectF::new(
            vis_cocoa.origin.x as f32,
            vis_top as f32,
            vis_cocoa.size.width as f32,
            vis_cocoa.size.height as f32,
        );

        let safe_top = screen.safeAreaInsets().top;
        let left_aux = screen.auxiliaryTopLeftArea();
        let right_aux = screen.auxiliaryTopRightArea();
        let left_max_x = left_aux.origin.x + left_aux.size.width;
        let right_min_x = right_aux.origin.x;
        let menu_bar_delta = (vis_top - full_top).max(0.0);

        let notch = if safe_top > 0.0
            && left_aux.size.width > 0.0
            && right_aux.size.width > 0.0
            && right_min_x > left_max_x
        {
            let nw = right_min_x - left_max_x;
            let raw_cx = (left_max_x + right_min_x) * 0.5;
            let full_mid_x = full_cocoa.origin.x + full_cocoa.size.width * 0.5;
            let cx = if (raw_cx - full_mid_x).abs() <= 2.0 {
                full_mid_x
            } else {
                raw_cx
            };
            NotchScreenMetrics {
                has_hardware_notch: true,
                notch_width: nw as f32,
                notch_height: safe_top as f32,
                notch_center_x: cx as f32,
                menu_bar_height: safe_top.max(menu_bar_delta) as f32,
                screen_frame: full_frame,
                visible_frame: work_area,
            }
        } else {
            NotchScreenMetrics {
                has_hardware_notch: safe_top > 0.0,
                notch_width: if safe_top > 0.0 { 186.0 } else { 0.0 },
                notch_height: if safe_top > 0.0 { safe_top as f32 } else { 0.0 },
                notch_center_x: full_frame.mid_x(),
                menu_bar_height: menu_bar_delta.max(24.0) as f32,
                screen_frame: full_frame,
                visible_frame: work_area,
            }
        };

        out.push(DisplayMetrics {
            full_frame,
            work_area,
            scale_factor: scale,
            notch,
        });
    }

    (out, primary_height)
}

/// Activates Antigravity Desktop by bundle ID (`com.google.antigravity`,
/// `com.google.antigravity.desktop`) or localized name, with `/Applications/Antigravity.app`
/// fallback (exact 1:1 port of `AgyFloatingHud.swift:activateAntigravity`).
fn activate_antigravity_macos() {
    let candidates = ["com.google.antigravity", "com.google.antigravity.desktop"];
    for bid in candidates {
        let ns_bid = NSString::from_str(bid);
        let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&ns_bid);
        if let Some(app) = apps.iter().next() {
            if app.isHidden() {
                app.unhide();
            }
            if !app.isActive() {
                app.activateWithOptions(NSApplicationActivationOptions::empty());
            }
            return;
        }
    }

    let workspace = NSWorkspace::sharedWorkspace();
    let running = workspace.runningApplications();
    for app in running.iter() {
        if let Some(name) = app.localizedName() {
            if name
                .to_string()
                .to_ascii_lowercase()
                .contains("antigravity")
            {
                if app.isHidden() {
                    app.unhide();
                }
                if !app.isActive() {
                    app.activateWithOptions(NSApplicationActivationOptions::empty());
                }
                return;
            }
        }
    }

    let app_path = "/Applications/Antigravity.app";
    if Path::new(app_path).exists() {
        let ns_path = NSString::from_str(app_path);
        let url = NSURL::fileURLWithPath(&ns_path);
        let config = NSWorkspaceOpenConfiguration::configuration();
        workspace.openApplicationAtURL_configuration_completionHandler(&url, &config, None);
    }
}

/// Plays macOS system chime via `NSSound` (`Glass` / `Tink` / `Basso`).
fn play_macos_sound(sound: AlertSound) {
    let name = match sound {
        AlertSound::Completed => "Glass",
        AlertSound::Waiting => "Tink",
        AlertSound::Error => "Basso",
    };
    let ns_name = NSString::from_str(name);
    if let Some(snd) = NSSound::soundNamed(&ns_name) {
        snd.play();
    }
}
