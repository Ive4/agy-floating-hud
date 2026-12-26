# AGY Floating HUD — Cross-Platform Rust Rewrite & Resource Optimization Design

Date: 2026-12-26
Status: Proposed (Pending Approval)

---

## 1. Intent & Why

AGY Floating HUD currently runs only on macOS via a 7,420-line Swift/SwiftUI application (`macos/AgyFloatingHud.swift`), a Python lifecycle hook (`hooks/hud_tracker.py`), and a Node.js Antigravity sidecar (`sidecars/floating_hud/main.mjs`).

This project addresses three core goals:
1. **Cross-platform support in Rust (Windows + macOS + Linux)**, making Windows a first-class platform with native overlay behavior and zero Python/Swift dependencies.
2. **Drastic resource optimization**, fixing the high CPU, GPU/WindowServer, memory, and disk-write overhead observed on macOS today.
3. **Full 1:1 feature parity** with the existing macOS HUD: all 12 collapsed styles, 3 expanded styles, 5 themes, 4 hover morph physics modes, drag & notch magnetic snap, click-through, `<5ms` click-to-jump, right-click/tray controls, completion sounds, and seamless Antigravity sidecar sync.

---

## 2. Root-Cause Audit of Current macOS Resource Usage

Inspection of `macos/AgyFloatingHud.swift`, `sidecars/floating_hud/main.mjs`, and `hooks.json` identified five primary overhead sources that this rewrite eliminates by architecture:

| Bottleneck in Current macOS Implementation | Why It Wastes Resources | Rust Architecture Fix |
|---|---|---|
| Permanently mounted expanded SwiftUI subtrees + `TimelineView` (`6–30fps`) inside collapsed HUD | Keeps ticking and diffing hidden expanded cards, aurora blobs, and progress washes even while collapsed/idle | **0 fps idle scheduler**: never lay out or rasterize expanded trees when collapsed; pause all timers when idle (`0` active sessions, no morph in flight) |
| Permanent `500×600` (`1000×1200@2x`) `NSPanel` + live `NSVisualEffectView` blur | Forces WindowServer GPU to continuously composite & Gaussian-blur a large backing store even for a small pill | **Tight active-bounds `tiny-skia` vector glass**: zero GPU context, zero `NSVisualEffectView`, upload only tight visible bounds |
| Permanent `25Hz` (`40ms`) `hoverPollTimer` + global `NSEvent` monitor | Wakes main thread 25×/sec forever even when cursor is stationary | **0 Hz polling**: native `UpdateLayeredWindow` alpha click-through on Windows, X11 `SHAPE` input mask on Linux, event-only `NSEvent`/`NSTrackingArea` on macOS |
| `0.5s` main-thread timer mutating `@Published now`/`pulseTick` + scanning `conversations/` | Full SwiftUI root diff every 500ms + `contentsOfDirectory` & 2× `stat` per `.db`/`-wal` on `@MainActor` | **Dedicated background engine thread**: `notify` watcher (80ms debounce) + adaptive fallback (1s active / 5s idle) + cached DB list (full dir rescan every 15s or on dir change) |
| Unconditional `3s` `helper_status.json` writes, `250ms` sidecar poll, `5s` `bridge_status.json` writes, per-tool `python3` spawn | Constant SSD churn + ~45ms interpreter startup on every tool call | **Change-only writes** in both Rust HUD and `main.mjs`, remove `250ms` sidecar poll, and invoke native Rust `<bin> hook` directly (<3ms, zero Python/Node) |

### Target Resource Budgets
- **Idle CPU (0 active sessions, no hover morph)**: `~0.0–0.2%` (0 fps, 0 mouse polling wakeups)
- **Active Collapsed CPU (1+ active sessions)**: `< 1.5%` (gentle 12–15 fps only on animated beacons, 1 fps on timer-only styles)
- **Resident Memory (RSS)**: `~12–25 MB` (no WebView, no `wgpu`/GPU driver heap, no GTK)
- **GPU Contexts / Discrete GPU Wakeups**: `0`
- **Hook Cold-Start Latency**: `< 5 ms` (native Rust binary)
- **Binary Size (release, LTO + stripped)**: `~5–9 MB`

---

## 3. Goals, Non-Goals, and Anti-Goals

