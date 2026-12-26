//! Pure-Rust Linux X11 + D-Bus `ksni` HUD shell (ZERO GTK!).
//!
//! - 32-bit ARGB TrueColor borderless utility window (`_NET_WM_WINDOW_TYPE_UTILITY`,
//!   `_NET_WM_STATE_ABOVE`, `_NET_WM_STATE_STICKY`, `_NET_WM_STATE_SKIP_TASKBAR`,
//!   `_NET_WM_STATE_SKIP_PAGER`)
//! - Premultiplied BGRA `PutImage` presentation on tight bounds
//! - X11 `SHAPE` (`ShapeInput`) click-through outside `active_rect` (0 Hz polling)
//! - Event-driven `poll(2)` loop on X11 fd + wakeup pipe with `FrameScheduler` timeout (0% idle CPU)
//! - RandR `get_monitors` (`_NET_WORKAREA` fallback)
//! - EWMH `_NET_ACTIVE_WINDOW` focusing Antigravity by `WM_CLASS` (excluding browsers/terminals)
//! - Pure-Rust D-Bus `ksni` system tray serving the full `MenuModel`
//! - Non-blocking `pw-play` / `paplay` audio

use std::os::unix::io::{AsRawFd, RawFd};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use hud_core::{
    snapshot_once, spawn_engine_watcher, AlertSound, DisplayMetrics, EngineUpdate, HudPaths,
    HudSettings, NotchScreenMetrics, RectF, WakeCallback,
};
use hud_render::RenderFrame;
use ksni::blocking::TrayMethods;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::randr::{self, ConnectionExt as RandrConnectionExt};
use x11rb::protocol::shape::{self, ConnectionExt as ShapeConnectionExt};
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ClientMessageData, ClientMessageEvent, ClipOrdering, ColormapAlloc,
    ConfigureWindowAux, ConnectionExt as XprotoConnectionExt, CreateGCAux, CreateWindowAux,
    EventMask, ImageFormat, PropMode, Rectangle, VisualClass, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as WrapperConnectionExt;

use crate::controller::{ControllerEffects, HudController};
use crate::menu::{MenuCommand, MenuEntry, MenuModel};
use crate::positioning::{matches_antigravity_linux_wm_class, tight_window_rect};
use crate::singleton::SingletonGuard;

/// Non-blocking self-pipe used to wake `libc::poll` from background engine & D-Bus tray threads.
struct WakePipe {
    read_fd: RawFd,
    write_fd: RawFd,
}

