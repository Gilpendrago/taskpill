# Taskpill

A lightweight, Dynamic Island-inspired desktop hub, transparent Windows 11 taskbar engine, and zero-UAC in-game performance HUD built in **Rust**, **Slint**, and native **Win32 / DXGI** APIs.

> **Zero game DLL injection · Zero UAC prompts · On-demand windows (low idle RAM)**

## Features

### 6-Tab Floating Hub
* **Home:** 2-dot vertical snap pager switching cleanly between **Now Playing** (Windows GSMTC live media controls, album art wash, scrub bar) and a **2×2 Widgets Bento** (Date, live Weather via Open-Meteo, Windows Notifications, Mini Stats).
* **Control Center:** Hardware Brightness & Volume sliders, split **Wi-Fi** and **Bluetooth** drawers, Night Light, Mute, Mic toggle, and Task Manager shortcut.
* **Tools:** Screen Record (`Win+Shift+R`), quick **Game HUD** switch, compact **Focus Timer**, native **Keep Awake** (`SetThreadExecutionState`), and 7 visual themes including live **Liquid Glass**.
* **Stats:** 2×2 real-time telemetry grid for **CPU** (`%` + `GHz`), **Memory**, **GPU** (`%`, temperature, VRAM via `nvml.dll` when available), and **Network + Disk (`C:`)**.
* **Shelf & QR Phone Share:** Drag-and-drop file shelf paired with a local Wi-Fi QR transfer server protected by a per-session 16-character `BCryptGenRandom` token, path-traversal checks, and 256 KB disk-streamed transfers up to **10 GB**.
* **Clipboard:** Event-driven clipboard history (`WM_CLIPBOARDUPDATE`) for text and images with one-click paste.

### Transparent Windows 11 Taskbar
* Built-in one-click **Clear**, **Blur**, and **Acrylic** Windows 11 taskbar styling powered by a lightweight companion XAML Diagnostics TAP library (`taskpill_tb_tap.dll`).
* Includes **Auto-Hide Taskbar When Maximized**, **Classic Windows 11 Context Menu** toggle, and automatic taskbar restoration on quit or crash.

### Anti-Cheat-Safe In-Game HUD & Global Hotkeys
* **Zero-UAC Live FPS:** Measures display-delivered FPS and frametime via standard-user **DXGI Desktop Duplication** (`IDXGIOutputDuplication`) with zero pixel copies, zero game process injection, and zero Administrator prompts.
* **Click-Through Overlay:** Hardware-layered (`WS_EX_LAYERED | WS_EX_TRANSPARENT`) corner HUD supporting **Compact Stack** and **Horizontal Bar** layouts, 8 HUD themes (including **Light**), 7 text colors, opacity control, and per-game PID dismissal memory for **Auto-Show HUD in Fullscreen**.
* **Custom Global Hotkeys:** Passive Win32 `RegisterHotKey` support (no global keyboard hooks) with a click-to-record picker in Settings to pull the interactive hub over fullscreen/borderless games or toggle the Performance HUD.

### Extra Quality-of-Life Details
* **Mouse Wheel on Closed Pill:** Hover the collapsed pill and scroll to adjust Volume or Brightness with an instant HUD bar.
* **On-Demand Windows:** `Settings` and `Performance HUD` windows are created lazily and destroyed when closed so idle memory stays minimal.

## Installation (Windows 10 / 11 x64)

1. Download **`Taskpill-v1.0.0-win64.zip`** from the [Releases](https://github.com/Gilpendrago/taskpill/releases) page.
2. Extract the archive to a permanent folder (for example, `%LOCALAPPDATA%\Taskpill\`).
   * Keep **`taskpill.exe`** and **`taskpill_tb_tap.dll`** in the **same folder** so Transparent Taskbar mode works.
3. Run **`taskpill.exe`**.

> **Windows SmartScreen Notice:** Because Taskpill is an indie open-source project without a paid code-signing certificate, Windows SmartScreen may show *"Windows protected your PC"* on first launch. You can verify your download against the **SHA-256 checksums** published on each Release, click **More info → Run anyway**, or build directly from source below.

## Building from Source

### Prerequisites
* Windows 10/11 (64-bit)
* [Rust toolchain](https://rustup.rs/) (MSVC target) + Visual Studio C++ Build Tools

### Compile Workspace
```powershell
git clone [https://github.com/Gilpendrago/taskpill.git](https://github.com/Gilpendrago/taskpill.git)
cd taskpill
cargo build --release --workspace
```

Both binaries will be generated in `target\release\`:
* `target\release\taskpill.exe`
* `target\release\taskpill_tb_tap.dll`

Run the workspace test suite:
```powershell
cargo test --workspace
```

## Architecture Overview

| Component | Implementation |
| :--- | :--- |
| **UI Layer** | [Slint](https://slint.dev/) (`femtovg` renderer) across `app-window.slint`, `settings-window.slint`, and `game-hud.slint` |
| **Windowing & Input** | Native Win32 (`CreateRoundRectRgn`, `DwmExtendFrameIntoClientArea`, `WS_EX_LAYERED \| WS_EX_TRANSPARENT`, `RegisterHotKey`) |
| **FPS Telemetry** | Standard-user `IDXGIOutputDuplication` metadata frame timing (`src/fps.rs`) |
| **Taskbar Styler** | Companion COM XAML Diagnostics TAP crate (`crates/tb-tap` → `taskpill_tb_tap.dll`) |
| **LAN Share** | Local `TcpListener` with `BCryptGenRandom` session tokens & 256 KB disk-streamed I/O (`src/share.rs`) |

## Credits & License

* Licensed under the **GNU General Public License v3.0** — see [LICENSE](LICENSE) for details.
* Built with **Rust** and **Slint**.
* Weather data provided by [Open-Meteo.com](https://open-meteo.com/) (CC BY 4.0).