### Goals
- Single Rust binary (`agy-floating-hud` / `agy-floating-hud.exe`) implementing both the desktop Floating HUD (`run`, default) and lifecycle hook (`hook`), plus `status` and `--headless-dump` diagnostics.
- 100% file-format compatibility with `~/.gemini/antigravity/plugin_data/agy-floating-hud/` (`settings.json`, `hud_state.json`, `helper_status.json`, `nav_request.json`, `fast_bridge.json`, `bridge_status.json`) and Antigravity's read-only SQLite databases (`conversation_summaries.db`, `conversations/<id>.db`).
- 1:1 visual and behavioral parity for all 12 collapsed styles (`e05`, `island`, `e01`–`e10`, `capsule`), 3 expanded styles (`classic`, `aurora`, `frameless`), 5 color themes (`smoked`, `cosmos`, `bamboo`, `sapphire`, `pewter`), and 4 hover morph modes (`m1`–`m4`).
- First-class Windows + macOS + Linux (X11 primary, XWayland best-effort) desktop integration: always-on-top, non-activating first-click, click-through outside visible HUD bounds, Per-Monitor HiDPI, multi-monitor drag & clamping, native menus/tray, sound alerts.
- Automated GitHub Releases prebuilt binaries (`Windows x86_64`, `macOS arm64` + `x86_64`, `Linux x86_64`) with SHA256 verification and automatic local `cargo build --release` fallback in `install.ps1` and `install.sh`.

### Non-Goals
- Rewriting `sidecars/floating_hud/main.mjs` or `sidecars/floating_hud/web/index.html` into Rust: Antigravity's auxiliary pane / sidebar requires Node.js `sidecar_sdk`. We keep `main.mjs` as a thin bridge and fix its Windows supervision and polling churn.
- OS-level behind-window real-time Gaussian blur (`NSVisualEffectView` / Windows DWM Acrylic): DWM Acrylic blurs the full HWND rectangle and cannot cleanly clip to concave notches or separated frameless cards; macOS `NSVisualEffectView` was a primary GPU/WindowServer bottleneck.
- Native Linux Wayland (`wlr-layer-shell`) backend in v1 (deferred to a future iteration; GNOME Mutter does not implement `wlr-layer-shell`).

### Anti-Goals
- Introducing any WebView (`WebView2`/`WKWebView`/`WebKitGTK`) or 3D GPU stack (`wgpu`/DX12/Metal/Vulkan) that adds 80–180 MB RAM or driver/transparency instability.
- Retaining any unconditional idle timer or polling loop (no 25Hz mouse timer, no 500ms UI diff tick, no 3s unconditional status write, no 250ms sidecar file poll).
- Requiring Python, Swift, Node.js (for hooks), or GTK3 on end-user machines.
- Blocking or failing Antigravity's agent loop in `hook` (must always fail-open with exit code `0` and `{}` or `{"decision":"allow"}` for `Stop`).

---

## 4. Approaches Considered

| Approach | Summary | Est. RSS / Idle CPU | Tradeoffs | Verdict |
|---|---|---|---|---|
| **1. Pure Rust 2D Vector (`tiny-skia` + `cosmic-text`) + Thin Native Window Shells** | Shared Rust core & 2D vector canvas; thin Win32 / AppKit / X11 shells with native zero-polling click-through | **12–25 MB / ~0.0–0.2%** | Requires custom 2D HUD layout/hit-map and ~300–400 LOC per OS shell; layered translucent vector glass instead of OS live Gaussian blur | **Selected** |
| **2. Rust Core + `iced 0.14` (`tiny-skia` CPU backend only)** | Declarative Elm UI + `Canvas` beacons via `winit` + `softbuffer` | 25–45 MB / <0.5% | `winit`/`softbuffer` lacks native Windows `UpdateLayeredWindow` per-pixel alpha click-through, `WS_EX_NOACTIVATE`, and macOS `NSPanel` + notch metrics; forces fragile handle workarounds | Rejected |
| **3. Rust Core + System WebView (`Tauri v2` / `wry`)** | Rust state engine + HTML/CSS/SVG floating overlay | 80–180 MB / 0.5–1.5% | Violates low-memory goal (WebView2/WKWebView multi-process footprint); upstream `tao` lacks macOS `NSPanel` support; transparent click-through still requires coordinate tracking | Rejected |
| *(Dropped)* GPU frameworks (`egui`/`wgpu`, `gpui`) | Hardware-accelerated immediate/retained GPU UI | 100–140+ MB | Heavy GPU context memory, discrete GPU wakeups on MacBook, and Windows DX12/WGL transparency quirks | Dropped |

---

## 5. System Architecture & Workspace Structure

Cargo workspace at repository root (`Cargo.toml`):

