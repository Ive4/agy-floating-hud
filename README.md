# AGY Floating HUD — Antigravity 2.0 跨平台桌面灵动岛与多形态进度悬浮窗

[![Mentioned in Awesome Antigravity Plugins](https://img.shields.io/badge/Awesome-Antigravity%20Plugins-6366f1?logo=google&logoColor=white)](https://github.com/biTQ-m/awesome-antigravity-plugins) [![Plugin Directory](https://img.shields.io/badge/Directory-bitq--m.github.io-0ea5e9)](https://bitq-m.github.io/awesome-antigravity-plugins/zh/)

专为 **Antigravity 2.0 Desktop（Windows · macOS · Linux）** 打造的纯 Rust 原生跨平台置顶多会话实时进度与完成提醒插件。即使你切到浏览器、终端、IDE 或全屏应用，也能通过屏幕顶部的**原生刘海灵动岛**或屏幕角落的**双态微缩信标**一瞥掌握所有并发 Agent 会话的实时动态，单次点击 `<5ms` 精准跳回目标会话。

![AGY Floating HUD — 原生 MacBook 刘海灵动岛与悬停展开预览](docs/assets/hero-dynamic-island.png)

---

## 跨平台原生 Rust 架构与资源优化

核心渲染、SQLite/Protobuf 状态引擎、Hook 追踪器与 OS 窗口壳全部采用 **纯 Rust** 重构（零 Python、零 Swift、零 WebView、零 GPU 上下文、Linux 零 GTK），彻底消除高频空转与高内存占用：

| 指标 | 实测 / 设计目标 | 核心架构实现 |
|---|---|---|
| **空闲 CPU（0 活跃会话）** | `~0.0–0.2%` | **0 fps 空闲调度** + **0 Hz 鼠标轮询**：弹簧归位与空闲时主线程彻底休眠；收起态跳过展开树排版与绘制 |
| **常驻内存（RSS）** | `~12–25 MB` | 纯 CPU 2D 矢量渲染（`tiny-skia` + `cosmic-text`），无 WebView / `wgpu` / GTK 堆内存，零独显唤醒 |
| **Hook 冷启动延迟** | `< 5 ms` | 单个原生 Rust 二进制直调 `./bin/agy-floating-hud hook`（Windows `bin\agy-floating-hud.exe hook`），零解释器开销且始终 fail-open |
| **磁盘写入开销** | 仅变更时落盘 | `notify` 80ms 防抖 + 自适应兜底（活跃 1s / 空闲 5s）+ Windows NTFS WAL 32B 头校验；`helper_status.json` 与 `bridge_status.json` 均为变更驱动写入 |
| **三端原生桌面集成** | Win / macOS / Linux | **Windows**：Per-Monitor V2 HiDPI、`UpdateLayeredWindow` Alpha 点击穿透、`WS_EX_NOACTIVATE`、Win32 右键菜单与系统托盘、无黑框<br>**macOS**：非激活 `NSPanel`、硬件刘海 `safeAreaInsets` 磁吸、紧凑 `CALayer`（零 `NSVisualEffectView`）、右键 `NSMenu`<br>**Linux (X11/XWayland)**：`x11rb` 32-bit ARGB + `SHAPE` 点击穿透 + 纯 Rust D-Bus `ksni` 系统托盘 |

---

## 视觉总览与核心特性

### 1. 双灵动岛自适应方案（MacBook 刘海屏 + Windows / Linux / 外接显示器全覆盖）
自动识别硬件刘海几何边界与多显示器工作区，在内置刘海屏与无刘海桌面（Windows、Linux、外接 4K 显示器）上呈现最佳原生形态：

![双灵动岛自适应方案：MacBook 刘海原生融黑 vs 外接显示器悬浮胶囊](docs/assets/floating-island-vs-notch.png)

- **`灵动岛 · 刘海原生融黑` (`e05`，macOS 默认)**：通过 G1 连续弯月面负圆角与对称外扩同心黑框包覆物理刘海（无刘海屏自动切换为贴顶弯月下巴）——左耳展示 `✦ 进行中数`，右耳展示 `✓ 已完成数`，壳体以外区域 100% 鼠标穿透；鼠标移入先触发 `0ms` 液态微张蓄力，驻留满 `180ms` 无缝衔接展开为纯黑 OLED 灵动岛面板；按住往下或往外接显示器一拽即可自动摘下化为悬浮胶囊，拖回刘海附近松手自动磁吸归位。
- **`灵动岛 · 悬浮黑曜胶囊` (`island`，Windows / Linux 默认)**：复刻 iPhone 16 Pro 灵动岛负空间美学，纯黑胶囊轻悬于桌面，内置呼吸四芒星、3 柱动态律动声波、实时耗时与翡翠完成胶囊，支持跨多显示器任意位置拖拽与刘海磁吸停靠。

---

### 2. 12 款可自由切换的「进行中 × 已完成」双态收起形态
针对多 Agent 并发场景同时呈现 **「进行中 (`✦`) × 已完成 (`✓`)」** 双通道信息，高密度矢量磨砂基底彻底杜绝底层标签文字透底重影，后台任务完成瞬间自动触发翡翠微光回弹反馈（全部 12 款形态在 Windows / macOS / Linux 全平台一致可用）：

![12 款双态收起形态矩阵](docs/assets/collapsed-12-beacons.png)

- **微缩器物与仪表信标 (`E01` – `E10`)**：
  - `E01 磁吸双子微舱` (`e01`) · `E02 双环复杂方表` (`e02`) · `E03 双腔沙漏晶塔` (`e03`)
  - `E04 动静双轨星系` (`e04`) · `E06 多槽微刀片架` (`e06`，1 根光纤灯条对应 1 个真实会话) · `E07 双键客制键盘` (`e07`)
  - `E08 内扫外锚声呐` (`e08`) · `E09 无框悬浮珠簇` (`e09`) · `E10 双色天平光尺` (`e10`) · `经典双行宽胶囊` (`capsule`)

---

### 3. 单壳体液态变形与可调防误触预热引擎 (`M1` – `M4`)
采用紧凑可见边界像素级热区穿透（零窗口缩放抖动、零 UI 树销毁重建）与双轴简谐弹簧速度无缝交接（`100ms / 180ms / 320ms / 500ms` 四档预热驻留可调 + `220ms` 移出宽限期），锁死锚点绝对像素顶点，弹簧静止即刻自动回到 `0 fps`：

![4 套零跳变 Hover 展开物理引擎图解](docs/assets/hover-anti-jump-physics.png)

- **`M1 锚点液态撑开` (`m1`，默认)**：锁死角落顶点，沿阻尼弹簧如水滴般无缝放大展开。
- **`M2 信标驻留·抽屉浮现` (`m2`)**：收起信标原地纹丝不动，完整会话面板作为独立抽屉从正下方 `7px` 处顺滑垂落。
- **`M3 90ms防误触·灵动展开` (`m3`)**：内置 `90ms+` 悬停驻留判定，过滤鼠标快速划过标签栏时的无意擦碰。
- **`M4 光学景深聚焦` (`m4`)**：原位柔焦退入景深与清晰对焦切换，零位移感。

---

### 4. 3 大展开主题风格 × 5 款液态玻璃色彩基底

![3 大展开主题风格对比](docs/assets/expanded-3-styles-5-themes.png)

![5 款液态玻璃色彩基底全尺寸对比（含浅色 M10 蚀刻雾银）](docs/assets/five-color-themes-gallery.png)

- **3 种主题风格 (`styleMode`)**：
  - **`经典光学毛玻璃` (`classic`)**：多层高对比折射矢量毛玻璃卡片，支持切换全部 5 款色板。
  - **`S6 流体极光呼吸` (`aurora`)**：磨砂玻璃底层内嵌深海蓝与极光翠绿双色光团，仅在展开且有活跃任务时柔和游走，空闲或收起态自动静止 `0 fps` 省电。
  - **`S10 去外框悬浮堆叠` (`frameless`)**：拆除最外层大矩形底板，每条会话作为独立毛玻璃胶囊直接漂浮于桌面之上，间隙完全镂空且原生点击穿透。
- **5 款精调色彩基底 (`theme`)**：
  - `3D 液态烟晶` (`smoked`) · `M2 深空星云` (`cosmos`) · `M8 岚山竹影` (`bamboo`) · `T2 午夜蓝宝石` (`sapphire`) · `M10 蚀刻雾银` (`pewter`，低眩光浅色磨砂基底)。

---

### 5. 会话全生命周期 5 态卡片解剖 & 跨全屏空间置顶调控

![会话全生命周期 5 态视觉语义解剖](docs/assets/session-lifecycle-states.png)

![全桌面空间置顶停靠预设与原生快捷菜单](docs/assets/real-world-desktop-positions.png)

---

### 6. Antigravity 右侧可视化控制中心 & 毫秒级双引擎架构

![Antigravity 右侧 Floating HUD 可视化控制中心](docs/assets/sidecar-control-center.png)

![毫秒级只读状态引擎与 <5ms 双向跳转架构图](docs/assets/architecture-pipeline.png)

- **SQLite WAL 实时只读引擎 (`conversations/<id>.db`)**：静态链接 `rusqlite`（零系统 DLL/dylib 依赖），以 `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON` 直接读取 Antigravity 实时会话库与子代理树（结合 `mtime + size + 32B WAL header` 缓存键确保 Windows NTFS 下即时感知），避免 `transcript.jsonl` 跨轮次延迟。
- **点击卡片 `<5ms` 精准跳转**：结合各平台无焦点抢占首次点击与 `127.0.0.1` 极速直推 WebSocket + `sidecar_sdk` (`window.sidecar.ui.toggleConversation`) 桥接，点击任意会话卡片立即激活 Antigravity 并切到对应会话标签页。
- **多端实时联动调控**：支持在 **桌面悬浮窗顶栏图标按钮**、**原生右键菜单 / 系统托盘（Windows & Linux）** 与 **Antigravity 右侧 `Floating HUD` 控制面板** 实时同步切换全部外观、形态、动效、不透明度与提示音设置。

---

## 快速安装与启动

安装脚本会自动按顺序解析原生二进制：**已有最新 `bin/agy-floating-hud(.exe)` → 自动下载匹配平台的 GitHub Release 预编译包并校验 `SHA256SUMS.txt` → 自动回退本地 `cargo build --release`**。

### Windows (PowerShell 5.1 / 7+)

```powershell
git clone https://github.com/Ive4/agy-floating-hud.git
cd agy-floating-hud
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

常用参数：
- `.\install.ps1`（默认 `-Copy`）：复制到 `%USERPROFILE%\.gemini\config\plugins\agy-floating-hud`，自动将已安装的 `hooks.json` 适配为 `"bin\\agy-floating-hud.exe hook"` 并以静默无黑框方式后台启动
- `.\install.ps1 -Rebuild`：跳过预编译下载，强制执行本地 `cargo build --release`
- `.\install.ps1 -Source`：跳过预编译下载（优先复用本地最新二进制，否则本地源码编译）
- `.\install.ps1 -Link`：以目录联接（Junction）模式安装（无需管理员权限）
- `.\install.ps1 -NoLaunch`：仅安装，不立即启动悬浮窗
- `.\install.ps1 -Uninstall`：停止 `agy-floating-hud.exe` 并移除插件目录

### macOS & Linux

```bash
git clone https://github.com/Ive4/agy-floating-hud.git
cd agy-floating-hud
chmod +x ./install.sh
./install.sh
```

常用参数：
- `./install.sh`（默认 `--link`）：软链接安装到 `~/.gemini/config/plugins/agy-floating-hud`；macOS 自动封装并签名 `macos/AgyFloatingHud.app`（`LSUIElement=true`、清除 quarantine）
- `./install.sh --copy`：复制模式安装（自动排除 `target/` 与 `.git/`）
- `./install.sh --rebuild`：跳过预编译下载，强制本地 `cargo build --release`
- `./install.sh --source`：跳过预编译下载（复用本地最新二进制或源码编译）
- `./install.sh --no-launch`：仅安装，不立即启动悬浮窗
- `./install.sh --uninstall`：停止悬浮窗进程并移除插件链接/目录

---

## 开发测试与无头渲染检查

```bash
# Rust 工作区格式、Lint 与全量单元测试（hud-core / hud-render / hud-platform / CLI）
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Sidecar 跨平台调度与资源优化单元测试
node --check sidecars/floating_hud/main.mjs
node --test sidecars/floating_hud/test_main.mjs

# 导出全部 12 种收起形态 × 3 种展开风格 × 5 款主题的 2x 无头 PNG 渲染预览
cargo run --release -- --headless-dump
```
