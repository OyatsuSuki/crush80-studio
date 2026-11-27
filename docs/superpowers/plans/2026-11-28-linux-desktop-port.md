# Crush 80 Studio — Linux Full Desktop Port Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Port Crush 80 Studio to Linux (Full Desktop Edition for KDE Plasma 6 Wayland, X11, and mainstream Linux desktops) inside the existing single Rust crate without regressing Windows support.

**Architecture:** Extract thin OS backends behind `#[cfg(windows)]` and `#[cfg(target_os = "linux")]` modules for HID (`hidraw`), system services (`flock` + Unix socket single-instance, XDG autostart/config, `kdialog`/`zenity` dialogs, UPower/sysfs Bluetooth battery, system CJK fonts), native KDE/Freedesktop StatusNotifierItem tray (`ksni`), and foreground-window Auto-Switch (KDE KWin Scripting / Hyprland / Sway / X11), while sharing 100% of VIA/Ember protocols, OTA anti-brick validation, `HidWorker`, and egui UI.

**Tech Stack:** Rust 2021 (`rustc 1.100+`), `eframe 0.29` (`glow`, `wayland`, `x11`), `libc`, `ksni` (pure-Rust `zbus` StatusNotifierItem), Linux `hidraw` + `sysfs`, KDE KWin D-Bus Scripting, `udev` (`uaccess`).

**Spec:** [docs/superpowers/specs/2026-11-28-linux-desktop-port-design.md](../specs/2026-11-28-linux-desktop-port-design.md)

## Global Constraints

- Single Rust crate (`crush80-studio-rs`); Windows support MUST remain intact (`#[cfg(windows)]` code untouched in semantics, `windows-sys` strictly under `[target.'cfg(windows)'.dependencies]`).
- Zero C library dependency additions on Linux (`hidraw` via raw `libc` syscalls, tray via pure-Rust `ksni`, dialogs via `kdialog`/`zenity` argument arrays without shell invocation).
- Pure-Rust OTA safety guards (`check_ota_policy`, SHA-256 verification, Lite hard-lock, USB `0x5055` only) remain 100% identical across OSes.
- Never silently swallow `/dev/hidraw*` `EACCES` permission errors; surface an actionable localized message referencing `linux/99-crush80.rules`.
- Never hide the window to tray if no system tray daemon (`StatusNotifierWatcher`) is active; close exits cleanly instead.
- All unit tests (`cargo test --locked`) and Clippy (`cargo clippy --locked --all-targets -- -D warnings`) must pass with zero warnings.
- Never auto-flash physical keyboard firmware during testing (read-only OTA CRC queries only).

## Review Focus

1. **Multi-collection `hidraw2` OTA packet contamination:** Pressing keys or moving the mouse on `hidraw2` emits Report ID `0x01`/`0x02`/`0x03`/`0x06` packets on the same fd while waiting for Report ID `0x05` OTA responses; `read_report` must loop and discard non-`0x05` packets while honoring the total deadline. (Pinned by test in Task 1.)
2. **Unnumbered VIA report length mismatch (`32B` vs `33B`):** Linux `hidraw` strips the leading `0x00` report ID on read for unnumbered interfaces (`0xFF60`), whereas `Crush80Hid::via_cmd` expects `[0x00, payload[32]]` (33 bytes); `hid_linux` must normalize reads to 33 bytes and keep 33-byte writes intact. (Pinned by test in Task 1.)
3. **Missing `udev` permissions (`EACCES`) on `/dev/hidraw*`:** When a Crush 80 is present in `/sys/class/hidraw/` with `0600 root:root`, `get_status()` must report `permission_denied = true` rather than generic disconnected state. (Pinned by test in Task 1 & wired in Task 5.)
4. **Cross-platform Auto-Switch rule names (`code.exe` vs `code`):** Profiles exported on Windows contain `.exe` process names; Linux foreground detection reports `code` / `firefox` / `org.kde.konsole`, so rule matching must normalize `.exe` suffixes and reverse-DNS prefixes cleanly without false positives. (Pinned by test in Task 4.)
5. **Wayland Key Tester modifier stickiness & physical key mapping:** When the window loses focus on Wayland (e.g., screenshot hotkey or Alt+Tab), held modifiers must release immediately, and `Shift+Symbol` must still resolve to the physical keycap via `physical_key`. (Pinned by test in Task 5.)

