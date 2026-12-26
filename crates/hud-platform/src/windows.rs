//! Thin native Win32 HUD shell (`windows-sys 0.101`).
//!
//! - Per-Monitor V2 DPI awareness (`SetProcessDpiAwarenessContext`) + mixed-DPI multi-monitor mapping
//! - Borderless layered topmost tool window (`WS_POPUP`, `WS_EX_LAYERED | WS_EX_TOPMOST |
//!   WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`) with atomic premultiplied BGRA `UpdateLayeredWindow(ULW_ALPHA)`
//! - 0 Hz native per-pixel alpha click-through; `WM_MOUSEACTIVATE -> MA_NOACTIVATE`; `TrackMouseEvent(TME_LEAVE)`;
//!   `SetCapture` drag
//! - Event-driven `MsgWaitForMultipleObjects` + one-shot `SetTimer` driven ONLY by
//!   `FrameScheduler::next_frame_deadline` (`KillTimer` when `None` -> 0 fps idle!)
//! - Native Win32 `CreatePopupMenu`/`TrackPopupMenuEx` right-click menu + `Shell_NotifyIconW` tray icon
//! - `EnumWindows` + `QueryFullProcessImageNameW` focusing `antigravity.exe` (excluding browsers/terminals)
//! - `PlaySoundW` (`SND_ALIAS | SND_ASYNC`) system alerts

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use hud_core::{
    snapshot_once, spawn_engine_watcher, AlertSound, DisplayMetrics, EngineHandle, EngineUpdate,
    HudPaths, NotchScreenMetrics, RectF, WakeCallback,
};
use hud_render::RenderFrame;
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{
    CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, HMONITOR, MONITORINFO,
};
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, INFINITE,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BringWindowToTop, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows,
    GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, KillTimer, LoadCursorW, MsgWaitForMultipleObjects, PeekMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    ShowWindow, TrackPopupMenuEx, TranslateMessage, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW,
    GWLP_USERDATA, HICON, HMENU, ICONINFO, IDC_ARROW, MA_NOACTIVATE, MF_CHECKED, MF_GRAYED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MONITORINFOF_PRIMARY, MSG, PM_REMOVE,
    QS_ALLINPUT, SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, ULW_ALPHA, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NULL, WM_QUIT, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::controller::{ControllerEffects, HudController};
use crate::menu::{MenuCommand, MenuEntry, MenuModel};
use crate::positioning::{matches_antigravity_windows_exe, tight_window_rect};
use crate::singleton::SingletonGuard;

/// `WM_MOUSELEAVE` (`0x02A3`) defined directly to avoid pulling in `Win32_UI_Controls`.
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_TRAY_ICON: u32 = WM_APP + 1;
const WM_ENGINE_WAKE: u32 = WM_APP + 2;
const ANIM_TIMER_ID: usize = 1;
const TRAY_ICON_UID: u32 = 1;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Physical-to-logical monitor entry preserving per-monitor DPI without virtual overlap.
#[derive(Clone, Copy)]
struct WinMonitorEntry {
    phys_full: RECT,
    scale: f32,
    display: DisplayMetrics,
}

#[derive(Clone, Default)]
struct WinMonitorMap {
    entries: Vec<WinMonitorEntry>,
}