```text
Cargo.toml                      # Workspace manifest (opt-level = "z" or 3, lto = true, strip = true)
crates/
  hud-core/                     # Platform-independent data models, SQLite/Protobuf engine, hook CLI logic, bridge, watcher
  hud-render/                   # Pure Rust tiny-skia + cosmic-text renderer, 12 beacons, 3 styles, 5 themes, springs, HitMap
  hud-platform/                 # Thin OS shells (windows.rs, macos.rs, linux.rs) behind PlatformHost trait
  agy-floating-hud/             # Single binary entrypoint (run, hook, status, --headless-dump)
sidecars/floating_hud/          # Cross-platform optimized Node sidecar_sdk controller + web/index.html
hooks.json                      # Direct native Rust hook invocation
install.sh                      # macOS & Linux installer (prebuilt download + SHA256 + cargo fallback + .app bundle)
install.ps1                     # Windows PowerShell installer (prebuilt download + SHA256 + cargo fallback + copy mode)
.github/workflows/ci.yml        # 3-OS build, clippy, fmt, unit & headless render tests
.github/workflows/release.yml   # Tagged 3-OS release packaging + SHA256SUMS.txt
```

### 5.1 `crates/hud-core` (Data & State Engine)

- **`model.rs`**:
  - Exact data model parity with `AgyFloatingHud.swift`: `SessionPhase` (8 variants), `TaskChecklistStats`, `SessionSnapshot` (including `lifecycle_stage()`, `estimated_progress(now)`, `primary_title()`, `primary_time_badge(now)`, `finished_turn_duration_text()`), `HudStyleMode` (`classic`, `aurora`, `frameless`), `HudCollapsedStyle` (`e05`, `island`, `e01`–`e10`, `capsule`), `HudHoverMorph` (`m1`–`m4`), `HudTheme` (`smoked`, `cosmos`, `bamboo`, `sapphire`, `pewter`), `HudSettings`, `FlashBanner`, `DisplayMetrics` (work area, full frame, scale factor, hardware notch metrics).
- **`paths.rs`**:
  - Resolves Antigravity data directory identically across platforms:
    1. `AGY_DESKTOP_DATA_DIR` env var if set;
    2. Else walk up `ANTIGRAVITY_EXECUTABLE_DATA_DIR` for `sidecar_data` parent if set;
    3. Else `<home>/.gemini/antigravity` (`%USERPROFILE%\.gemini\antigravity` on Windows via `dirs::home_dir()`).
  - Resolves `PLUGIN_DATA` env var if set, else `<app_data_dir>/plugin_data/agy-floating-hud`.
- **`proto.rs`**:
  - Zero-dependency read-only Protobuf wire decoder (varint, length-delimited bytes, UTF-8 string, Google Timestamp `(seconds, nanos)`), preserving exact field numbers used by `trajectory_metadata_blob`, `gen_metadata`, `steps.metadata`, and `steps.step_payload`.
- **`sqlite_engine.rs`**:
  - Uses `rusqlite` with `bundled` feature (static SQLite 3, zero system DLL/dylib dependency).
  - Opens read-only with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_URI | SQLITE_OPEN_NO_MUTEX`, `mode=ro` (fallback `mode=ro&immutable=1`), `busy_timeout(150ms)`, `PRAGMA query_only = ON`.
  - **Windows NTFS WAL safety**: NTFS frequently defers updating `.db-wal` `LastWriteTime` while Antigravity keeps the file open. Therefore the per-DB cache key combines `(db_mtime, db_size, wal_mtime, wal_size, wal_header_32bytes)` — reading the 32-byte WAL header (checkpoint sequence & salts) plus file lengths guarantees immediate change detection on Windows, macOS, and Linux without reopening unchanged DBs.
  - Full parity with Swift's inspection logic: `conversation_summaries.db` (top 60), `conversations/<id>.db` (up to 40 recent + prioritized IDs from hooks/summaries), chronological walk since `lastUserIdx` (capped at last 600 steps), server-restart housekeeping filter (`stopped due to server restart`), `taskContinuation` / `trigger` / `passive` system message classification, active step statuses `IN (1, 2, 8, 9)` with `IsDaemon` skip, subagent tree aggregation by `rootConversationId`, `annotations/<id>.pbtxt` fallback title, `evaluate_phase()`, `clearedCompletedBefore` / `dismissedSessions` filtering, and phase transition alerts (`completed`, `waiting`, `error`).
- **`checklist.rs`**:
  - Parses `task.md` (`- [x]`, `- [/]`, `- [ ]`) with `(mtime, size)` cache.
- **`hook.rs`**:
  - Complete Rust replacement for `hooks/hud_tracker.py` (`process_hook_payload`, 1 MiB stdin limit, `<USER_REQUEST>` / `<ADDITIONAL_METADATA>` stripping, tool summarization, `task.md` checklist parsing, `transcript_full.jsonl` unsolicited server-restart tail detector, `MAX_TRACKED_SESSIONS = 24`, atomic temp-file + rename write to `hud_state.json`).
  - Always fails open with exit code `0`: prints `{"decision":"allow"}` for `Stop`, `{}` for all other events.
- **`settings.rs`**:
  - Atomic JSON read/write with `pine -> bamboo` migration, clamping (`opacity` `0.20..1.00`, `hoverDelay` `0.05..1.20`, `maxSessionsShown` `1..8`), and platform-aware default when `collapsedStyle` is omitted in `settings.json`: `e05` on hardware-notch macOS, `island` on non-notch macOS / Windows / Linux.
- **`bridge.rs`**:
  - Sends `<1ms` loopback HTTP `POST http://127.0.0.1:<port>/jump` (using a minimal `std::net::TcpStream` HTTP/1.1 client with 450ms timeout — zero heavy HTTP crate!) while writing atomic `nav_request.json` on a background thread in parallel. Retries once if `fast_bridge.json` port rotated (`wsClients == 0 && waiters == 0`).