---

### Task 1: Cross-Platform Cargo Config & Linux `hidraw` Backend

**Files:**
- Modify: `crush80-studio-rs/Cargo.toml`
- Create: `crush80-studio-rs/src/hid.rs` (platform-agnostic types, `HidTransport`, `Crush80Hid` protocol & existing tests)
- Modify: `crush80-studio-rs/src/hid_win.rs` (retain only `#[cfg(windows)]` `HidMatch`, `find_hid_devices`, `WinHidHandle`)
- Create: `crush80-studio-rs/src/hid_linux.rs` (`#[cfg(target_os = "linux")]` `hidraw` enumeration, descriptor parser, `poll` I/O, Report ID filter)
- Modify: `crush80-studio-rs/src/main.rs`, `src/hid_worker.rs`, `src/ota.rs`, `src/autoswitch.rs`, `src/tray.rs`, `src/ui/*.rs` (update `crate::hid_win` imports to `crate::hid`)

**Interfaces:**
- Produces in `crate::hid`:
  - `pub(crate) struct PlatformHidHandle` (type alias to `WinHidHandle` on Windows, `LinuxHidHandle` on Linux, implementing `HidTransport` + `open(&HidMatch) -> Result<Self, String>`)
  - `pub(crate) struct HidMatch { pub(crate) pid: u16, pub(crate) usage_page: u16, ... }`
  - `pub struct DeviceStatus { ..., pub permission_denied: bool }`
  - `pub(crate) fn find_hid_devices(target_usage_page: u16) -> Vec<HidMatch>`
  - `pub(crate) fn has_hidraw_permission_error() -> bool`
  - Pure parsers in `hid_linux`: `parse_uevent_vid_pid(uevent: &str) -> Option<(u16, u16)>`, `parse_descriptor_usage_pages(desc: &[u8]) -> Vec<DescriptorCollection>`, `normalize_hidraw_read(raw: &[u8], report_id: Option<u8>) -> Option<Vec<u8>>`

- [ ] **Step 1: Update `crush80-studio-rs/Cargo.toml` for dual-OS dependencies**
  Move `windows-sys` to `[target.'cfg(windows)'.dependencies]`. Add `[target.'cfg(target_os = "linux")'.dependencies]` with `libc = "0.2"`, `ksni = { version = "0.3", default-features = false, features = ["blocking"] }`, and enable `eframe` features `["wayland", "x11"]` on Linux. Run `cargo generate-lockfile` / `cargo fetch` to verify crate resolution on Linux.

- [ ] **Step 2: Write failing unit tests in `src/hid_linux.rs`**
  Add unit tests covering:
  - `test_parse_uevent_vid_pid`: parses real `HID_ID=0003:0000320F:00005055` and `0003:0000320F:00005088`, rejects malformed/other VID.
  - `test_parse_descriptor_real_crush80_via_and_ota`: uses the exact 34-byte `hidraw1` (`0xFF60`, `report_id: None`) and 193-byte `hidraw2` (`0xFFEF`, `report_id: Some(0x05)`) hex descriptors captured from hardware, asserting both collections are extracted accurately while `hidraw0` (`0x0001`) and `hidraw3` (`0xFF1C`) do not match `0xFF60`/`0xFFEF`.
  - `test_normalize_hidraw_read_via_prepends_zero_and_ota_filters_report_id`: asserts VIA (`report_id: None`) 32-byte raw read becomes 33 bytes starting with `0x00`; asserts OTA (`report_id: Some(0x05)`) accepts `0x05` packet and returns `None` for `0x01`/`0x03`/`0x06` keyboard/mouse/consumer packets.
  - `test_detect_permission_denied_flag`: verifies `DeviceStatus.permission_denied` defaults to `false` and is set cleanly when `EACCES` occurs.