impl WinMonitorMap {
    fn query() -> Self {
        let mut raw: Vec<(RECT, RECT, f32, bool)> = Vec::new();
        // SAFETY: passing pointer to stack `raw` vector into synchronous `EnumDisplayMonitors`.
        unsafe {
            EnumDisplayMonitors(
                ptr::null_mut(),
                ptr::null(),
                Some(enum_monitors_proc),
                (&mut raw as *mut Vec<(RECT, RECT, f32, bool)>) as LPARAM,
            );
        }

        if raw.is_empty() {
            return Self {
                entries: vec![WinMonitorEntry {
                    phys_full: RECT {
                        left: 0,
                        top: 0,
                        right: 1440,
                        bottom: 900,
                    },
                    scale: 1.0,
                    display: DisplayMetrics::default(),
                }],
            };
        }

        // Put primary monitor first so index 0 is always the primary display.
        if let Some(primary_pos) = raw.iter().position(|(_, _, _, is_primary)| *is_primary) {
            if primary_pos > 0 {
                let primary = raw.remove(primary_pos);
                raw.insert(0, primary);
            }
        }

        let primary_scale = raw[0].2;
        let mut entries: Vec<WinMonitorEntry> = Vec::with_capacity(raw.len());

        for (idx, (phys_full, phys_work, scale, _)) in raw.into_iter().enumerate() {
            let log_w = ((phys_full.right - phys_full.left) as f32 / scale).max(1.0);
            let log_h = ((phys_full.bottom - phys_full.top) as f32 / scale).max(1.0);

            let (log_x, log_y) = if idx == 0 {
                (0.0, 0.0)
            } else {
                // Anchor seamlessly to any already-placed adjacent monitor edge to avoid mixed-DPI overlap.
                let mut anchored = None;
                for prev in &entries {
                    let pf = prev.phys_full;
                    let pl = prev.display.full_frame;
                    if (phys_full.left - pf.right).abs() <= 4 {
                        let dy = (phys_full.top - pf.top) as f32 / prev.scale;
                        anchored = Some((pl.max_x(), pl.y + dy));
                        break;
                    }
                    if (phys_full.right - pf.left).abs() <= 4 {
                        let dy = (phys_full.top - pf.top) as f32 / prev.scale;
                        anchored = Some((pl.x - log_w, pl.y + dy));
                        break;
                    }
                    if (phys_full.top - pf.bottom).abs() <= 4 {
                        let dx = (phys_full.left - pf.left) as f32 / prev.scale;
                        anchored = Some((pl.x + dx, pl.max_y()));
                        break;
                    }
                    if (phys_full.bottom - pf.top).abs() <= 4 {
                        let dx = (phys_full.left - pf.left) as f32 / prev.scale;
                        anchored = Some((pl.x + dx, pl.y - log_h));
                        break;
                    }
                }
                anchored.unwrap_or((
                    phys_full.left as f32 / primary_scale,
                    phys_full.top as f32 / primary_scale,
                ))
            };

            let work_dx = (phys_work.left - phys_full.left) as f32 / scale;
            let work_dy = (phys_work.top - phys_full.top) as f32 / scale;
            let work_w = ((phys_work.right - phys_work.left) as f32 / scale).max(1.0);
            let work_h = ((phys_work.bottom - phys_work.top) as f32 / scale).max(1.0);

            let full_frame = RectF::new(log_x, log_y, log_w, log_h);
            let work_area = RectF::new(log_x + work_dx, log_y + work_dy, work_w, work_h);
            let display = DisplayMetrics {
                full_frame,
                work_area,
                scale_factor: scale,
                notch: NotchScreenMetrics {
                    has_hardware_notch: false,
                    notch_width: 0.0,
                    notch_height: 0.0,
                    notch_center_x: full_frame.mid_x(),
                    menu_bar_height: work_dy.max(0.0),
                    screen_frame: full_frame,
                    visible_frame: work_area,
                },
            };

            entries.push(WinMonitorEntry {
                phys_full,
                scale,
                display,
            });
        }

        Self { entries }
    }

    fn displays(&self) -> Vec<DisplayMetrics> {
        self.entries.iter().map(|e| e.display).collect()
    }

    fn phys_to_logical(&self, px: i32, py: i32) -> (f32, f32) {
        let entry = self
            .entries
            .iter()
            .find(|e| {
                px >= e.phys_full.left
                    && px < e.phys_full.right
                    && py >= e.phys_full.top
                    && py < e.phys_full.bottom
            })
            .or_else(|| self.entries.first());

        let Some(e) = entry else {
            return (px as f32, py as f32);
        };
        let lx = e.display.full_frame.x + (px - e.phys_full.left) as f32 / e.scale;
        let ly = e.display.full_frame.y + (py - e.phys_full.top) as f32 / e.scale;
        (lx, ly)
    }

