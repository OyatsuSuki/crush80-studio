# Crush 80 Studio — Linux Full Desktop Port Design

**Date:** 2026-11-28  
**Target Platform:** Linux x86_64 (Primary verification: CachyOS / Arch Linux + KDE Plasma 6 Wayland; compatible with X11 & mainstream Wayland desktops)  
**Repository:** `Crush80Driver` (`crush80-studio-rs`)

---

## 1. Intent & Goals

Bring the full **Crush 80 Studio** native Rust desktop experience from Windows to Linux inside the **same single Rust crate**, without regressing any existing Windows functionality or tests.

### Goals
- **100% Hardware Feature Parity**: Keymap (4 layers, Pro RGB & Lite Non-RGB auto-detection), Main RGB & Logo/Side lighting, Ember hardware controls (low latency, Win lock, OS mode, tapping term, side/logo speed, true battery), 16-slot hardware macros, Profiles (JSON import/export), Key Tester & chatter diagnostics, and **Wired USB OTA firmware flashing** (`VID 0x320F, PID 0x5055`) with full SHA-256 / CRC / Lite anti-brick protection.
- **Full Desktop Integration**:
  - Native **KDE Plasma / Freedesktop StatusNotifierItem** system tray (battery tooltip, Show Window, OTA-safe Quit, minimize-to-tray).
  - **Auto-Switch** foreground window detection: event-driven **KDE Plasma 6 Wayland** support via KWin Scripting D-Bus, plus **X11** (`xprop` / `_NET_ACTIVE_WINDOW` -> `/proc/<pid>/comm`) and **Hyprland/Sway** fallbacks.
  - **XDG standards**: config/profiles in `$XDG_CONFIG_HOME/Crush80Studio` (with portable `./studio` / `./portable.txt` override), autostart in `~/.config/autostart/crush80-studio.desktop`, single-instance lock + window activation in `$XDG_RUNTIME_DIR`.
  - Native Linux file dialogs (`kdialog` -> `zenity`), BlueZ / UPower Bluetooth battery reporting, automatic system CJK font discovery (`NotoSansCJK`, `WenQuanYi`).
  - One-command Linux installer (`linux/install.sh`) installing binary, `.desktop` entry, hicolor icon, and `udev` rule (`linux/99-crush80.rules` with `TAG+="uaccess"` for `320f:5055` and `320f:5088`).
- **Dual-OS CI & Release**: GitHub Actions runs `cargo test --locked` and `cargo clippy --locked --all-targets -- -D warnings` on both `windows-latest` and `ubuntu-latest`, publishing both Windows `.exe` and Linux `.tar.gz` artifacts with `SHA256SUMS.txt`.

### Non-Goals & Anti-Goals
- **Non-Goal**: Running as `root` or requiring `sudo` at runtime (solved cleanly via `udev` `uaccess` rules).
- **Non-Goal**: Maintaining a separate Linux fork or rewriting UI in GTK/Qt.
- **Anti-Goal**: Silently failing on missing `/dev/hidraw*` permissions — if Crush 80 USB devices are detected in `/sys/class/hidraw/` but lack read/write permissions, surface a clear, actionable UI toast/hint pointing to `99-crush80.rules`.
- **Anti-Goal**: Leaving an unreachable hidden process if no system tray daemon (`StatusNotifierWatcher`) is running — closing the window only hides to tray when the tray is confirmed active.

---

## 2. Approaches Considered

| Approach | Summary | Trade-offs | Decision |
|---|---|---|---|
| **A. Cross-platform single crate + pure-Rust `hidraw` & `ksni` (Chosen)** | Move `windows-sys` under `[target.'cfg(windows)'.dependencies]`; implement thin Linux backends (`hidraw` + `libc`, pure-Rust `ksni` SNI tray, KWin/X11 Auto-Switch, XDG `sys_linux`) sharing 100% of protocol, OTA, worker, and egui UI. | Minimal native C dependencies (no `libhidapi` or `libgtk`/`libappindicator` build headaches); zero protocol drift between Windows and Linux; single codebase & CI. | **Selected** |
| **B. `hidapi` C crate + `tray-icon` (libappindicator/GTK)** | Use `hidapi` and `tray-icon` crates across OSes. | Pulls in `libudev-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev` on Linux; `hidapi` on Linux still requires manual multi-collection Report ID handling for `0xFFEF`; breaks our existing hardened pure-Rust Win32 Overlapped I/O implementation. | Rejected |
| **C. Lean Core (no tray / no Wayland Auto-Switch)** | Port only HID/UI/XDG without tray or foreground detection. | Misses background battery monitoring, minimize-to-tray, and per-app lighting automation requested by user. | Rejected (User selected Full Desktop Edition) |