impl WakePipe {
    fn new() -> Result<Self, String> {
        let mut fds = [0 as RawFd; 2];
        // SAFETY: `fds` is a valid 2-element array for `pipe(2)`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(format!(
                "failed to create wakeup pipe: {}",
                std::io::Error::last_os_error()
            ));
        }
        for fd in fds {
            // SAFETY: setting O_NONBLOCK and FD_CLOEXEC on freshly created pipe descriptors.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags >= 0 {
                    libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
                let fd_flags = libc::fcntl(fd, libc::F_GETFD);
                if fd_flags >= 0 {
                    libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
                }
            }
        }
        Ok(Self {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    fn wake(&self) {
        let byte = [1u8; 1];
        // SAFETY: non-blocking 1-byte write to open pipe fd.
        unsafe {
            let _ = libc::write(self.write_fd, byte.as_ptr().cast(), 1);
        }
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: non-blocking drain of open pipe read end.
            let n = unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        // SAFETY: closing owned pipe descriptors once on drop.
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

struct Atoms {
    net_wm_window_type: Atom,
    net_wm_window_type_utility: Atom,
    net_wm_state: Atom,
    net_wm_state_above: Atom,
    net_wm_state_sticky: Atom,
    net_wm_state_skip_taskbar: Atom,
    net_wm_state_skip_pager: Atom,
    net_workarea: Atom,
    net_client_list: Atom,
    net_active_window: Atom,
    net_wm_name: Atom,
    utf8_string: Atom,
    motif_wm_hints: Atom,
    wm_protocols: Atom,
    wm_delete_window: Atom,
}

impl Atoms {
    fn intern_all(conn: &RustConnection) -> Result<Self, String> {
        let intern = |name: &[u8]| -> Result<Atom, String> {
            conn.intern_atom(false, name)
                .map_err(|e| format!("intern_atom failed: {e}"))?
                .reply()
                .map(|r| r.atom)
                .map_err(|e| format!("intern_atom reply failed: {e}"))
        };
        Ok(Self {
            net_wm_window_type: intern(b"_NET_WM_WINDOW_TYPE")?,
            net_wm_window_type_utility: intern(b"_NET_WM_WINDOW_TYPE_UTILITY")?,
            net_wm_state: intern(b"_NET_WM_STATE")?,
            net_wm_state_above: intern(b"_NET_WM_STATE_ABOVE")?,
            net_wm_state_sticky: intern(b"_NET_WM_STATE_STICKY")?,
            net_wm_state_skip_taskbar: intern(b"_NET_WM_STATE_SKIP_TASKBAR")?,
            net_wm_state_skip_pager: intern(b"_NET_WM_STATE_SKIP_PAGER")?,
            net_workarea: intern(b"_NET_WORKAREA")?,
            net_client_list: intern(b"_NET_CLIENT_LIST")?,
            net_active_window: intern(b"_NET_ACTIVE_WINDOW")?,
            net_wm_name: intern(b"_NET_WM_NAME")?,
            utf8_string: intern(b"UTF8_STRING")?,
            motif_wm_hints: intern(b"_MOTIF_WM_HINTS")?,
            wm_protocols: intern(b"WM_PROTOCOLS")?,
            wm_delete_window: intern(b"WM_DELETE_WINDOW")?,
        })
    }
}

/// Pure-Rust D-Bus StatusNotifierItem tray (zero GTK!).
struct LinuxHudTray {
    settings: HudSettings,
    cmd_tx: Sender<MenuCommand>,
    wake: WakeCallback,
    icon_pixmap: Vec<ksni::Icon>,
}

impl LinuxHudTray {
    fn new(settings: HudSettings, cmd_tx: Sender<MenuCommand>, wake: WakeCallback) -> Self {
        Self {
            settings,
            cmd_tx,
            wake,
            icon_pixmap: vec![build_tray_icon_argb32()],
        }
    }

    fn emit(&self, cmd: MenuCommand) {
        let _ = self.cmd_tx.send(cmd);
        (self.wake)();
    }
}

fn escape_dbus_label(label: &str) -> String {
    label.replace('_', "__")
}

fn convert_menu_entries(entries: &[MenuEntry]) -> Vec<ksni::MenuItem<LinuxHudTray>> {
    use ksni::menu::{CheckmarkItem, StandardItem, Submenu};

    entries
        .iter()
        .map(|entry| match entry {
            MenuEntry::Action {
                label,
                command,
                enabled,
                ..
            } => {
                let cmd = *command;
                StandardItem {
                    label: escape_dbus_label(label),
                    enabled: *enabled,
                    activate: Box::new(move |this: &mut LinuxHudTray, _token| {
                        this.emit(cmd);
                    }),
                    ..Default::default()
                }
                .into()
            }
            MenuEntry::Check {
                label,
                checked,
                command,
                enabled,
                ..
            } => {
                let cmd = *command;
                CheckmarkItem {
                    label: escape_dbus_label(label),
                    checked: *checked,
                    enabled: *enabled,
                    activate: Box::new(move |this: &mut LinuxHudTray, _token| {
                        this.emit(cmd);
                    }),
                    ..Default::default()
                }
                .into()
            }
            MenuEntry::Label { label } => StandardItem {
                label: escape_dbus_label(label),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuEntry::Submenu { label, items } => Submenu {
                label: escape_dbus_label(label),
                submenu: convert_menu_entries(items),
                ..Default::default()
            }
            .into(),
            MenuEntry::Separator => ksni::MenuItem::Separator,
        })
        .collect()
}

impl ksni::Tray for LinuxHudTray {
    fn id(&self) -> String {
        "agy-floating-hud".to_string()
    }

    fn title(&self) -> String {
        "AGY Floating HUD".to_string()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon_pixmap.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "AGY Floating HUD".to_string(),
            description: "Antigravity 多会话桌面悬浮窗".to_string(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32, _xdg_token: Option<String>) {
        self.emit(MenuCommand::ToggleVisible);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let model = MenuModel::build(&self.settings, false);
        convert_menu_entries(&model.items)
    }
}

/// Generates a crisp 22x22 ARGB32 (network byte order) dark obsidian badge with cyan starburst
/// so the Linux system tray icon renders cleanly without external icon files.
fn build_tray_icon_argb32() -> ksni::Icon {
    const SIZE: i32 = 22;
    let mut data = vec![0u8; (SIZE * SIZE * 4) as usize];
    let center = (SIZE as f32 - 1.0) * 0.5;
    let radius = 9.5f32;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = dx.hypot(dy);
            let idx = ((y * SIZE + x) * 4) as usize;

            if dist <= radius {
                let edge_aa = (radius - dist).clamp(0.0, 1.0);
                // 4-point starburst silhouette inside obsidian circle
                let star = (dx.abs().powf(0.62) + dy.abs().powf(0.62)) <= 3.15;
                let (r, g, b, a) = if star {
                    (96u8, 224u8, 255u8, 255u8)
                } else if dist >= radius - 1.25 {
                    (120u8, 178u8, 255u8, (220.0 * edge_aa) as u8)
                } else {
                    (14u8, 20u8, 34u8, (245.0 * edge_aa) as u8)
                };
                // ARGB32 network byte order
                data[idx] = a;
                data[idx + 1] = r;
                data[idx + 2] = g;
                data[idx + 3] = b;
            }
        }
    }

    ksni::Icon {
        width: SIZE,
        height: SIZE,
        data,
    }
}

/// Entrypoint for the Linux X11 + D-Bus `ksni` Floating HUD.
pub fn run() -> Result<(), String> {
    // Graceful diagnostic exit on pure Wayland without XWayland DISPLAY
    let display_var = std::env::var("DISPLAY").unwrap_or_default();
    if display_var.trim().is_empty() {
        eprintln!(
            "agy-floating-hud: DISPLAY is not set (pure Wayland session without XWayland).\n\
             X11 / XWayland is required in this version (native Wayland layer-shell is not yet supported).\n\
             Start an X11/XWayland session or ensure DISPLAY is exported, then retry."
        );
        return Ok(());
    }

    let paths = HudPaths::resolve();
    let _singleton = match SingletonGuard::acquire(&paths.lock_file) {
        Ok(Some(guard)) => guard,
        Ok(None) => return Ok(()),
        Err(err) => return Err(format!("failed to acquire singleton lock: {err}")),
    };

    let (conn, screen_num) = RustConnection::connect(None)
        .map_err(|e| format!("failed to connect to X11 display '{display_var}': {e}"))?;
    let atoms = Atoms::intern_all(&conn)?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;

    let (depth, visual_id) =
        find_argb32_visual(screen).unwrap_or((screen.root_depth, screen.root_visual));
    let colormap = conn
        .generate_id()
        .map_err(|e| format!("generate colormap id failed: {e}"))?;
    conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual_id)
        .map_err(|e| format!("create_colormap failed: {e}"))?;

    let window = conn
        .generate_id()
        .map_err(|e| format!("generate window id failed: {e}"))?;
    let event_mask = EventMask::EXPOSURE
        | EventMask::ENTER_WINDOW
        | EventMask::LEAVE_WINDOW
        | EventMask::POINTER_MOTION
        | EventMask::BUTTON_PRESS
        | EventMask::BUTTON_RELEASE
        | EventMask::STRUCTURE_NOTIFY;

    conn.create_window(
        depth,
        window,
        root,
        0,
        0,
        160,
        40,
        0,
        WindowClass::INPUT_OUTPUT,
        visual_id,
        &CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(colormap)
            .event_mask(event_mask),
    )
    .map_err(|e| format!("create_window failed: {e}"))?;

    let gc = conn
        .generate_id()
        .map_err(|e| format!("generate gc id failed: {e}"))?;
    conn.create_gc(gc, window, &CreateGCAux::new())
        .map_err(|e| format!("create_gc failed: {e}"))?;

    configure_ewmh_window(&conn, window, &atoms)?;

    // Subscribe to RandR display topology changes (best-effort)
    let _ = conn.randr_select_input(root, randr::NotifyMask::SCREEN_CHANGE);
    let _ = conn.flush();

    let scale_factor = detect_x11_scale_factor(&conn, root);
    let displays = query_x11_displays(&conn, root, screen, &atoms, scale_factor);

    let wake_pipe = Arc::new(WakePipe::new()?);
    let wake_pipe_for_cb = Arc::clone(&wake_pipe);
    let wake_cb: WakeCallback = Arc::new(move || {
        wake_pipe_for_cb.wake();
    });

    let (engine_handle, engine_rx) =
        spawn_engine_watcher(paths.clone(), false, Some(Arc::clone(&wake_cb)));

    let initial_snapshot = match engine_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(EngineUpdate::Snapshot(snap)) => snap,
        Err(_) => snapshot_once(&paths, false),
    };

    let (menu_tx, menu_rx) = mpsc::channel::<MenuCommand>();
    let tray_handle = LinuxHudTray::new(
        initial_snapshot.settings.clone(),
        menu_tx,
        Arc::clone(&wake_cb),
    )
    .assume_sni_available(true)
    .spawn()
    .ok();

    let now = Instant::now();
    let mut controller = HudController::new(&paths, initial_snapshot, displays, now);
    let mut x11_state = X11PresentState::new(window, gc, depth, scale_factor);

    // Initial render & map
    let init_origin = controller.canvas_origin();
    let init_visible = controller.is_visible();
    if let Some(frame) = controller.render_if_needed(now, Utc::now()) {
        x11_state.present(&conn, &atoms, frame, init_origin, init_visible)?;
    } else if init_visible {
        x11_state.set_visible(&conn, &atoms, true)?;
    }

    run_x11_event_loop(
        &conn,
        root,
        &atoms,
        &wake_pipe,
        &engine_handle,
        &engine_rx,
        &menu_rx,
        tray_handle.as_ref(),
        &mut controller,
        &mut x11_state,
    )?;

    if let Some(handle) = tray_handle {
        handle.shutdown();
    }
    engine_handle.shutdown();
    let _ = conn.free_gc(gc);
    let _ = conn.destroy_window(window);
    let _ = conn.free_colormap(colormap);
    let _ = conn.flush();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_x11_event_loop(
    conn: &RustConnection,
    root: Window,
    atoms: &Atoms,
    wake_pipe: &WakePipe,
    engine_handle: &hud_core::EngineHandle,
    engine_rx: &Receiver<EngineUpdate>,
    menu_rx: &Receiver<MenuCommand>,
    tray_handle: Option<&ksni::blocking::Handle<LinuxHudTray>>,
    controller: &mut HudController,
    x11_state: &mut X11PresentState,
) -> Result<(), String> {
    let x11_fd = conn.stream().as_raw_fd();
    let mut pollfds = [
        libc::pollfd {
            fd: x11_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake_pipe.read_fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];

    while !controller.should_quit() {
        let mut effects = ControllerEffects::default();
        let now = Instant::now();
        let utc_now = Utc::now();

        // 1. Drain all queued X11 events
        loop {
            match conn.poll_for_event() {
                Ok(Some(ev)) => {
                    handle_x11_event(
                        conn,
                        root,
                        atoms,
                        ev,
                        now,
                        controller,
                        x11_state,
                        &mut effects,
                    );
                }
                Ok(None) => break,
                Err(err) => {
                    return Err(format!("X11 connection closed: {err}"));
                }
            }
        }

        // 2. Drain engine updates
        while let Ok(EngineUpdate::Snapshot(snap)) = engine_rx.try_recv() {
            effects.merge(controller.apply_engine_snapshot(snap, now));
        }

        // 3. Drain D-Bus tray menu commands
        while let Ok(cmd) = menu_rx.try_recv() {
            effects.merge(controller.execute_menu_command(cmd, now));
        }

        // 4. Advance animations / timers only when deadline is reached
        if controller
            .next_frame_deadline(now, utc_now)
            .is_some_and(|d| now >= d)
        {
            effects.merge(controller.tick(now, utc_now));
        }

        // 5. Execute side effects
        effects.dispatch_to_engine(engine_handle);

        if effects.menu_changed {
            if let Some(handle) = tray_handle {
                let next_settings = controller.settings().clone();
                handle.update(|tray| {
                    tray.settings = next_settings;
                });
            }
        }

        if let Some(sound) = effects.sound_to_play {
            play_linux_sound(sound);
        }

        if effects.focus_antigravity {
            focus_antigravity_x11(conn, root, atoms);
        }

        if controller.should_quit() || effects.quit {
            break;
        }

        if !controller.is_visible() {
            if effects.visibility_changed || x11_state.mapped {
                let _ = x11_state.set_visible(conn, atoms, false);
            }
        } else {
            let origin = controller.canvas_origin();
            if let Some(frame) = controller.render_if_needed(now, utc_now) {
                let _ = x11_state.present(conn, atoms, frame, origin, true);
            } else if effects.window_moved || effects.visibility_changed {
                if let Some(frame) = controller.last_frame() {
                    let _ = x11_state.move_window(conn, atoms, frame, origin, true);
                }
            }
        }

        let _ = conn.flush();

        // 6. Park until next X11 event, wakeup pipe signal, or FrameScheduler deadline (0% idle CPU!)
        let after = Instant::now();
        let timeout_ms = match controller.next_frame_deadline(after, Utc::now()) {
            Some(deadline) => {
                let ms = deadline.saturating_duration_since(after).as_millis();
                ms.clamp(1, i32::MAX as u128) as i32
            }
            None => -1,
        };

        pollfds[0].revents = 0;
        pollfds[1].revents = 0;
        // SAFETY: `pollfds` points to 2 valid `pollfd` structs with open fds.
        let rc = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                timeout_ms,
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll(2) failed: {err}"));
        }
        if (pollfds[1].revents & libc::POLLIN) != 0 {
            wake_pipe.drain();
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_x11_event(
    conn: &RustConnection,
    root: Window,
    atoms: &Atoms,
    event: Event,
    now: Instant,
    controller: &mut HudController,
    x11_state: &mut X11PresentState,
    effects: &mut ControllerEffects,
) {
    let inv_scale = 1.0 / x11_state.scale_factor.max(1.0);
    match event {
        Event::Expose(ev) if ev.count == 0 => {
            let _ = x11_state.reblit(conn);
        }
        Event::EnterNotify(ev) => {
            let sx = f32::from(ev.root_x) * inv_scale;
            let sy = f32::from(ev.root_y) * inv_scale;
            effects.merge(controller.on_pointer_move(sx, sy, now));
        }
        Event::MotionNotify(ev) => {
            let sx = f32::from(ev.root_x) * inv_scale;
            let sy = f32::from(ev.root_y) * inv_scale;
            effects.merge(controller.on_pointer_move(sx, sy, now));
        }
        Event::LeaveNotify(_) => {
            effects.merge(controller.on_pointer_leave(now));
        }
        Event::ButtonPress(ev) => {
            let sx = f32::from(ev.root_x) * inv_scale;
            let sy = f32::from(ev.root_y) * inv_scale;
            if ev.detail == 1 {
                effects.merge(controller.on_pointer_down(sx, sy));
            } else if ev.detail == 3 {
                // Right-clicking HUD toggles pinned expanded mode for quick access alongside ksni tray
                effects.merge(controller.execute_menu_command(MenuCommand::TogglePinned, now));
            }
        }
        Event::ButtonRelease(ev) => {
            if ev.detail == 1 {
                let sx = f32::from(ev.root_x) * inv_scale;
                let sy = f32::from(ev.root_y) * inv_scale;
                effects.merge(controller.on_pointer_up(sx, sy, now));
            }
        }
        Event::RandrScreenChangeNotify(_) => {
            let scale = detect_x11_scale_factor(conn, root);
            x11_state.scale_factor = scale;
            if let Some(screen) = conn.setup().roots.first() {
                let displays = query_x11_displays(conn, root, screen, atoms, scale);
                effects.merge(controller.update_displays(displays));
            }
        }
        Event::ClientMessage(ev)
            if ev.type_ == atoms.wm_protocols
                && ev.format == 32
                && ev.data.as_data32()[0] == atoms.wm_delete_window =>
        {
            effects.merge(controller.execute_menu_command(MenuCommand::Quit, now));
        }
        _ => {}
    }
}

struct X11PresentState {
    window: Window,
    gc: xproto::Gcontext,
    depth: u8,
    scale_factor: f32,
    mapped: bool,
    last_geom: Option<(i32, i32, u32, u32)>,
    last_shape: Option<(i16, i16, u16, u16)>,
    last_bgra: Vec<u8>,
    last_size_px: (u32, u32),
}

impl X11PresentState {
    fn new(window: Window, gc: xproto::Gcontext, depth: u8, scale_factor: f32) -> Self {
        Self {
            window,
            gc,
            depth,
            scale_factor,
            mapped: false,
            last_geom: None,
            last_shape: None,
            last_bgra: Vec::new(),
            last_size_px: (0, 0),
        }
    }

    fn set_visible(
        &mut self,
        conn: &RustConnection,
        atoms: &Atoms,
        visible: bool,
    ) -> Result<(), String> {
        if visible && !self.mapped {
            apply_net_wm_state(conn, self.window, atoms)?;
            conn.map_window(self.window)
                .map_err(|e| format!("map_window failed: {e}"))?;
            self.mapped = true;
        } else if !visible && self.mapped {
            conn.unmap_window(self.window)
                .map_err(|e| format!("unmap_window failed: {e}"))?;
            self.mapped = false;
        }
        Ok(())
    }

    fn move_window(
        &mut self,
        conn: &RustConnection,
        atoms: &Atoms,
        frame: &RenderFrame,
        canvas_origin: (f32, f32),
        visible: bool,
    ) -> Result<(), String> {
        let tight = tight_window_rect(canvas_origin, frame.logical_bounds);
        let x_px = (tight.x * frame.scale_factor).round() as i32;
        let y_px = (tight.y * frame.scale_factor).round() as i32;
        let geom = (x_px, y_px, frame.width_px.max(1), frame.height_px.max(1));
        if self.last_geom != Some(geom) {
            conn.configure_window(
                self.window,
                &ConfigureWindowAux::new()
                    .x(geom.0)
                    .y(geom.1)
                    .width(geom.2)
                    .height(geom.3),
            )
            .map_err(|e| format!("configure_window failed: {e}"))?;
            self.last_geom = Some(geom);
        }
        self.set_visible(conn, atoms, visible)
    }

    fn present(
        &mut self,
        conn: &RustConnection,
        atoms: &Atoms,
        frame: &RenderFrame,
        canvas_origin: (f32, f32),
        visible: bool,
    ) -> Result<(), String> {
        self.move_window(conn, atoms, frame, canvas_origin, visible)?;

        // Update X11 SHAPE ShapeInput bounding rect matching active_rect for 0-polling click-through
        let scale = frame.scale_factor;
        let rel_x = ((frame.active_rect.x - frame.logical_bounds.x) * scale)
            .floor()
            .clamp(0.0, frame.width_px as f32) as i16;
        let rel_y = ((frame.active_rect.y - frame.logical_bounds.y) * scale)
            .floor()
            .clamp(0.0, frame.height_px as f32) as i16;
        let rel_w = (frame.active_rect.width * scale)
            .ceil()
            .clamp(1.0, frame.width_px.saturating_sub(rel_x as u32) as f32)
            as u16;
        let rel_h = (frame.active_rect.height * scale)
            .ceil()
            .clamp(1.0, frame.height_px.saturating_sub(rel_y as u32) as f32)
            as u16;
        let shape_key = (rel_x, rel_y, rel_w, rel_h);
        if self.last_shape != Some(shape_key) {
            let input_rect = Rectangle {
                x: rel_x,
                y: rel_y,
                width: rel_w,
                height: rel_h,
            };
            let _ = conn.shape_rectangles(
                shape::SO::SET,
                shape::SK::INPUT,
                ClipOrdering::UNSORTED,
                self.window,
                0,
                0,
                &[input_rect],
            );
            self.last_shape = Some(shape_key);
        }

        self.last_bgra = frame.bgra_pixels();
        self.last_size_px = (frame.width_px, frame.height_px);
        self.reblit(conn)
    }

    fn reblit(&self, conn: &RustConnection) -> Result<(), String> {
        let (w, h) = self.last_size_px;
        if w == 0 || h == 0 || self.last_bgra.is_empty() {
            return Ok(());
        }
        let stride = (w as usize) * 4;
        if stride == 0 {
            return Ok(());
        }
        let max_req = conn.maximum_request_bytes().saturating_sub(256).max(stride);
        let rows_per_strip = (max_req / stride).max(1) as u32;

        let mut y = 0u32;
        while y < h {
            let strip_h = (h - y).min(rows_per_strip);
            let start = (y as usize) * stride;
            let end = start + (strip_h as usize) * stride;
            if end <= self.last_bgra.len() {
                conn.put_image(
                    ImageFormat::Z_PIXMAP,
                    self.window,
                    self.gc,
                    w as u16,
                    strip_h as u16,
                    0,
                    y as i16,
                    0,
                    self.depth,
                    &self.last_bgra[start..end],
                )
                .map_err(|e| format!("put_image failed: {e}"))?;
            }
            y += strip_h;
        }
        Ok(())
    }
}

fn find_argb32_visual(screen: &xproto::Screen) -> Option<(u8, xproto::Visualid)> {
    for depth in &screen.allowed_depths {
        if depth.depth == 32 {
            for vis in &depth.visuals {
                if vis.class == VisualClass::TRUE_COLOR {
                    return Some((32, vis.visual_id));
                }
            }
        }
    }
    None
}

fn configure_ewmh_window(
    conn: &RustConnection,
    window: Window,
    atoms: &Atoms,
) -> Result<(), String> {
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atoms.net_wm_window_type,
        AtomEnum::ATOM,
        &[atoms.net_wm_window_type_utility],
    )
    .map_err(|e| format!("set _NET_WM_WINDOW_TYPE failed: {e}"))?;

    apply_net_wm_state(conn, window, atoms)?;

    // Borderless via Motif WM hints (flags = MWM_HINTS_DECORATIONS (2), decorations = 0)
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atoms.motif_wm_hints,
        atoms.motif_wm_hints,
        &[2, 0, 0, 0, 0],
    )
    .map_err(|e| format!("set _MOTIF_WM_HINTS failed: {e}"))?;

    // WM_HINTS: InputHint (bit 0) = 1, input = 0 -> never steal focus on click
    conn.change_property32(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &[1, 0, 1, 0, 0, 0, 0, 0, 0],
    )
    .map_err(|e| format!("set WM_HINTS failed: {e}"))?;

    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"agy-floating-hud\0AgyFloatingHud\0",
    )
    .map_err(|e| format!("set WM_CLASS failed: {e}"))?;

    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        b"AGY Floating HUD",
    )
    .map_err(|e| format!("set WM_NAME failed: {e}"))?;

    conn.change_property8(
        PropMode::REPLACE,
        window,
        atoms.net_wm_name,
        atoms.utf8_string,
        b"AGY Floating HUD",
    )
    .map_err(|e| format!("set _NET_WM_NAME failed: {e}"))?;

    conn.change_property32(
        PropMode::REPLACE,
        window,
        atoms.wm_protocols,
        AtomEnum::ATOM,
        &[atoms.wm_delete_window],
    )
    .map_err(|e| format!("set WM_PROTOCOLS failed: {e}"))?;

    Ok(())
}

fn apply_net_wm_state(conn: &RustConnection, window: Window, atoms: &Atoms) -> Result<(), String> {
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atoms.net_wm_state,
        AtomEnum::ATOM,
        &[
            atoms.net_wm_state_above,
            atoms.net_wm_state_sticky,
            atoms.net_wm_state_skip_taskbar,
            atoms.net_wm_state_skip_pager,
        ],
    )
    .map_err(|e| format!("set _NET_WM_STATE failed: {e}"))?;
    Ok(())
}