    fn logical_point_to_phys(&self, lx: f32, ly: f32, preferred_idx: usize) -> (i32, i32) {
        let entry = self
            .entries
            .get(preferred_idx)
            .filter(|e| e.display.full_frame.inset(-60.0, -60.0).contains(lx, ly))
            .or_else(|| {
                self.entries
                    .iter()
                    .find(|e| e.display.full_frame.contains(lx, ly))
            })
            .or_else(|| self.entries.get(preferred_idx))
            .or_else(|| self.entries.first());

        let Some(e) = entry else {
            return (lx.round() as i32, ly.round() as i32);
        };
        let px = e.phys_full.left + ((lx - e.display.full_frame.x) * e.scale).round() as i32;
        let py = e.phys_full.top + ((ly - e.display.full_frame.y) * e.scale).round() as i32;
        (px, py)
    }
}

unsafe extern "system" fn enum_monitors_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `lparam` points to the live `Vec` on `WinMonitorMap::query`'s stack.
    let list = unsafe { &mut *(lparam as *mut Vec<(RECT, RECT, f32, bool)>) };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let hr = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let scale = if hr == 0 && dpi_x >= 72 {
            (dpi_x as f32 / 96.0).clamp(1.0, 4.0)
        } else {
            1.0
        };
        let is_primary = (info.dwFlags & MONITORINFOF_PRIMARY) != 0;
        list.push((info.rcMonitor, info.rcWork, scale, is_primary));
    }
    1
}

/// Owned Win32 application state stored via `GWLP_USERDATA` for `wnd_proc`.
struct WinHudState {
    hwnd: HWND,
    monitors: WinMonitorMap,
    controller: HudController,
    engine_handle: EngineHandle,
    engine_rx: Receiver<EngineUpdate>,
    tracking_leave: bool,
    timer_armed: bool,
    scheduled_timer_deadline: Option<Instant>,
    window_shown: bool,
    menu_open: bool,
    tray_icon: HICON,
    tray_added: bool,
}

impl WinHudState {
    fn sync_and_present(&mut self, effects: ControllerEffects, now: Instant) {
        let utc_now = Utc::now();
        effects.dispatch_to_engine(&self.engine_handle);

        if let Some(sound) = effects.sound_to_play {
            play_windows_sound(sound);
        }
        if effects.focus_antigravity {
            focus_antigravity_windows();
        }
        if effects.quit || self.controller.should_quit() {
            self.kill_timer();
            // SAFETY: posting quit message to our own thread message queue.
            unsafe {
                PostQuitMessage(0);
            }
            return;
        }

        if !self.controller.is_visible() {
            if self.window_shown || effects.visibility_changed {
                // SAFETY: hiding our own owned HWND.
                unsafe {
                    ShowWindow(self.hwnd, SW_HIDE);
                }
                self.window_shown = false;
            }
            self.update_timer(now, utc_now);
            return;
        }

        let origin = self.controller.canvas_origin();
        let disp_idx = self.controller.current_display_index();
        let mut presented = false;
        if let Some(frame) = self.controller.render_if_needed(now, utc_now) {
            let tight = tight_window_rect(origin, frame.logical_bounds);
            let (px, py) = self
                .monitors
                .logical_point_to_phys(tight.x, tight.y, disp_idx);
            present_layered_window(self.hwnd, frame, px, py);
            presented = true;
        } else if effects.window_moved || effects.visibility_changed {
            if let Some(frame) = self.controller.last_frame() {
                let tight = tight_window_rect(origin, frame.logical_bounds);
                let (px, py) = self
                    .monitors
                    .logical_point_to_phys(tight.x, tight.y, disp_idx);
                present_layered_window(self.hwnd, frame, px, py);
                presented = true;
            }
        }
        if presented && !self.window_shown {
            // SAFETY: showing layered non-activating overlay window.
            unsafe {
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            self.window_shown = true;
        }

        self.update_timer(now, utc_now);
    }

    fn kill_timer(&mut self) {
        self.scheduled_timer_deadline = None;
        if self.timer_armed {
            // SAFETY: killing timer on our owned HWND.
            unsafe {
                KillTimer(self.hwnd, ANIM_TIMER_ID);
            }
            self.timer_armed = false;
        }
    }

    fn update_timer(&mut self, now: Instant, utc_now: chrono::DateTime<Utc>) {
        match self.controller.next_frame_deadline(now, utc_now) {
            Some(deadline) => {
                if self.timer_armed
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
                let ms = deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, u32::MAX as u128) as u32;
                // SAFETY: arming one-shot timer on our owned HWND.
                unsafe {
                    SetTimer(self.hwnd, ANIM_TIMER_ID, ms, None);
                }
                self.timer_armed = true;
                self.scheduled_timer_deadline = Some(deadline);
            }
            None => {
                self.kill_timer();
            }
        }
    }