- [ ] **Step 3: Split `src/hid_win.rs` into `src/hid.rs` + `src/hid_win.rs` + `src/hid_linux.rs`**
  Implement `parse_uevent_vid_pid`, `parse_descriptor_usage_pages`, `normalize_hidraw_read`, `find_hid_devices`, and `LinuxHidHandle` (non-blocking `open(O_RDWR | O_NONBLOCK)` + `libc::poll` deadline loop discarding non-matching Report IDs for OTA, and `EACCES` tracking) in `src/hid_linux.rs`. Wire `crate::hid` across existing modules.

- [ ] **Step 4: Run tests**
  Run: `cargo test --locked hid::` (once remaining stubs compile, or after Task 2–3 compile gate; verify `hid_linux` unit tests pass).
  Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**
  `git commit -m "feat(hid): add pure-Rust Linux hidraw backend with multi-collection OTA filtering"`

---

### Task 2: Cross-Platform System Layer (`sys.rs` + `sys_linux.rs`), XDG Storage & CJK Fonts

**Files:**
- Create: `crush80-studio-rs/src/sys.rs` (facade dispatching to `sys_win` / `sys_linux`)
- Rename/Move: `crush80-studio-rs/src/win_sys.rs` -> `crush80-studio-rs/src/sys_win.rs` (kept under `#[cfg(windows)]`)
- Create: `crush80-studio-rs/src/sys_linux.rs` (`#[cfg(target_os = "linux")]`)
- Modify: `crush80-studio-rs/src/storage.rs`
- Modify: `crush80-studio-rs/src/ui/theme.rs`
- Modify: `crush80-studio-rs/src/main.rs`, `src/hid_worker.rs`, `src/ui/*.rs` (`crate::win_sys` -> `crate::sys`)

**Interfaces:**
- Produces in `crate::sys`:
  - `pub const SPECIAL_KEY_COUNT: usize = 15;`
  - `pub struct SingleInstanceGuard` (RAII `flock` + socket cleanup on Linux; Win32 mutex on Windows)
  - `pub struct BluetoothBatteryInfo { pub name: String, pub battery: Option<u8> }`
  - `pub fn acquire_single_instance() -> Option<SingleInstanceGuard>`
  - `pub fn spawn_wake_listener(tray: Arc<TrayState>, ctx: egui::Context)` (no-op on Windows; Unix socket listener on Linux that wakes & focuses existing window)
  - `pub fn is_autostart_enabled() -> bool`, `pub fn set_autostart(enable: bool) -> Result<(), String>`
  - `pub fn has_minimized_arg() -> bool`
  - `pub fn center_own_main_window() -> bool`
  - `pub fn open_json_dialog() -> Option<PathBuf>`, `pub fn save_json_dialog(default_name: &str) -> Option<PathBuf>`, `pub fn open_bin_dialog() -> Option<PathBuf>`
  - `pub fn query_bluetooth_crush80() -> Option<BluetoothBatteryInfo>`
  - `pub fn poll_special_keys() -> [bool; SPECIAL_KEY_COUNT]`, `pub fn step_special_keys(...)`
  - Pure Linux helpers: `parse_upower_crush80_battery(output: &str) -> Option<BluetoothBatteryInfo>`, `render_autostart_desktop(exe: &Path) -> String`, `desktop_exec_matches(content: &str, exe: &Path) -> bool`

- [ ] **Step 1: Write failing unit tests in `src/sys_linux.rs` and `src/storage.rs`**
  - `test_render_and_match_autostart_desktop`: verifies `.desktop` entry contains `Exec="<exe>" --minimized` and `desktop_exec_matches` returns `true` for matching exe and `false` for moved exe path.
  - `test_parse_upower_crush80_battery`: parses real `upower -d` block for a `"Crush 80"` Bluetooth HID device with `percentage: 87%`, returns `Some(BluetoothBatteryInfo { name: "Crush 80", battery: Some(87) })`, and returns `None` when absent.
  - `test_resolve_data_dir_xdg_on_linux` in `src/storage.rs`: verifies `resolve_data_dir_with` uses `XDG_CONFIG_HOME/Crush80Studio` when portable markers are absent, and still prefers `./studio` or `./portable.txt`.