---

## 3. Technical Design

### 3.1 Cargo & Platform Abstraction (`Cargo.toml`, `src/`)
- Move `windows-sys` under `[target.'cfg(windows)'.dependencies]`.
- Enable `eframe` Linux windowing backends (`wayland` and `x11`) explicitly under `[target.'cfg(target_os = "linux")'.dependencies]` alongside `libc` and `ksni` (pure-Rust StatusNotifierItem over `zbus`, no `libdbus` C header dependency).
- Keep all cross-platform domain modules untouched in API:
  - `hid_win.rs` → split cleanly into platform-agnostic `hid.rs` (types `DeviceStatus`, `RgbState`, `HardwareConfig`, `FullSnapshot`, `HidTransport`, `Crush80Hid` VIA/OTA protocol logic & unit tests) + `hid_win.rs` (`#[cfg(windows)]`) + `hid_linux.rs` (`#[cfg(target_os = "linux")]`).
  - `win_sys.rs` → `sys.rs` facade dispatching to `#[cfg(windows)] sys_win.rs` and `#[cfg(target_os = "linux")] sys_linux.rs`.
  - `tray.rs` → `#[cfg(windows)]` existing Win32 `Shell_NotifyIconW` implementation + `#[cfg(target_os = "linux")]` `ksni` StatusNotifierItem implementation exposing the exact same `TrayState` API.

### 3.2 Linux HID Backend (`src/hid_linux.rs`) — Verified Against Real Crush 80 Hardware
Real `/sys/class/hidraw/hidraw0..3` inspection on `320f:5055` revealed:
- `hidraw0`: Boot Keyboard (`UsagePage 0x0001`)
- **`hidraw1`**: VIA Raw HID (`UsagePage 0xFF60`, 32-byte unnumbered reports — NO Report ID)
- **`hidraw2`**: Multi-collection HID (`193B` descriptor containing Report ID 1 NKRO, ID 2 SysCtrl, ID 3 Consumer, **ID 5 OTA `UsagePage 0xFFEF` 63B payload = 64B packet**, ID 6 Mouse)
- `hidraw3`: Vendor lighting (`UsagePage 0xFF1C`)

Design details:
1. **Enumeration**: Scan `/sys/class/hidraw/hidraw*`:
   - Parse `device/uevent` (`HID_ID=BBBB:VVVVVVVV:PPPPPPPP`) to extract `vid == 0x320F` and `pid` (`0x5055` USB or `0x5088` 2.4G).
   - Parse `device/report_descriptor` with a proper HID item-tag parser (pure Rust, unit-tested on real captured Crush 80 descriptors!) to detect whether the device exposes Usage Page `0xFF60` (VIA, `report_id = None`, 32B) or `0xFFEF` (OTA, `report_id = Some(0x05)`, 64B).
2. **Packet Normalization (100% parity with `WinHidHandle`)**:
   - **VIA (`report_id = None`)**:
     - `write_report(data)`: `data` is `[0x00, payload[32]]` (33 bytes) — written directly to `hidraw` (Linux `hidraw` expects leading `0x00` for unnumbered reports).
     - `read_report(timeout_ms)`: `poll(POLLIN)` with deadline, read 32 bytes from `hidraw`, prepend `0x00` to return 33 bytes `[0x00, payload[32]]` — identical to Windows `ReadFile`!
   - **OTA (`report_id = Some(0x05)`)**:
     - `write_report(data)`: `data` is 64 bytes starting with `0x05` — written directly to `hidraw2`.
     - `read_report(timeout_ms)`: loop `poll(POLLIN)` until `Instant::now() >= deadline`; read packet; **discard packets where `buf[0] != 0x05`** (prevents concurrent NKRO/mouse/consumer reports on `hidraw2` from corrupting OTA handshake/ACKs!).