    fn drain_engine_updates(&mut self, now: Instant) -> ControllerEffects {
        let mut effects = ControllerEffects::default();
        while let Ok(EngineUpdate::Snapshot(snap)) = self.engine_rx.try_recv() {
            effects.merge(self.controller.apply_engine_snapshot(snap, now));
        }
        effects
    }

    fn cursor_logical(&self) -> (f32, f32) {
        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: `pt` is a valid stack `POINT`.
        unsafe {
            GetCursorPos(&mut pt);
        }
        self.monitors.phys_to_logical(pt.x, pt.y)
    }

    fn show_context_menu(&mut self, from_tray: bool) {
        if self.menu_open {
            return;
        }
        self.menu_open = true;
        let model = self.controller.build_menu_model();
        let hmenu = build_win32_menu(&model);
        if hmenu.is_null() {
            self.menu_open = false;
            return;
        }

        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: querying current cursor screen coordinates and presenting native popup menu.
        let selected = unsafe {
            GetCursorPos(&mut pt);
            SetForegroundWindow(self.hwnd);
            let mut flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_LEFTALIGN;
            if from_tray {
                flags |= TPM_BOTTOMALIGN;
            }
            let cmd_id = TrackPopupMenuEx(hmenu, flags, pt.x, pt.y, self.hwnd, ptr::null());
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(hmenu);
            cmd_id
        };
        self.menu_open = false;

        if let Some(cmd) = u16::try_from(selected)
            .ok()
            .and_then(MenuCommand::from_menu_id)
        {
            let now = Instant::now();
            let fx = self.controller.execute_menu_command(cmd, now);
            self.sync_and_present(fx, now);
        }
    }

    fn remove_tray_icon(&mut self) {
        if self.tray_added {
            let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = TRAY_ICON_UID;
            // SAFETY: removing our own previously registered tray icon.
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.tray_added = false;
        }
        if !self.tray_icon.is_null() {
            // SAFETY: destroying our own created HICON.
            unsafe {
                DestroyIcon(self.tray_icon);
            }
            self.tray_icon = ptr::null_mut();
        }
    }
}