- **`watcher.rs`**:
  - Runs on a dedicated background worker thread; never blocks the UI loop.
  - Uses `notify` watching `plugin_data/agy-floating-hud/`, `conversations/`, and `conversation_summaries.db` (80ms event debounce).
  - Adaptive fallback heartbeat: `1.0s` while `active_count > 0`, `5.0s` when idle (`0` active sessions).
  - Caches `conversations/` directory listing; full directory scan only runs on directory-change events or every `15s`.
  - Emits `EngineUpdate` over a channel to wake the OS UI loop **only when state actually changed**.
  - Writes `helper_status.json` **only when the serialized session/settings payload changes** (plus a 30s heartbeat only while active).

### 5.2 `crates/hud-render` (2D Vector Engine, Animation & Hit-Testing)

- **Rendering Stack**: `tiny-skia` (premultiplied RGBA/BGRA CPU 2D vector rasterizer) + `cosmic-text` (`FontSystem` + `SwashCache` initialized once on startup, discovering system CJK + UI + monospace fonts: PingFang SC / SF Pro / Menlo on macOS; Microsoft YaHei UI / Segoe UI / Consolas on Windows; Noto Sans CJK / DejaVu Sans on Linux).
- **Theme & Material System (`palette.rs`)**:
  - Exact color definitions for all 5 themes (`smoked`, `cosmos`, `bamboo`, `sapphire`, `pewter` light theme) and all 8 `SessionPhase` accents & progress washes.
  - Translucent multi-layer vector glass: rounded rect / superellipse / meniscus fill with theme gradient, subtle top-edge specular inner rim, ambient top-left radial glow, hairline outer border gradient, and soft drop shadow — rendered identically on Windows, macOS, and Linux with zero GPU driver dependency.
- **Complete 12 Collapsed Styles (`beacons.rs`)**:
  - `e05`: Hardware-notch wings (`Left Active Ear` + `Notch Cutout Bridge` + `Right Done Ear`) using exact G1 quadratic-curve `NotchMeniscusShape`, or flush top-edge meniscus chin on non-notch / Windows / Linux displays.
  - `island`: Pure obsidian floating pill (`#05080D`) with breathing 4-point starburst, 3-bar animated equalizer when active, elapsed timer, and emerald done pill.
  - `e01`–`e04`, `e06`–`e10`, `capsule`: Full 1:1 layout, dimensions, glyphs, animations, and done-pop bounce matching `AgyFloatingHud.swift`.
- **Complete 3 Expanded Styles + Island Drawers (`expanded.rs`)**:
  - `classic` (`348px` frosted glass card, 5 themes), `aurora` (`S6` deep indigo with 2 drifting radial blobs animated ONLY when expanded & `active_count > 0`), `frameless` (`S10` `332px` detached floating header pill + independent floating session capsules + floating clear pill with transparent click-through air gaps between them), and OLED black `e05` (`424px`) / `island` (`348px`) drawers.
  - Full header icon buttons (Cycle Style, Cycle Theme Swatch, Cycle Collapsed Style, Pin Toggle, Hide HUD), flash banner (4.8s auto-dismiss), `SessionCardRow` (2-line active/error with `GlassProgressWash` + `StageMilestoneCapsules` / `待确认` / `跳转中…`, 1-line compact completed/canceled with per-row `×` dismiss), and conditional `清理已完成 (N)` pill.