- [ ] **Step 2: Implement `src/sys.rs`, `src/sys_win.rs`, `src/sys_linux.rs`, `src/storage.rs`, and `src/ui/theme.rs`**
  - `sys_linux.rs`: `flock` on `$XDG_RUNTIME_DIR/crush80-studio.lock`, Unix socket wake at `$XDG_RUNTIME_DIR/crush80-studio.sock`, `~/.config/autostart/crush80-studio.desktop`, `kdialog` -> `zenity` dialogs (argument arrays), `/sys/class/power_supply/` + `upower -d` Bluetooth battery query.
  - `storage.rs`: on `#[cfg(not(windows))]`, resolve `XDG_CONFIG_HOME` or `$HOME/.config` instead of `APPDATA`.
  - `ui/theme.rs`: on `#[cfg(target_os = "linux")]`, load Noto Sans CJK / WenQuanYi Zen Hei with `fc-match` fallback.

- [ ] **Step 3: Commit**
  `git commit -m "feat(sys): add Linux XDG storage, single-instance wake, autostart, dialogs, BT battery, and CJK fonts"`

---

### Task 3: Linux Native KDE / Freedesktop System Tray (`ksni`)

**Files:**
- Modify: `crush80-studio-rs/src/tray.rs` (shared `TrayState` + `#[cfg(windows)]` Win32 backend)
- Create: `crush80-studio-rs/src/tray_linux.rs` (`#[cfg(target_os = "linux")]` `ksni::Tray` implementation)

**Interfaces:**
- Produces in `crate::tray`:
  - `TrayState` with `show_requested: AtomicBool`, `quit_requested: AtomicBool`, `window_hidden: Arc<AtomicBool>`, `tray_available: AtomicBool`, `hid: Arc<Crush80Hid>`, `tooltip`, `menu_show`, `menu_quit`
  - `pub fn is_available(&self) -> bool`
  - `pub fn take_quit_requested(&self) -> bool`
  - `pub fn hide_main_window(&self)`, `pub fn restore_main_window(&self)`, `pub fn update_tooltip(&self, tip: String)`, `pub fn update_menu_labels(&self, show: &str, quit: &str)`, `pub fn destroy(&self)`
  - `pub fn spawn_tray(state: Arc<TrayState>)`
  - Pure helper in `tray_linux.rs`: `rgba_to_argb32(rgba: &[u8]) -> Vec<u8>`

- [ ] **Step 1: Write failing unit test in `src/tray_linux.rs`**
  - `test_rgba_to_argb32_converts_network_byte_order`: verifies `[0xF5, 0x9E, 0x0B, 0xFF]` (amber) becomes `[0xFF, 0xF5, 0x9E, 0x0B]` and length matches 64×64×4.

- [ ] **Step 2: Implement `src/tray_linux.rs` and refactor `src/tray.rs`**
  - Implement `ksni::Tray` (`id = "crush80-studio"`, `title = "Crush 80 Studio"`, `icon_pixmap` from `rgba_to_argb32(include_bytes!("../assets/icon_64.rgba"))`, `tool_tip` reading `state.tooltip`, `activate` restoring window, `menu` with Show Window & OTA-checked Quit).
  - On Quit while `hid.is_ota_busy()`, show warning via `kdialog --sorry` / `notify-send` and refuse quit.
  - Set `tray_available = true` only when `ksni::blocking::TrayMethods::spawn` succeeds; in `main.rs`, close button hides to tray only when `tray.is_available()`, otherwise exits cleanly.

- [ ] **Step 3: Commit**
  `git commit -m "feat(tray): add KDE/Freedesktop StatusNotifierItem system tray via ksni"`

---

### Task 4: Linux Multi-Backend Auto-Switch (KDE Wayland + Hyprland/Sway + X11)