fn detect_x11_scale_factor(conn: &RustConnection, root: Window) -> f32 {
    for env_key in ["GDK_SCALE", "QT_SCALE_FACTOR"] {
        if let Ok(raw) = std::env::var(env_key) {
            if let Ok(v) = raw.trim().parse::<f32>() {
                if v.is_finite() && (1.0..=4.0).contains(&v) {
                    return v;
                }
            }
        }
    }
    if let Ok(cookie) = conn.get_property(
        false,
        root,
        AtomEnum::RESOURCE_MANAGER,
        AtomEnum::STRING,
        0,
        16 * 1024,
    ) {
        if let Ok(reply) = cookie.reply() {
            let text = String::from_utf8_lossy(&reply.value);
            for line in text.lines() {
                if let Some(rest) = line.trim().strip_prefix("Xft.dpi:") {
                    if let Ok(dpi) = rest.trim().parse::<f32>() {
                        if dpi.is_finite() && dpi >= 72.0 {
                            return (dpi / 96.0).clamp(1.0, 4.0);
                        }
                    }
                }
            }
        }
    }
    1.0
}

fn read_net_workarea(conn: &RustConnection, root: Window, atoms: &Atoms) -> Option<RectF> {
    let reply = conn
        .get_property(false, root, atoms.net_workarea, AtomEnum::CARDINAL, 0, 4)
        .ok()?
        .reply()
        .ok()?;
    let vals: Vec<u32> = reply.value32()?.collect();
    if vals.len() >= 4 && vals[2] > 0 && vals[3] > 0 {
        Some(RectF::new(
            vals[0] as f32,
            vals[1] as f32,
            vals[2] as f32,
            vals[3] as f32,
        ))
    } else {
        None
    }
}