3. **Permission Detection**: Track `permission_denied: bool` when `/dev/hidraw*` for `320F:5055`/`5088` returns `EACCES`, surfacing a dedicated localized hint (`检测到 Crush 80，但缺少 /dev/hidraw 读写权限，请运行 linux/install.sh 安装 udev 规则`).

### 3.3 Linux System Integration (`src/sys_linux.rs`, `src/storage.rs`, `src/ui/theme.rs`)
- **Single-Instance & Window Wake**:
  - Acquire non-blocking `flock(LOCK_EX | LOCK_NB)` on `$XDG_RUNTIME_DIR/crush80-studio.lock` (fallback `/tmp/crush80-studio-<uid>.lock`).
  - Listen on a tiny Unix domain socket (`$XDG_RUNTIME_DIR/crush80-studio.sock`) in a background thread; if a second instance fails `flock`, it connects to the socket, writes `"SHOW\n"`, and exits — waking the existing window from tray/background cleanly!
- **Storage (`src/storage.rs`)**:
  - Keep portable mode (`<exe_dir>/studio` or `<exe_dir>/portable.txt` → `<exe_dir>/data`).
  - Otherwise use `$XDG_CONFIG_HOME/Crush80Studio` (fallback `$HOME/.config/Crush80Studio`).
- **Auto-Start**:
  - Manage `~/.config/autostart/crush80-studio.desktop` (`Exec="<current_exe>" --minimized`), verifying the `Exec=` path matches `current_exe()`.
- **File Dialogs**:
  - Try `kdialog` (`--getopenfilename` / `--getsavefilename`), fall back to `zenity` (`--file-selection`), using argument arrays (no shell injection).
- **Bluetooth Battery**:
  - Scan `/sys/class/power_supply/*` (`hid-*` / `Crush 80`) and fallback to `upower -d` parsing for `"Crush 80"` battery percentage (read-only, zero elevated permissions).
- **CJK Fonts (`src/ui/theme.rs`)**:
  - Probe common Linux CJK fonts (`/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc`, `/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc`, `/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc`, `/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc`), falling back to `fc-match -f "%{file}" ":lang=zh"` if installed elsewhere.
- **Window Startup & Decorations**:
  - Keep frameless dark titlebar (`with_decorations(false)`) with `StartDrag`, minimize, maximize, and hide-to-tray (verified live on KDE Plasma 6 Wayland; `center_own_main_window` is a no-op on Wayland where KWin centers windows natively).

### 3.4 Linux System Tray (`src/tray_linux.rs`)
- Implemented with pure-Rust `ksni` (`StatusNotifierItem` + `DBusMenu`), verified live against `org.kde.StatusNotifierWatcher` on KDE Plasma 6.
- Converts `assets/icon_64.rgba` to ARGB32 network byte order (`ksni::Icon`) so the exact amber Crush 80 icon renders crisply in KDE's tray.
- Tooltip dynamically updates with connection transport & battery level (`Crush 80 · USB Wired · 100%`).
- `activate` (left click) and menu item `Show Window` set `show_requested` and clear `window_hidden`.
- Menu item `Quit` checks `hid.is_ota_busy()`: if flashing is active, refuses exit and alerts via `kdialog --sorry` / `notify-send` + in-app toast.
- Tracks `tray_available: AtomicBool`; if no SNI watcher is present, closing the main window exits cleanly instead of hiding into limbo.

### 3.5 Linux Auto-Switch (`src/autoswitch.rs`)
Multi-backend foreground app detector:
1. **KDE Plasma 6 Wayland** (when `XDG_SESSION_TYPE=wayland` and `XDG_CURRENT_DESKTOP` contains `KDE`):
   - Load a tiny temporary KWin JavaScript script via `busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript s ...` + `start` (unloaded cleanly on exit via `unloadScript`).
   - Whenever `workspace.windowActivated` fires, the KWin script notifies our app's local D-Bus/Unix endpoint (or writes active `resourceClass`/`resourceName` via `callDBus` to our own tiny session D-Bus object, or lightweight `org.kde.KWin` script).
   - **Builder call**: Since `ksni` already runs a `zbus` session connection, we can either register a tiny `org.crush80.Studio.ActiveWindow` D-Bus object for zero-overhead KWin `callDBus` push OR use `qdbus6`/`busctl` — we will verify the cleanest zero-flicker KWin 6 JS API (`workspace.windowActivated.connect(w => { if (w) callDBus(...); })`) directly on this KDE Plasma 6 machine!