**Files:**
- Modify: `crush80-studio-rs/src/autoswitch.rs`

**Interfaces:**
- Produces in `crate::autoswitch`:
  - `pub fn normalize_process_token(raw: &str) -> String` (lowercase, trims whitespace, strips `.exe` suffix and optional reverse-DNS prefix like `org.kde.`)
  - `pub fn select_transition(cfg: &AutoSwitchConfig, active_rule_id: Option<&str>, exe: &str) -> SwitchTransition` (uses `normalize_process_token` on both rule tokens and detected process name)
  - `pub fn get_foreground_exe() -> String` (Windows: `GetForegroundWindow`; Linux: KDE Plasma 6 KWin Scripting callback state -> Hyprland -> Sway -> X11 `xprop`)
  - `pub fn shutdown_foreground_watcher()` (unloads temporary KWin script cleanly on app exit)
  - Pure parsers: `parse_hyprland_active_window(json: &str) -> String`, `parse_sway_focused_app(json: &str) -> String`, `parse_xprop_pid(output: &str) -> Option<u32>`

- [ ] **Step 1: Write failing unit tests in `src/autoswitch.rs`**
  - `test_normalize_process_token_matches_cross_platform_rules`: verifies `"code.exe"` matches `"code"`, `"org.kde.konsole"` matches `"konsole"`, and `"firefox"` does not match `"fire"`.
  - `test_parse_hyprland_and_xprop_outputs`: verifies JSON class extraction (`{"class":"code"}` -> `"code"`) and `_NET_WM_PID(CARDINAL) = 12345` -> `Some(12345)`.

- [ ] **Step 2: Implement Linux foreground backends in `src/autoswitch.rs`**
  - For KDE Plasma 6 Wayland (`XDG_SESSION_TYPE=wayland` and `KDE` desktop): spawn a tiny local Unix socket listener + load an ephemeral KWin JS script via `busctl --user call org.kde.KWin /Scripting ...` (or lightweight `qdbus6`/`busctl` query + `workspace.windowActivated` bridge) with automatic `unloadScript` cleanup on exit. (Verify the exact KDE Plasma 6 KWin JS API live on this machine during Task 4!)
  - Add Hyprland (`hyprctl activewindow -j`), Sway (`swaymsg -t get_tree`), and X11 (`xprop -root _NET_ACTIVE_WINDOW` -> `_NET_WM_PID` -> `/proc/<pid>/comm`) fallbacks.
  - Seed Linux-friendly default rules (`code, cursor`, `steam, gamescope`) on fresh Linux config creation.

- [ ] **Step 3: Run tests**
  Run: `cargo test --locked autoswitch::`
  Expected: PASS.

- [ ] **Step 4: Commit**
  `git commit -m "feat(autoswitch): add KDE Plasma Wayland, Hyprland, Sway, and X11 foreground detection"`

---

### Task 5: Linux Key Tester / Macro Recorder, Permission UX & App Wiring

**Files:**
- Modify: `crush80-studio-rs/src/ui/tester.rs`
- Modify: `crush80-studio-rs/src/ui/macros.rs`
- Modify: `crush80-studio-rs/src/main.rs`
- Modify: `crush80-studio-rs/src/hid_worker.rs`
- Modify: `crush80-studio-rs/src/i18n.rs`
- Modify: `crush80-studio-rs/src/ui/ota.rs`, `src/ui/hardware.rs` (localized Linux/Windows copy where needed, e.g. autostart subtitle)

**Interfaces:**
- Produces in `crate::ui::tester` (testable pure helper):
  - `pub(crate) fn step_egui_modifiers(prev: [bool; 4], cur: [bool; 4], focused: bool) -> (Vec<u8>, Vec<u8>, [bool; 4])` (maps `[ctrl, shift, alt, command]` -> `[0xE0, 0xE1, 0xE2, 0xE3]` on Linux without stuck keys on focus loss)
- Produces in `crate::i18n::Strings`:
  - `pub hidraw_perm_hint: &'static str` (ZH / EN / JA actionable hint for `99-crush80.rules`)