fn intersect_rect(a: RectF, b: RectF) -> Option<RectF> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.max_x().min(b.max_x());
    let y1 = a.max_y().min(b.max_y());
    if x1 > x0 + 64.0 && y1 > y0 + 64.0 {
        Some(RectF::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

fn query_x11_displays(
    conn: &RustConnection,
    root: Window,
    screen: &xproto::Screen,
    atoms: &Atoms,
    scale_factor: f32,
) -> Vec<DisplayMetrics> {
    let inv_scale = 1.0 / scale_factor.max(1.0);
    let net_workarea = read_net_workarea(conn, root, atoms).map(|r| {
        RectF::new(
            r.x * inv_scale,
            r.y * inv_scale,
            r.width * inv_scale,
            r.height * inv_scale,
        )
    });

    let mut out = Vec::new();
    if let Ok(cookie) = conn.randr_get_monitors(root, true) {
        if let Ok(reply) = cookie.reply() {
            for mon in reply.monitors {
                if mon.width == 0 || mon.height == 0 {
                    continue;
                }
                let full = RectF::new(
                    f32::from(mon.x) * inv_scale,
                    f32::from(mon.y) * inv_scale,
                    f32::from(mon.width) * inv_scale,
                    f32::from(mon.height) * inv_scale,
                );
                let work = net_workarea
                    .and_then(|wa| intersect_rect(full, wa))
                    .unwrap_or(full);
                let display = DisplayMetrics {
                    full_frame: full,
                    work_area: work,
                    scale_factor,
                    notch: NotchScreenMetrics {
                        has_hardware_notch: false,
                        notch_width: 0.0,
                        notch_height: 0.0,
                        notch_center_x: full.mid_x(),
                        menu_bar_height: (work.y - full.y).max(0.0),
                        screen_frame: full,
                        visible_frame: work,
                    },
                };
                if mon.primary {
                    out.insert(0, display);
                } else {
                    out.push(display);
                }
            }
        }
    }

    if out.is_empty() {
        let full = RectF::new(
            0.0,
            0.0,
            f32::from(screen.width_in_pixels) * inv_scale,
            f32::from(screen.height_in_pixels) * inv_scale,
        );
        let work = net_workarea
            .and_then(|wa| intersect_rect(full, wa))
            .unwrap_or(full);
        out.push(DisplayMetrics {
            full_frame: full,
            work_area: work,
            scale_factor,
            notch: NotchScreenMetrics {
                has_hardware_notch: false,
                notch_width: 0.0,
                notch_height: 0.0,
                notch_center_x: full.mid_x(),
                menu_bar_height: (work.y - full.y).max(0.0),
                screen_frame: full,
                visible_frame: work,
            },
        });
    }

    out
}

/// Focuses an already-running Antigravity Desktop window via EWMH `_NET_ACTIVE_WINDOW`
/// matching `WM_CLASS` containing `antigravity` while excluding browsers and terminals.
fn focus_antigravity_x11(conn: &RustConnection, root: Window, atoms: &Atoms) {
    let Ok(cookie) = conn.get_property(
        false,
        root,
        atoms.net_client_list,
        AtomEnum::WINDOW,
        0,
        1024,
    ) else {
        return;
    };
    let Ok(reply) = cookie.reply() else {
        return;
    };
    let Some(clients) = reply.value32() else {
        return;
    };

    for client in clients {
        let Ok(prop_cookie) =
            conn.get_property(false, client, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
        else {
            continue;
        };
        let Ok(prop_reply) = prop_cookie.reply() else {
            continue;
        };
        let wm_class = String::from_utf8_lossy(&prop_reply.value);
        if matches_antigravity_linux_wm_class(&wm_class) {
            let msg = ClientMessageEvent {
                response_type: xproto::CLIENT_MESSAGE_EVENT,
                format: 32,
                sequence: 0,
                window: client,
                type_: atoms.net_active_window,
                data: ClientMessageData::from([1u32, x11rb::CURRENT_TIME, 0, 0, 0]),
            };
            let _ = conn.send_event(
                false,
                root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                msg,
            );
            let _ = conn.flush();
            return;
        }
    }
}

/// Best-effort non-blocking Linux sound alert via `pw-play` or `paplay`.
fn play_linux_sound(sound: AlertSound) {
    let candidates: &[&str] = match sound {
        AlertSound::Completed => &[
            "/usr/share/sounds/freedesktop/stereo/complete.oga",
            "/usr/share/sounds/freedesktop/stereo/message.oga",
            "/usr/share/sounds/freedesktop/stereo/bell.oga",
        ],
        AlertSound::Waiting => &[
            "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga",
            "/usr/share/sounds/freedesktop/stereo/dialog-information.oga",
            "/usr/share/sounds/freedesktop/stereo/bell.oga",
        ],
        AlertSound::Error => &[
            "/usr/share/sounds/freedesktop/stereo/dialog-warning.oga",
            "/usr/share/sounds/freedesktop/stereo/dialog-error.oga",
            "/usr/share/sounds/freedesktop/stereo/bell.oga",
        ],
    };

    let Some(sound_path) = candidates
        .iter()
        .copied()
        .find(|path| Path::new(path).is_file())
    else {
        return;
    };

    let sound_owned = sound_path.to_string();
    // Spawn on a detached helper thread so child wait never stalls UI and leaves zero zombies.
    std::thread::spawn(move || {
        for player in ["pw-play", "paplay"] {
            if let Ok(mut child) = Command::new(player)
                .arg(&sound_owned)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                let _ = child.wait();
                return;
            }
        }
    });
}