2. **Hyprland / Sway Wayland**: `hyprctl activewindow -j` / `swaymsg -t get_tree` fallback if present.
3. **X11**: `xprop -root _NET_ACTIVE_WINDOW` -> `_NET_WM_PID` -> `/proc/<pid>/comm` (or `WM_CLASS`).
4. **Rule Matching**: On Linux, normalize matched names (case-insensitive, stripping optional `.exe` suffix from Windows-authored rules so `code.exe` also matches `code`, and seeding sensible Linux default rules if creating a fresh config on Linux).

### 3.6 Key Tester & Macro Recorder on Linux (`src/ui/tester.rs`, `src/ui/macros.rs`)
- On Windows, `poll_win32_special_keys()` distinguishes left/right modifiers (`LCtrl`/`RCtrl`, etc.) and `PrtSc`/`Mute`.
- On Linux (especially Wayland), global key state polling is blocked by the compositor by design. Instead:
  - Track modifier transitions (`ctrl`, `shift`, `alt`, `command`) from `egui::InputState::modifiers` (focused-only) + all `egui::Event::Key` events (using `physical_key.unwrap_or(key)` so Shift+Symbol or non-US layouts still map accurately to the physical keycap!).
  - Clearly note any Wayland-intercepted system keys (e.g. `PrtSc`, `Super`, `Mute`) if needed, with zero stuck keys on focus loss.

### 3.7 Linux Installer, udev Rules & CI
- `linux/99-crush80.rules`:
  ```udev
  # WOBKEY Crush 80 Pro / Lite (USB Wired 0x5055 & 2.4G Dongle 0x5088)
  SUBSYSTEM=="hidraw", ATTRS{idVendor}=="320f", ATTRS{idProduct}=="5055", TAG+="uaccess"
  SUBSYSTEM=="hidraw", ATTRS{idVendor}=="320f", ATTRS{idProduct}=="5088", TAG+="uaccess"
  ```
- `linux/install.sh`: Installs `~/.local/bin/crush80-studio`, `~/.local/share/icons/hicolor/256x256/apps/crush80-studio.png`, `~/.local/share/applications/crush80-studio.desktop`, and installs `/etc/udev/rules.d/99-crush80.rules` with `sudo` + `udevadm reload`.
- `.github/workflows/ci-release.yml`: Adds `build-and-test-linux` (`ubuntu-latest`) running `cargo test --locked`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo build --locked --release`, packaging `crush80-studio-linux-x86_64.tar.gz`, and attaching both Windows and Linux artifacts + combined `SHA256SUMS.txt` on `v*` tags.

---

## 4. Verification Plan (on Real CachyOS KDE Plasma 6 + Crush 80 Hardware)
1. **Unit tests**: All existing 35 tests + new Linux HID report descriptor parser tests (`hidraw1` `0xFF60` + `hidraw2` multi-collection `0xFFEF` Report ID 5), OTA Report ID filtering tests, Linux XDG storage tests, Linux Auto-Switch `.exe`-insensitive matching tests.
2. **Clippy**: `cargo clippy --locked --all-targets -- -D warnings` with 0 warnings on Linux (and verify Windows target compiles or checks cleanly!).
3. **Real Hardware Live Verification** (after installing `99-crush80.rules`):
   - Connect to physical Crush 80 Pro (`320f:5055`), verify live keymap read, RGB control, Ember hardware switches, battery read, and OTA read-only CRC query (`0x676B6326`).
   - Verify KDE Plasma 6 system tray icon, battery tooltip, hide/restore, and single-instance wake.
   - Verify KDE Plasma 6 Wayland Auto-Switch detects foreground app changes live.
   - Verify Key Tester & CJK font rendering via live framebuffer screenshots (`--capture-dir`).