- **Spring Physics & Event-Driven `FrameScheduler` (`springs.rs`)**:
  - Dual-axis harmonic spring (`width_progress`, `height_progress`) implementing all 4 hover morphs (`m1` corner-locked liquid morph, `m2` beacon stay + detached drawer 7px gap, `m3` 90ms+ intent guard unfold, `m4` optical depth focus), `0ms` hover-arming viscous peek, configurable dwell delay (`100ms / 180ms / 320ms / 500ms`), `220ms` exit grace, and `done_pop_scale` bounce.
  - `FrameScheduler::next_frame_deadline(...) -> Option<Instant>`:
    - Hidden (`!visible`) -> `None` (0 fps)
    - Spring/bounce in flight -> `60 fps` (snaps & stops when `|pos - target| < 0.001 && |vel| < 0.001`)
    - Expanded + `aurora` + `active_count > 0` -> `20 fps`
    - Visible animated indicator with `active_count > 0` -> `15 fps` (e.g., starburst pulse, equalizer, watch arc, droplet, comet, sonar); `1 fps` if only elapsed second text needs ticking
    - Idle (`0` active sessions, no spring, no flash banner) -> `None` (**0 fps**, main thread fully parked!)
- **Tight Surface & Analytical `HitMap` (`scene.rs`)**:
  - When collapsed (`width_progress == 0 && height_progress == 0`), expanded layout and paint are **completely skipped**.
  - Produces a tightly sized `Pixmap` for only the visible bounds (`active_rect`) plus an exact `HitMap` of interactive regions (`JumpSession(id)`, `DismissSession(id)`, `ClearCompleted`, `CycleStyle`, `CycleTheme`, `CycleCollapsed`, `TogglePin`, `HideHud`, `TapCollapsed`, `DragRegion`) and a headless PNG export function for CI snapshot tests.

### 5.3 `crates/hud-platform` (Thin Native OS Shells)

Each OS implements `PlatformHost` (~300–450 LOC) driving the shared `HudController` state machine:

#### Windows (`windows.rs` — `windows-sys`)
- **Binary Subsystem**: `#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]` — zero console window flash on GUI launch or hook invocation (redirected stdio pipes work normally for `hook`).
- **DPI & Monitors**: `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`; monitor list & work areas via `EnumDisplayMonitors` + `GetMonitorInfoW` + `GetDpiForMonitor`.
- **Window & Zero-Polling Click-Through**: `WS_POPUP`, `WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`. Presents premultiplied BGRA bitmap via `UpdateLayeredWindow(ULW_ALPHA)` sized and positioned atomically to the tight visible bounds in a single DWM commit (zero resize jitter). Pixels with `alpha == 0` are natively click-through at **0 Hz polling**!
- **No Focus Steal & Hover**: `WM_MOUSEACTIVATE` returns `MA_NOACTIVATE`; hover leave via `TrackMouseEvent(TME_LEAVE)` + `WM_MOUSELEAVE`; drag threshold `4.5px` with `SetCapture` + custom anchor persistence on `WM_LBUTTONUP`.
- **Context Menu & System Tray**: Native Win32 `CreatePopupMenu` / `TrackPopupMenuEx` on right-click + native Win32 `Shell_NotifyIconW` system tray icon sharing the exact same full settings menu (including Show/Hide so hidden HUDs can always be restored).
- **Focus Antigravity**: `EnumWindows` + `QueryFullProcessImageNameW` matching executable basename `antigravity.exe` (case-insensitive) first; explicitly ignores browsers/terminals (`chrome.exe`, `msedge.exe`, `firefox.exe`, `brave.exe`, `windowsterminal.exe`, `code.exe`, `cmd.exe`, `powershell.exe`, `pwsh.exe`). Restores if minimized (`SW_RESTORE`) and brings to front cleanly (`AttachThreadInput` + `SetForegroundWindow`). Focus-only if running.
- **Audio & Singleton**: `PlaySoundW` (`SND_ALIAS | SND_ASYNC`: `SystemAsterisk` / `SystemNotification` / `SystemExclamation`); single-instance via `CreateMutexW("Local\\AgyFloatingHudSingleton")`.