- [ ] **Step 1: Write failing unit test in `src/ui/tester.rs`**
  - `test_step_egui_modifiers_releases_all_on_focus_loss`: asserts pressed modifiers emit rising edges when focused, emit falling edges for all held modifiers when `focused` becomes `false`, and never capture new presses while unfocused.

- [ ] **Step 2: Implement Linux key capture, permission UX, and tray/wake wiring**
  - In `ui/tester.rs` and `ui/macros.rs`: use `physical_key.unwrap_or(key)` from `egui::Event::Key`; on `#[cfg(target_os = "linux")]`, drive modifier transitions through `step_egui_modifiers` (and release all held keys on focus loss).
  - In `main.rs`: wire `sys::spawn_wake_listener`, handle `tray.take_quit_requested()` and `tray.is_available()` on window close, hide window via `ViewportCommand::Visible(false)` on Linux (restored via `Visible(true)` + `Minimized(false)` + `Focus`), and display `s.hidraw_perm_hint` when `status.permission_denied` is true.
  - Ensure `hid_worker.rs` propagates `permission_denied` in `FullRefresh` and `LiveUpdate`.

- [ ] **Step 3: Run full test suite & Clippy**
  Run: `cargo test --locked && cargo clippy --locked --all-targets -- -D warnings`
  Expected: All unit tests PASS, 0 Clippy warnings.

- [ ] **Step 4: Commit**
  `git commit -m "feat(ui): wire Linux key capture, tray lifecycle, single-instance wake, and hidraw permission guidance"`

---

### Task 6: Linux Packaging (`udev` + Installer), Dual-OS CI/Release & Real Hardware Verification

**Files:**
- Create: `linux/99-crush80.rules`
- Create: `linux/install.sh`
- Modify: `.github/workflows/ci-release.yml`
- Modify: `README.md` (add concise Linux installation & `udev` section)

- [ ] **Step 1: Create `linux/99-crush80.rules` and `linux/install.sh`**
  - `linux/99-crush80.rules`: `TAG+="uaccess"` for `320f:5055` (USB wired) and `320f:5088` (2.4G dongle).
  - `linux/install.sh`: executable POSIX/bash installer copying binary to `~/.local/bin/crush80-studio`, icon to `~/.local/share/icons/hicolor/256x256/apps/crush80-studio.png`, desktop entry to `~/.local/share/applications/crush80-studio.desktop`, and installing `/etc/udev/rules.d/99-crush80.rules` via `sudo` + `udevadm control --reload-rules && udevadm trigger`.

- [ ] **Step 2: Update `.github/workflows/ci-release.yml` for Windows + Linux CI & Release**
  - Keep existing `build-and-test` (`windows-latest`) intact.
  - Add `build-and-test-linux` (`ubuntu-latest`) installing Wayland/X11/OpenGL build deps (`libxkbcommon-dev`, `libwayland-dev`, `libgl1-mesa-dev`, `libx11-dev`, `libxi-dev`, `libxcursor-dev`, `libxrandr-dev`), running `cargo test --locked`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo build --locked --release`, packaging `crush80-studio-linux-x86_64.tar.gz`, and computing SHA-256.
  - Update `release` job to download both Windows and Linux artifacts, merge `SHA256SUMS.txt`, and attach both to GitHub Release on `v*` tags.

- [ ] **Step 3: Build Release binary & visually verify live on CachyOS KDE Plasma 6**
  - Run: `cargo test --locked && cargo clippy --locked --all-targets -- -D warnings && cargo build --locked --release`
  - Capture framebuffer screenshots (`./target/release/crush80-studio --capture-dir ...`) and visually inspect CJK font rendering, layout alignment, and permission/device status.
  - Verify live hardware communication against physical Crush 80 (`320f:5055`) once `udev` rule is installed (or test permission warning first, then live connected mode after installing `99-crush80.rules`!).

- [ ] **Step 4: Commit**
  `git commit -m "chore(linux,ci): add udev rules, installer script, README docs, and Linux GitHub Actions release job"`