/// Entrypoint for the native Windows Win32 Floating HUD.
pub fn run() -> Result<(), String> {
    // 1. Enable Per-Monitor V2 HiDPI awareness before any monitor/window call
    // SAFETY: standard process-wide DPI awareness setup on startup.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let paths = HudPaths::resolve();
    let _singleton = match SingletonGuard::acquire(&paths.lock_file) {
        Ok(Some(guard)) => guard,
        Ok(None) => return Ok(()),
        Err(err) => return Err(format!("failed to acquire Windows mutex: {err}")),
    };

    // SAFETY: retrieving current process module handle.
    let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
    let class_name = to_wide("AgyFloatingHudWindowClass");
    let window_title = to_wide("AGY Floating HUD");

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: ptr::null_mut(),
    };

    // SAFETY: `wc` is valid and `class_name` is null-terminated UTF-16.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return Err("RegisterClassExW failed".to_string());
    }

    let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    // SAFETY: creating our borderless layered topmost overlay window.
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            window_title.as_ptr(),
            WS_POPUP,
            0,
            0,
            160,
            40,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return Err("CreateWindowExW failed".to_string());
    }

    let hwnd_raw = hwnd as usize;
    let wake_cb: WakeCallback = Arc::new(move || {
        // SAFETY: `PostMessageW` is thread-safe and ignored if HWND is already gone.
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_ENGINE_WAKE, 0, 0);
        }
    });

    let (engine_handle, engine_rx) = spawn_engine_watcher(paths.clone(), false, Some(wake_cb));
    let initial_snapshot = match engine_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(EngineUpdate::Snapshot(snap)) => snap,
        Err(_) => snapshot_once(&paths, false),
    };

    let monitors = WinMonitorMap::query();
    let now = Instant::now();
    let controller = HudController::new(&paths, initial_snapshot, monitors.displays(), now);

    let tray_icon = create_tray_hicon();
    let tray_added = add_tray_icon(hwnd, tray_icon);

    let mut state = Box::new(WinHudState {
        hwnd,
        monitors,
        controller,
        engine_handle,
        engine_rx,
        tracking_leave: false,
        timer_armed: false,
        scheduled_timer_deadline: None,
        window_shown: false,
        menu_open: false,
        tray_icon,
        tray_added,
    });

    let state_ptr: *mut WinHudState = &mut *state;
    // SAFETY: storing raw pointer to boxed state that outlives the message loop until cleanup.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    // Initial render & presentation
    state.sync_and_present(
        ControllerEffects {
            needs_present: true,
            visibility_changed: true,
            ..ControllerEffects::default()
        },
        now,
    );

    // Event-driven Win32 message loop: sleeps with INFINITE when FrameScheduler returns None (0 fps idle!)
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    'main_loop: loop {
        // 1. Drain all pending Win32 messages
        loop {
            // SAFETY: polling our thread message queue.
            if unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            if msg.message == WM_QUIT {
                break 'main_loop;
            }
            // SAFETY: dispatching standard Win32 message.
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if state.controller.should_quit() {
            break;
        }

        // 2. Tick if deadline reached
        let now = Instant::now();
        let utc_now = Utc::now();
        let mut fx = state.drain_engine_updates(now);
        if let Some(deadline) = state.controller.next_frame_deadline(now, utc_now) {
            if now >= deadline {
                fx.merge(state.controller.tick(now, utc_now));
            }
        }
        if fx != ControllerEffects::default() {
            state.sync_and_present(fx, now);
            if state.controller.should_quit() {
                break;
            }
        }

        // 3. Sleep until next message or FrameScheduler deadline (INFINITE when idle -> 0% CPU!)
        let after = Instant::now();
        let wait_ms = match state.controller.next_frame_deadline(after, Utc::now()) {
            Some(deadline) => deadline
                .saturating_duration_since(after)
                .as_millis()
                .clamp(1, u32::MAX as u128) as u32,
            None => INFINITE,
        };
        // SAFETY: waiting on our thread message queue with no kernel handles.
        unsafe {
            MsgWaitForMultipleObjects(0, ptr::null(), 0, wait_ms, QS_ALLINPUT);
        }
    }

    // Clean teardown before dropping state
    state.kill_timer();
    state.remove_tray_icon();
    // SAFETY: clearing GWLP_USERDATA before destroying window and dropping state.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd);
    }
    let state = *state;
    state.engine_handle.shutdown();
    Ok(())
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return MA_NOACTIVATE as LRESULT;
    }

    // SAFETY: reading `GWLP_USERDATA` installed by `run()`.
    let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WinHudState;
    if raw_ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: `raw_ptr` is valid on the UI thread for the lifetime of the message loop.
    let state = unsafe { &mut *raw_ptr };

    match msg {
        WM_ENGINE_WAKE => {
            let now = Instant::now();
            let fx = state.drain_engine_updates(now);
            state.sync_and_present(fx, now);
            0
        }
        WM_TIMER => {
            if wparam == ANIM_TIMER_ID {
                state.kill_timer();
                let now = Instant::now();
                let fx = state.controller.tick(now, Utc::now());
                state.sync_and_present(fx, now);
            }
            0
        }
        WM_MOUSEMOVE => {
            if !state.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `tme` is properly initialized with `cbSize`.
                if unsafe { TrackMouseEvent(&mut tme) } != 0 {
                    state.tracking_leave = true;
                }
            }
            let (lx, ly) = state.cursor_logical();
            let now = Instant::now();
            let fx = state.controller.on_pointer_move(lx, ly, now);
            if fx.has_any_effect() {
                state.sync_and_present(fx, now);
            }
            0
        }
        WM_MOUSELEAVE => {
            state.tracking_leave = false;
            let now = Instant::now();
            let fx = state.controller.on_pointer_leave(now);
            if fx.has_any_effect() {
                state.sync_and_present(fx, now);
            }
            0
        }
        WM_LBUTTONDOWN => {
            // SAFETY: capturing pointer on our owned HWND for smooth dragging outside bounds.
            unsafe {
                SetCapture(hwnd);
            }
            let (lx, ly) = state.cursor_logical();
            let now = Instant::now();
            let fx = state.controller.on_pointer_down(lx, ly);
            state.sync_and_present(fx, now);
            0
        }
        WM_LBUTTONUP => {
            // SAFETY: releasing pointer capture.
            unsafe {
                ReleaseCapture();
            }
            let (lx, ly) = state.cursor_logical();
            let now = Instant::now();
            let fx = state.controller.on_pointer_up(lx, ly, now);
            state.sync_and_present(fx, now);
            0
        }
        WM_RBUTTONUP => {
            state.show_context_menu(false);
            0
        }
        WM_TRAY_ICON => {
            let event = (lparam & 0xFFFF) as u32;
            if event == WM_RBUTTONUP {
                state.show_context_menu(true);
            } else if event == WM_LBUTTONUP {
                let now = Instant::now();
                let fx = state
                    .controller
                    .execute_menu_command(MenuCommand::ToggleVisible, now);
                state.sync_and_present(fx, now);
            }
            0
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            state.monitors = WinMonitorMap::query();
            let now = Instant::now();
            let fx = state.controller.update_displays(state.monitors.displays());
            state.sync_and_present(fx, now);
            0
        }
        WM_CLOSE => {
            let now = Instant::now();
            let fx = state
                .controller
                .execute_menu_command(MenuCommand::Quit, now);
            state.sync_and_present(fx, now);
            0
        }
        WM_DESTROY => {
            state.kill_timer();
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Presents a tightly bounded premultiplied BGRA frame atomically via `UpdateLayeredWindow(ULW_ALPHA)`.
fn present_layered_window(hwnd: HWND, frame: &RenderFrame, phys_x: i32, phys_y: i32) {
    let w = frame.width_px as i32;
    let h = frame.height_px as i32;
    if w <= 0 || h <= 0 {
        return;
    }
    let bgra = frame.bgra_pixels();
    let expected_len = (w as usize) * (h as usize) * 4;
    if bgra.len() < expected_len {
        return;
    }

    // SAFETY: standard GDI DIB section creation + UpdateLayeredWindow commit + full GDI cleanup.
    unsafe {
        let screen_dc = GetDC(ptr::null_mut());
        if screen_dc.is_null() {
            return;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
            return;
        }

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // Negative height = top-down DIB matching tiny-skia row order
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: expected_len as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        let mut bits: *mut c_void = ptr::null_mut();
        let hbmp: HBITMAP =
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if !hbmp.is_null() && !bits.is_null() {
            ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), expected_len);
            let old_obj: HGDIOBJ = SelectObject(mem_dc, hbmp as HGDIOBJ);
            let pt_dst = POINT {
                x: phys_x,
                y: phys_y,
            };
            let size = SIZE { cx: w, cy: h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                hwnd, screen_dc, &pt_dst, &size, mem_dc, &pt_src, 0, &blend, ULW_ALPHA,
            );
            SelectObject(mem_dc, old_obj);
            DeleteObject(hbmp as HGDIOBJ);
        }

        DeleteDC(mem_dc);
        ReleaseDC(ptr::null_mut(), screen_dc);
    }
}