#### macOS (`macos.rs` — `objc2`, `objc2-app-kit`, `objc2-foundation`, `objc2-quartz-core`)
- **Accessory Panel**: `NSApp.setActivationPolicy(Accessory)`. Custom `NSPanel` subclass (`define_class!`) with `Borderless | NonactivatingPanel`, `isFloatingPanel = true`, `hidesOnDeactivate = false`, `canBecomeKey = false`, `canBecomeMain = false`, unconstrained `constrainFrameRect` (for notch framing), `collectionBehavior = CanJoinAllSpaces | FullScreenAuxiliary | Stationary`, `level = StatusWindow` (`CGWindowLevelForKey(StatusWindow) + 1` in `e05` notch mode).
- **Hardware Notch & Magnetic Snap**: Reads `NSScreen.safeAreaInsets.top` and `auxiliaryTopLeftArea` / `auxiliaryTopRightArea` for exact notch width/height/center; dragging `e05` away detaches into `island`, dragging back near the notch snaps into `e05`.
- **Tight `CALayer` Presentation**: Transparent `500×600` panel holds a tightly positioned child `CALayer` whose `contents` receives a `CGImage` created from the tight `tiny-skia` RGBA `Pixmap` (zero `setFrame` resize jitter during morphs, minimal WindowServer pixel upload, zero `NSVisualEffectView` / `NSHostingView`).
- **Zero 25Hz Polling**: Event-only `NSEvent::addGlobalMonitorForEventsMatchingMask` (`MouseMoved | LeftMouseDragged | LeftMouseDown | LeftMouseUp`) + local monitor + `NSTrackingArea` (`ActiveAlways | MouseEnteredAndExited | MouseMoved`) toggle `panel.ignoresMouseEvents` and forward hover/click/drag only when the mouse actually moves/clicks (0 wakeups when stationary). Custom `NSView` returns `YES` from `acceptsFirstMouse:`.
- **Menu, Audio, Focus & Singleton**: Native AppKit `NSMenu` on right-click (no `NSStatusItem` menu bar icon, preserving notched MacBook menu bar space and matching current Swift UX); `NSSound(named:)` (`Glass` / `Tink` / `Basso`); `NSRunningApplication` activation by bundle ID (`com.google.antigravity`, `com.google.antigravity.desktop`) or localized name with `/Applications/Antigravity.app` fallback; POSIX `flock` on `plugin_data/agy-floating-hud/hud.lock`.

#### Linux (`linux.rs` — `x11rb` + `ksni`, Zero GTK)
- **X11 Primary (+ XWayland Best-Effort)**: Connects via `x11rb`; selects 32-bit ARGB TrueColor visual; sets `_NET_WM_WINDOW_TYPE_UTILITY`, `_NET_WM_STATE_ABOVE`, `_NET_WM_STATE_STICKY`, `_NET_WM_STATE_SKIP_TASKBAR`, `_NET_WM_STATE_SKIP_PAGER`. Presents premultiplied BGRA pixels via `PutImage` on tight bounds.
- **Zero-Polling Click-Through**: Updates X11 `SHAPE` extension (`ShapeInput` bounding rectangle matching `active_rect`) whenever bounds change; outside pixels pass through natively. Hover/click/drag handled via `EnterNotify` / `LeaveNotify` / `MotionNotify` / `ButtonPress` / `ButtonRelease`.
- **Monitors & Focus**: RandR `get_monitors` (`_NET_WORKAREA` fallback). Focuses Antigravity via EWMH `_NET_ACTIVE_WINDOW` matching `WM_CLASS` containing `antigravity` (case-insensitive, never generic browser classes). Focus-only if running.
- **Tray, Menu & Audio (Zero GTK)**: Pure Rust D-Bus `ksni` system tray with the full nested settings menu (Show/Hide, Pin, Sound, Auto-Dim, Styles, Themes, Collapsed Styles, Morph/Delay, Positions, Opacity, Clear, Focus, Quit). Right-clicking the HUD toggles pinned expanded mode for quick access alongside the tray and Antigravity sidecar. Audio uses non-blocking `pw-play`/`paplay` if present, silent no-op otherwise.
- **Pure Wayland Graceful Handling**: If `DISPLAY` is unavailable (pure Wayland without XWayland), prints a clear diagnostic message and exits cleanly without crashing.
- **Singleton**: POSIX `flock` on `plugin_data/agy-floating-hud/hud.lock`.

---

## 6. Hooks & Sidecar Integration

### 6.1 Direct Native Rust Hooks (`hooks.json`)
Per Antigravity's hook runner contract (`sh -c` on Unix, `cmd /c` on Windows, CWD = plugin root, `PLUGIN_ROOT` and `PLUGIN_DATA` injected):
- **Tracked `hooks.json` (macOS & Linux direct / `--link` mode)**: invokes `"./bin/agy-floating-hud hook"` directly (~2–3ms, zero Python, zero Node).
- **Windows installed `hooks.json` (`install.ps1`, default `-Copy` mode)**: patches the installed `%USERPROFILE%\.gemini\config\plugins\agy-floating-hud\hooks.json` command to `"bin\\agy-floating-hud.exe hook"` (direct Win32 executable via `cmd /c`, ~2–3ms, zero Python, zero Node, zero console flash thanks to `windows_subsystem = "windows"`).
- Legacy `hooks/hud_tracker.py` and `macos/AgyFloatingHud.swift` are retired once Rust parity and all tests pass.