fn build_win32_menu(model: &MenuModel) -> HMENU {
    // SAFETY: creating a popup HMENU and recursively populating items.
    let root = unsafe { CreatePopupMenu() };
    if !root.is_null() {
        populate_win32_menu(root, &model.items);
    }
    root
}

fn populate_win32_menu(hmenu: HMENU, entries: &[MenuEntry]) {
    for entry in entries {
        match entry {
            MenuEntry::Action {
                label,
                command,
                enabled,
                ..
            } => {
                let wide = to_wide(label);
                let mut flags = MF_STRING;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                // SAFETY: `hmenu` is valid and `wide` is null-terminated UTF-16.
                unsafe {
                    AppendMenuW(
                        hmenu,
                        flags,
                        usize::from(command.to_menu_id()),
                        wide.as_ptr(),
                    );
                }
            }
            MenuEntry::Check {
                label,
                checked,
                command,
                enabled,
                ..
            } => {
                let wide = to_wide(label);
                let mut flags = MF_STRING | if *checked { MF_CHECKED } else { MF_UNCHECKED };
                if !enabled {
                    flags |= MF_GRAYED;
                }
                // SAFETY: `hmenu` is valid and `wide` is null-terminated UTF-16.
                unsafe {
                    AppendMenuW(
                        hmenu,
                        flags,
                        usize::from(command.to_menu_id()),
                        wide.as_ptr(),
                    );
                }
            }
            MenuEntry::Label { label } => {
                let wide = to_wide(label);
                // SAFETY: appending disabled header label.
                unsafe {
                    AppendMenuW(hmenu, MF_STRING | MF_GRAYED, 0, wide.as_ptr());
                }
            }
            MenuEntry::Submenu { label, items } => {
                // SAFETY: creating child submenu and attaching via `MF_POPUP`.
                let sub = unsafe { CreatePopupMenu() };
                if !sub.is_null() {
                    populate_win32_menu(sub, items);
                    let wide = to_wide(label);
                    unsafe {
                        AppendMenuW(hmenu, MF_POPUP, sub as usize, wide.as_ptr());
                    }
                }
            }
            MenuEntry::Separator => {
                // SAFETY: appending separator.
                unsafe {
                    AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null());
                }
            }
        }
    }
}