### 6.2 Cross-Platform Sidecar (`sidecars/floating_hud/main.mjs`)
- Preserves all HTTP routes (`/`, `/bridge`, `/api/state`, `/api/wait-nav`, `/api/ack-nav`, `/api/settings`, `/api/helper`, `/api/clear-completed`, `/api/dismiss-session`) and the `<1ms` loopback WebSocket bridge identically for `web/index.html`.
- **Cross-platform helper supervision**:
  - Windows: resolves `bin/agy-floating-hud.exe`, launches with `{ detached: true, stdio: 'ignore', windowsHide: true }`, stops cleanly via `process.kill(pid)` / `taskkill /PID <pid> /T /F`.
  - macOS: launches `macos/AgyFloatingHud.app` via `/usr/bin/open -g -a` (fallback `bin/agy-floating-hud`).
  - Linux: launches `bin/agy-floating-hud` detached.
- **Resource cleanup**:
  - Removes unconditional `setInterval(checkNavFileAndWake, 250)` — uses `fs.watch` plus a slow `2000ms` fallback only while `wsClients.size > 0 || navWaiters.size > 0`.
  - Removes unconditional `setInterval(writeBridgeStatus, 5000)` — writes `bridge_status.json` only when bridge state actually changes.
- Updates `plugin.json`, `sidecar.json`, `skills/floating-hud/SKILL.md`, and `README.md` to reflect Windows, macOS, and Linux support.

---

## 7. Packaging, Installers & CI/CD