/// Creates a crisp 32x32 ARGB tray `HICON` programmatically (obsidian badge + cyan starburst).
fn create_tray_hicon() -> HICON {
    const SIZE: i32 = 32;
    let mut bgra = vec![0u8; (SIZE * SIZE * 4) as usize];
    let center = (SIZE as f32 - 1.0) * 0.5;
    let radius = 14.0f32;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = dx.hypot(dy);
            let idx = ((y * SIZE + x) * 4) as usize;
            if dist <= radius {
                let aa = (radius - dist).clamp(0.0, 1.0);
                let star = (dx.abs().powf(0.62) + dy.abs().powf(0.62)) <= 4.3;
                let (r, g, b, a) = if star {
                    (96u8, 224u8, 255u8, 255u8)
                } else if dist >= radius - 1.6 {
                    (120u8, 178u8, 255u8, (220.0 * aa) as u8)
                } else {
                    (14u8, 20u8, 34u8, (245.0 * aa) as u8)
                };
                bgra[idx] = b;
                bgra[idx + 1] = g;
                bgra[idx + 2] = r;
                bgra[idx + 3] = a;
            }
        }
    }

    // SAFETY: creating temporary color DIB + mask bitmap, creating HICON, then releasing bitmaps.
    unsafe {
        let hdc = GetDC(ptr::null_mut());
        if hdc.is_null() {
            return ptr::null_mut();
        }
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: bgra.len() as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let hbm_color = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        let hbm_mask = CreateBitmap(SIZE, SIZE, 1, 1, ptr::null());
        let mut hicon = ptr::null_mut();
        if !hbm_color.is_null() && !bits.is_null() && !hbm_mask.is_null() {
            ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), bgra.len());
            let ii = ICONINFO {
                fIcon: 1,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: hbm_mask,
                hbmColor: hbm_color,
            };
            hicon = CreateIconIndirect(&ii);
        }
        if !hbm_color.is_null() {
            DeleteObject(hbm_color as HGDIOBJ);
        }
        if !hbm_mask.is_null() {
            DeleteObject(hbm_mask as HGDIOBJ);
        }
        ReleaseDC(ptr::null_mut(), hdc);
        hicon
    }
}