### 7.1 GitHub Actions CI & Releases
- **`.github/workflows/ci.yml`** (on push & PR):
  - Matrix: `ubuntu-latest`, `macos-latest`, `windows-latest`.
  - Steps: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release`, headless render smoke test (`agy-floating-hud --headless-dump`), and `node --check sidecars/floating_hud/main.mjs`.
- **`.github/workflows/release.yml`** (on `v*` tags & `workflow_dispatch`):
  - Builds release artifacts:
    - `agy-floating-hud-x86_64-pc-windows-msvc.zip` (`windows-latest`)
    - `agy-floating-hud-aarch64-apple-darwin.tar.gz` (`macos-14` / Apple Silicon)
    - `agy-floating-hud-x86_64-apple-darwin.tar.gz` (`macos-15-intel` or cross-target `x86_64-apple-darwin`)
    - `agy-floating-hud-x86_64-unknown-linux-gnu.tar.gz` (`ubuntu-22.04` for broad glibc compatibility)
  - Generates `SHA256SUMS.txt` and publishes all assets to the GitHub Release.

### 7.2 Install Scripts
- **`install.sh` (macOS & Linux)**:
  - Options: `--link` (default), `--copy`, `--rebuild` (force local Cargo build), `--source` (skip prebuilt download), `--no-launch`, `--uninstall`.
  - Resolution order: existing up-to-date `bin/agy-floating-hud` -> download matching GitHub Release tarball + verify `SHA256SUMS.txt` -> fallback to `cargo build --release`.
  - On macOS: packages `macos/AgyFloatingHud.app` wrapping `bin/agy-floating-hud` with `Info.plist` (`LSUIElement=true`, `NSHighResolutionCapable=true`, `LSMinimumSystemVersion=13.0`), strips quarantine (`xattr -dr com.apple.quarantine`), and ad-hoc signs (`codesign --force --deep --sign -`).
  - Links/copies to `~/.gemini/config/plugins/agy-floating-hud`, restarts sidecar/HUD cleanly, and launches HUD.
- **`install.ps1` (Windows PowerShell)**:
  - Options: `-Copy` (default on Windows so symlinks/Admin aren't required and `hooks.json` is cleanly tailored), `-Link` (directory junction), `-Rebuild`, `-Source`, `-NoLaunch`, `-Uninstall`.
  - Resolution order: existing up-to-date `bin\agy-floating-hud.exe` -> download `agy-floating-hud-x86_64-pc-windows-msvc.zip` + verify SHA256 -> fallback to `cargo build --release`.
  - Copies plugin to `%USERPROFILE%\.gemini\config\plugins\agy-floating-hud`, rewrites installed `hooks.json` command to `"bin\\agy-floating-hud.exe hook"`, stops prior `agy-floating-hud.exe`, and starts it cleanly in background (zero console window).

---

## 8. Verification Plan

1. **`hud-core` unit & integration tests (`cargo test -p hud-core`)**:
   - Protobuf wire reader tests (varints, nested bytes, UTF-8 strings, timestamps).
   - SQLite read-only engine tests using synthetic WAL databases: active steps (`status IN (1,2,8,9)`), `IsDaemon` skip, subagent aggregation, server-restart housekeeping filter, `conversation_summaries.db` idle override, WAL header/size change detection (verifying updates detected even when file mtime is unchanged!).
   - `task.md` checklist parsing & caching tests.
   - Hook lifecycle tests porting all cases from `tests/test_tracker.py` (`PreInvocation`, `PostToolUse`, `Stop` completed/error/canceled, unsolicited server-restart ignore, genuine new prompt resume) + CLI stdin/stdout end-to-end test verifying `{}` and `{"decision":"allow"}` fail-open output.
   - Settings validation, migration (`pine -> bamboo`), OS default `collapsedStyle`, and loopback `/jump` HTTP push tests against a local mock TCP server.
2. **`hud-render` tests (`cargo test -p hud-render`)**:
   - Spring physics convergence tests for `m1`–`m4` & `FrameScheduler` asserting `None` (0 fps) when idle and after springs settle.
   - Analytical `HitMap` tests verifying collapsed, expanded, notch, and frameless card/button/dismiss hit rects.
   - Headless PNG render tests across all 12 collapsed beacons × 3 expanded styles × 5 themes (including CJK text), asserting valid premultiplied alpha output and non-empty tight `active_rect`.
3. **Sidecar & Cross-Platform CI Verification**:
   - `node --check sidecars/floating_hud/main.mjs` and automated test of sidecar helper binary path resolution across `win32`/`darwin`/`linux`.
   - 3-OS GitHub Actions CI matrix verifying compilation, `clippy -D warnings`, unit tests, and headless render binary execution on `ubuntu-latest`, `macos-latest`, and `windows-latest`.

---

## 9. Decisions Made by Designer (For User Review)

These calls were settled during design and builder review; please flag any you want changed:
1. **Direct native Rust hooks (zero Python & zero Node)**: Tracked `hooks.json` invokes `./bin/agy-floating-hud hook` on macOS/Linux, and `install.ps1` (defaulting to `-Copy` on Windows) writes `bin\agy-floating-hud.exe hook` into the installed Windows `hooks.json`.
2. **Zero-GTK Linux menu strategy**: Avoid `muda`/GTK on Linux to keep memory in the 12–25 MB range and eliminate `libgtk-3-dev` dependencies. Windows uses native Win32 `CreatePopupMenu`/`TrackPopupMenuEx` + `Shell_NotifyIconW`; macOS uses native AppKit `NSMenu`; Linux uses pure Rust D-Bus `ksni` system tray menu + expanded HUD controls + sidecar Control Center.
3. **macOS menu bar icon omitted**: Keep macOS without an `NSStatusItem` (matching the current Swift version so MacBook notch menu bars stay uncluttered; settings remain accessible via right-click menu and Antigravity sidecar). Windows and Linux enable a native system tray icon so a hidden HUD can always be restored.
4. **Antigravity Desktop window focus matching**: Match exact process executable `antigravity.exe` on Windows and `WM_CLASS` containing `antigravity` on Linux (explicitly excluding browsers/terminals to avoid hijacking focus to browser tabs); focus-only if already running on Windows/Linux while keeping `/Applications/Antigravity.app` launch fallback on macOS.
5. **Multi-layer translucent vector glass**: Render frosted translucent glass in `tiny-skia` rather than OS real-time Gaussian blur (`NSVisualEffectView`/DWM Acrylic) to eliminate GPU/WindowServer overhead and support crisp concave notches and separated frameless cards identically across all OSes.
6. **Retire legacy files cleanly**: Remove `macos/AgyFloatingHud.swift` and `hooks/hud_tracker.py` (porting all tests from `tests/test_tracker.py` into `hud-core`) once the Rust implementation passes full verification.

---

## 10. Left to Builder

- Exact minor crate version selections on crates.io (e.g., latest compatible `rusqlite`, `tiny-skia`, `cosmic-text`, `notify`, `windows-sys`, `objc2*`, `x11rb`, `ksni`, `serde`, `serde_json`, `dirs`).
- Internal helper module decomposition inside each crate.
- Fine pixel spacing/kerning polish inside the 12 beacons while preserving `macos/AgyFloatingHud.swift`'s proportions, colors, and visual semantics.
- Exact Linux system sound fallback file lookup order for `pw-play`/`paplay`.