fn add_tray_icon(hwnd: HWND, hicon: HICON) -> bool {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_UID;
    nid.uFlags = NIF_MESSAGE | NIF_TIP | if !hicon.is_null() { NIF_ICON } else { 0 };
    nid.uCallbackMessage = WM_TRAY_ICON;
    nid.hIcon = hicon;

    let tip = "AGY Floating HUD";
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
        *dst = src;
    }

    // SAFETY: registering system tray icon owned by `hwnd`.
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid) != 0 }
}

/// Focuses an already-running Antigravity Desktop window (`antigravity.exe` basename,
/// excluding browsers/terminals) via `EnumWindows` + `QueryFullProcessImageNameW`.
fn focus_antigravity_windows() {
    let mut found: HWND = ptr::null_mut();
    // SAFETY: synchronous `EnumWindows` with stack pointer `found`.
    unsafe {
        EnumWindows(
            Some(find_antigravity_window_proc),
            (&mut found as *mut HWND) as LPARAM,
        );
    }
    if found.is_null() {
        return;
    }

    // SAFETY: restoring and focusing the discovered Antigravity window cleanly via AttachThreadInput.
    unsafe {
        if IsIconic(found) != 0 {
            ShowWindow(found, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        if fg == found {
            return;
        }
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.is_null() {
            GetWindowThreadProcessId(fg, ptr::null_mut())
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(found, ptr::null_mut());

        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, 1) != 0;

        SetForegroundWindow(found);
        BringWindowToTop(found);

        if attached_target {
            AttachThreadInput(cur_tid, target_tid, 0);
        }
        if attached_fg {
            AttachThreadInput(cur_tid, fg_tid, 0);
        }
    }
}

unsafe extern "system" fn find_antigravity_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 {
        return 1;
    }
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc_handle.is_null() {
        return 1;
    }

    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(proc_handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
    };
    unsafe {
        CloseHandle(proc_handle);
    }
    if ok != 0 && len > 0 {
        let path = String::from_utf16_lossy(&buf[..(len as usize)]);
        if matches_antigravity_windows_exe(&path) {
            // SAFETY: `lparam` points to `found: HWND` in `focus_antigravity_windows`.
            unsafe {
                *(lparam as *mut HWND) = hwnd;
            }
            return 0; // Stop enumerating
        }
    }
    1
}

/// Plays a non-blocking Windows system sound alias via `PlaySoundW`.
fn play_windows_sound(sound: AlertSound) {
    let alias = match sound {
        AlertSound::Completed => "SystemAsterisk",
        AlertSound::Waiting => "SystemNotification",
        AlertSound::Error => "SystemExclamation",
    };
    let wide = to_wide(alias);
    // SAFETY: null-terminated UTF-16 alias name with `SND_ALIAS | SND_ASYNC`.
    unsafe {
        PlaySoundW(
            wide.as_ptr(),
            ptr::null_mut(),
            SND_ALIAS | SND_ASYNC | SND_NODEFAULT,
        );
    }
}
