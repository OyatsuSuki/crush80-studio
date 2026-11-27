use crate::hid::{Crush80Hid, FullSnapshot, RgbState};
use crate::storage::resolve_profile_path;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
#[cfg(windows)]
use windows_sys::Win32::Foundation::CloseHandle;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SwitchRule {
    pub id: String,
    pub name: String,
    pub exe: String,
    pub action: String, // "rgb" or "profile"
    pub rgb: RgbState,
    pub profile: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AutoSwitchConfig {
    pub enabled: bool,
    pub rules: Vec<SwitchRule>,
    pub default_rgb: Option<RgbState>,
}

pub struct AutoSwitchShared {
    pub cfg: AutoSwitchConfig,
    pub active_rule_id: Option<String>,
    pub last_exe: String,
}

#[derive(Clone, Debug)]
pub enum SwitchTransition {
    ApplyRule(SwitchRule),
    Revert(Option<RgbState>),
    Noop,
}

/// Normalizes a process or window-class token for cross-platform Auto-Switch matching:
/// - Lowercases & trims whitespace
/// - Strips optional Windows `.exe` suffix
/// - Strips optional Linux reverse-DNS desktop prefix (e.g. `org.kde.konsole` -> `konsole`)
pub fn normalize_process_token(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(stripped) = s.strip_suffix(".exe") {
        s = stripped.to_string();
    }
    if s.contains('.') {
        if let Some(last) = s.rsplit('.').next() {
            if !last.is_empty() {
                s = last.to_string();
            }
        }
    }
    s
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_hyprland_active_window(json: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json) else {
        return String::new();
    };
    val.get("class")
        .or_else(|| val.get("initialClass"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_sway_focused_app(json: &str) -> String {
    fn walk(v: &serde_json::Value) -> Option<String> {
        if v.get("focused").and_then(|b| b.as_bool()) == Some(true) {
            if let Some(app) = v.get("app_id").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) {
                return Some(app.to_string());
            }
            if let Some(cls) = v
                .get("window_properties")
                .and_then(|wp| wp.get("class"))
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
            {
                return Some(cls.to_string());
            }
        }
        for key in ["nodes", "floating_nodes"] {
            if let Some(arr) = v.get(key).and_then(|n| n.as_array()) {
                for child in arr {
                    if let Some(found) = walk(child) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| walk(&v))
        .unwrap_or_default()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_kwin_load_script_id(stdout: &str) -> Option<i32> {
    let mut parts = stdout.split_whitespace();
    let sig = parts.next()?;
    if sig != "i" {
        return None;
    }
    let id = parts.next()?.parse::<i32>().ok()?;
    if id >= 0 {
        Some(id)
    } else {
        None
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_xprop_pid(output: &str) -> Option<u32> {
    let (_, rhs) = output.split_once('=')?;
    rhs.trim().parse::<u32>().ok()
}

/// Pure rule-matching state machine for AutoSwitch (tested independently of Win32/HID).
pub fn select_transition(
    cfg: &AutoSwitchConfig,
    active_rule_id: Option<&str>,
    exe: &str,
) -> SwitchTransition {
    if !cfg.enabled || exe.is_empty() {
        return SwitchTransition::Noop;
    }
    let exe_norm = normalize_process_token(exe);
    if exe_norm.is_empty() {
        return SwitchTransition::Noop;
    }
    let matched = cfg
        .rules
        .iter()
        .find(|r| {
            r.enabled
                && r.exe
                    .split(',')
                    .map(normalize_process_token)
                    .any(|t| !t.is_empty() && t == exe_norm)
        })
        .cloned();

    match matched {
        Some(rule) if active_rule_id != Some(rule.id.as_str()) => {
            SwitchTransition::ApplyRule(rule)
        }
        None if active_rule_id.is_some() => SwitchTransition::Revert(cfg.default_rgb.clone()),
        _ => SwitchTransition::Noop,
    }
}

#[cfg(windows)]
pub fn get_foreground_exe() -> String {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return String::new();
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return String::new();
        }
        let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if hproc.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(hproc, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(hproc);
        if ok == 0 || len == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
mod linux_fg {
    use super::{
        parse_hyprland_active_window, parse_kwin_load_script_id, parse_sway_focused_app,
        parse_xprop_pid,
    };
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex, OnceLock};
    use std::time::Duration;

    const KWIN_SCRIPT_PLUGIN: &str = "crush80_autoswitch";
    const DBUS_SERVICE: &str = "org.crush80.Studio.ActiveWindow";
    const DBUS_PATH: &str = "/ActiveWindow";

    static KWIN_ACTIVE: OnceLock<Mutex<String>> = OnceLock::new();
    static KWIN_DBUS_STARTED: AtomicBool = AtomicBool::new(false);
    static KWIN_DBUS_READY: AtomicBool = AtomicBool::new(false);
    static KWIN_SCRIPT_LOADED: AtomicBool = AtomicBool::new(false);

    fn active_store() -> &'static Mutex<String> {
        KWIN_ACTIVE.get_or_init(|| Mutex::new(String::new()))
    }

    struct ActiveWindowReceiver;

    #[zbus::interface(name = "org.crush80.Studio.ActiveWindow")]
    impl ActiveWindowReceiver {
        fn set(&self, app_class: String) {
            if let Ok(mut g) = active_store().lock() {
                *g = app_class;
            }
        }
    }

    fn kwin_script_path() -> Result<PathBuf, String> {
        let base = crate::win_sys::runtime_base_dir()?;
        Ok(base.join("crush80-kwin-watcher.js"))
    }

    fn is_kde_wayland() -> bool {
        let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        session.eq_ignore_ascii_case("wayland") && desktop.to_ascii_uppercase().contains("KDE")
    }

    /// Starts the event-driven KDE Plasma 6 KWin Scripting D-Bus bridge (lazy, only when AutoSwitch is enabled).
    pub(super) fn ensure_started() {
        if !is_kde_wayland() || KWIN_SCRIPT_LOADED.load(Ordering::Acquire) {
            return;
        }

        // Start the session D-Bus receiver thread once and wait on a channel for actual readiness.
        if !KWIN_DBUS_STARTED.swap(true, Ordering::AcqRel) {
            let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
            std::thread::spawn(move || {
                let conn = zbus::blocking::connection::Builder::session()
                    .and_then(|b| b.name(DBUS_SERVICE))
                    .and_then(|b| b.serve_at(DBUS_PATH, ActiveWindowReceiver))
                    .and_then(|b| b.build());
                match conn {
                    Ok(_conn) => {
                        KWIN_DBUS_READY.store(true, Ordering::Release);
                        let _ = ready_tx.send(true);
                        loop {
                            std::thread::sleep(Duration::from_secs(3600));
                        }
                    }
                    Err(_) => {
                        KWIN_DBUS_STARTED.store(false, Ordering::Release);
                        let _ = ready_tx.send(false);
                    }
                }
            });
            let _ = ready_rx.recv_timeout(Duration::from_secs(2));
        }

        if !KWIN_DBUS_READY.load(Ordering::Acquire) {
            return;
        }

        let Ok(script_path) = kwin_script_path() else {
            return;
        };
        let js = format!(
            "function report(w) {{\n\
                 if (!w) return;\n\
                 var cls = w.resourceClass || w.resourceName || \"\";\n\
                 callDBus(\"{svc}\", \"{path}\", \"{svc}\", \"Set\", String(cls));\n\
             }}\n\
             workspace.windowActivated.connect(report);\n\
             if (workspace.activeWindow) report(workspace.activeWindow);\n",
            svc = DBUS_SERVICE,
            path = DBUS_PATH,
        );
        let _ = std::fs::remove_file(&script_path);
        let wrote = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&script_path)
            .and_then(|mut f| f.write_all(js.as_bytes()));
        if wrote.is_err() {
            return;
        }
        let path_str = script_path.to_string_lossy().to_string();

        // Clean up any stale registration, load the script, verify non-negative ID, and start it
        let _ = Command::new("busctl")
            .args([
                "--user",
                "call",
                "org.kde.KWin",
                "/Scripting",
                "org.kde.kwin.Scripting",
                "unloadScript",
                "s",
                KWIN_SCRIPT_PLUGIN,
            ])
            .output();
        let loaded = Command::new("busctl")
            .args([
                "--user",
                "call",
                "org.kde.KWin",
                "/Scripting",
                "org.kde.kwin.Scripting",
                "loadScript",
                "ss",
                &path_str,
                KWIN_SCRIPT_PLUGIN,
            ])
            .output();
        if let Ok(out) = loaded {
            if out.status.success()
                && parse_kwin_load_script_id(&String::from_utf8_lossy(&out.stdout)).is_some()
            {
                let started = Command::new("busctl")
                    .args([
                        "--user",
                        "call",
                        "org.kde.KWin",
                        "/Scripting",
                        "org.kde.kwin.Scripting",
                        "start",
                    ])
                    .output();
                if started.is_ok_and(|o| o.status.success()) {
                    KWIN_SCRIPT_LOADED.store(true, Ordering::Release);
                }
            }
        }
    }

    pub(super) fn shutdown() {
        if KWIN_SCRIPT_LOADED.swap(false, Ordering::AcqRel) {
            let _ = Command::new("busctl")
                .args([
                    "--user",
                    "call",
                    "org.kde.KWin",
                    "/Scripting",
                    "org.kde.kwin.Scripting",
                    "unloadScript",
                    "s",
                    KWIN_SCRIPT_PLUGIN,
                ])
                .output();
            if let Ok(p) = kwin_script_path() {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    pub(super) fn get_foreground_exe() -> String {
        if is_kde_wayland() {
            ensure_started();
            if let Ok(g) = active_store().lock() {
                if !g.is_empty() {
                    return g.clone();
                }
            }
        }

        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            if let Ok(out) = Command::new("hyprctl").args(["activewindow", "-j"]).output() {
                if out.status.success() {
                    return parse_hyprland_active_window(&String::from_utf8_lossy(&out.stdout));
                }
            }
        }

        if std::env::var_os("SWAYSOCK").is_some() {
            if let Ok(out) = Command::new("swaymsg").args(["-t", "get_tree"]).output() {
                if out.status.success() {
                    return parse_sway_focused_app(&String::from_utf8_lossy(&out.stdout));
                }
            }
        }

        if std::env::var_os("DISPLAY").is_some() {
            if let Ok(root) = Command::new("xprop")
                .args(["-root", "_NET_ACTIVE_WINDOW"])
                .output()
            {
                let text = String::from_utf8_lossy(&root.stdout);
                if let Some(win_id) = text.split_whitespace().last().filter(|w| w.starts_with("0x"))
                {
                    if let Ok(pid_out) = Command::new("xprop")
                        .args(["-id", win_id, "_NET_WM_PID"])
                        .output()
                    {
                        if let Some(pid) = parse_xprop_pid(&String::from_utf8_lossy(&pid_out.stdout))
                        {
                            if let Ok(comm) =
                                std::fs::read_to_string(format!("/proc/{}/comm", pid))
                            {
                                return comm.trim().to_ascii_lowercase();
                            }
                        }
                    }
                }
            }
        }

        String::new()
    }
}

#[cfg(target_os = "linux")]
pub fn get_foreground_exe() -> String {
    linux_fg::get_foreground_exe()
}

pub fn shutdown_foreground_watcher() {
    #[cfg(target_os = "linux")]
    linux_fg::shutdown();
}

pub fn load_config(path: &Path) -> AutoSwitchConfig {
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(cfg) = serde_json::from_str::<AutoSwitchConfig>(&text) {
            return cfg;
        }
    }
    AutoSwitchConfig {
        enabled: false,
        default_rgb: None,
        rules: vec![
            SwitchRule {
                id: "rule-vscode".into(),
                name: "VS Code 编程冷白".into(),
                exe: if cfg!(windows) {
                    "code.exe, cursor.exe".into()
                } else {
                    "code, cursor, konsole".into()
                },
                action: "rgb".into(),
                rgb: RgbState {
                    brightness: 4,
                    effect: 6,
                    speed: 2,
                    hue: 140,
                    saturation: 40,
                    rainbow: false,
                },
                profile: String::new(),
                enabled: true,
            },
            SwitchRule {
                id: "rule-game".into(),
                name: "FPS 竞技幻彩".into(),
                exe: "cs2.exe, valorant-win64-shipping.exe".into(),
                action: "rgb".into(),
                rgb: RgbState {
                    brightness: 8,
                    effect: 9,
                    speed: 4,
                    hue: 0,
                    saturation: 255,
                    rainbow: true,
                },
                profile: String::new(),
                enabled: true,
            },
        ],
    }
}

pub fn save_config(path: &Path, cfg: &AutoSwitchConfig) -> Result<(), String> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("创建配置目录失败: {}", e))?;
    }
    let json = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化联动规则失败: {}", e))?;
    std::fs::write(path, json).map_err(|e| format!("写入联动配置失败: {}", e))
}

pub fn spawn_watcher(
    hid: Arc<Crush80Hid>,
    shared: Arc<Mutex<AutoSwitchShared>>,
    profiles_dir: PathBuf,
) {
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(800));
        if hid.is_ota_busy() {
            continue;
        }
        let enabled = shared
            .lock()
            .map(|st| st.cfg.enabled)
            .unwrap_or(false);
        if !enabled {
            continue;
        }
        let exe = get_foreground_exe();
        let transition = {
            let Ok(mut st) = shared.lock() else {
                continue;
            };
            st.last_exe = exe.clone();
            select_transition(&st.cfg, st.active_rule_id.as_deref(), &exe)
        };

        match transition {
            SwitchTransition::ApplyRule(rule) => {
                let res = if rule.action == "rgb" {
                    let c = if rule.rgb.rainbow {
                        None
                    } else {
                        Some((rule.rgb.hue, rule.rgb.saturation))
                    };
                    hid.set_rgb_partial(
                        Some(rule.rgb.brightness),
                        Some(rule.rgb.effect),
                        Some(rule.rgb.speed),
                        c,
                        Some(rule.rgb.rainbow),
                        false, // RAM-only, zero Flash wear!
                    )
                } else if rule.action == "profile" && !rule.profile.is_empty() {
                    resolve_profile_path(&profiles_dir, &rule.profile)
                        .and_then(|p| {
                            std::fs::read_to_string(p).map_err(|e| format!("读取方案失败: {}", e))
                        })
                        .and_then(|txt| {
                            serde_json::from_str::<FullSnapshot>(&txt)
                                .map_err(|e| format!("解析方案失败: {}", e))
                        })
                        .and_then(|snap| hid.apply_snapshot_checked(&snap, None, false))
                } else {
                    Ok(())
                };

                // Only commit `active_rule_id` on success so disconnected/sleeping boards retry.
                if res.is_ok() {
                    if let Ok(mut st) = shared.lock() {
                        st.active_rule_id = Some(rule.id);
                    }
                }
            }
            SwitchTransition::Revert(maybe_rgb) => {
                let res = if let Some(rgb) = maybe_rgb {
                    let c = if rgb.rainbow {
                        None
                    } else {
                        Some((rgb.hue, rgb.saturation))
                    };
                    hid.set_rgb_partial(
                        Some(rgb.brightness),
                        Some(rgb.effect),
                        Some(rgb.speed),
                        c,
                        Some(rgb.rainbow),
                        false,
                    )
                } else {
                    Ok(())
                };
                if res.is_ok() {
                    if let Ok(mut st) = shared.lock() {
                        st.active_rule_id = None;
                    }
                }
            }
            SwitchTransition::Noop => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_select_transition_matches_case_insensitive_csv_and_reverts() {
        let cfg = AutoSwitchConfig {
            enabled: true,
            default_rgb: Some(RgbState {
                brightness: 5,
                effect: 6,
                speed: 2,
                hue: 10,
                saturation: 255,
                rainbow: false,
            }),
            rules: vec![SwitchRule {
                id: "r1".into(),
                name: "Code".into(),
                exe: "Code.EXE, cursor.exe".into(),
                action: "rgb".into(),
                rgb: RgbState {
                    brightness: 8,
                    effect: 1,
                    speed: 3,
                    hue: 0,
                    saturation: 255,
                    rainbow: true,
                },
                profile: String::new(),
                enabled: true,
            }],
        };

        match select_transition(&cfg, None, "cursor.exe") {
            SwitchTransition::ApplyRule(r) => assert_eq!(r.id, "r1"),
            other => panic!("expected ApplyRule, got {:?}", other),
        }
        assert!(matches!(
            select_transition(&cfg, Some("r1"), "code.exe"),
            SwitchTransition::Noop
        ));
        assert!(matches!(
            select_transition(&cfg, Some("r1"), "notepad.exe"),
            SwitchTransition::Revert(Some(_))
        ));
    }

    #[test]
    fn test_normalize_process_token_matches_cross_platform_rules() {
        assert_eq!(normalize_process_token("Code.EXE"), "code");
        assert_eq!(normalize_process_token("  Cursor.exe "), "cursor");
        assert_eq!(normalize_process_token("org.kde.konsole"), "konsole");
        assert_eq!(normalize_process_token("com.visualstudio.code"), "code");

        let cfg = AutoSwitchConfig {
            enabled: true,
            default_rgb: None,
            rules: vec![SwitchRule {
                id: "r-code".into(),
                name: "Code".into(),
                exe: "code.exe, cursor.exe".into(),
                action: "rgb".into(),
                rgb: RgbState::default(),
                profile: String::new(),
                enabled: true,
            }],
        };
        assert!(matches!(
            select_transition(&cfg, None, "com.visualstudio.code"),
            SwitchTransition::ApplyRule(ref r) if r.id == "r-code"
        ));
        assert!(matches!(
            select_transition(&cfg, None, "firefox"),
            SwitchTransition::Noop
        ));
    }

    #[test]
    fn test_parse_hyprland_sway_and_xprop_outputs() {
        assert_eq!(
            parse_hyprland_active_window(r#"{"class":"Code","title":"main.rs"}"#),
            "code"
        );
        assert_eq!(
            parse_sway_focused_app(
                r#"{"nodes":[{"focused":false,"nodes":[{"focused":true,"app_id":"org.kde.konsole"}]}]}"#
            ),
            "org.kde.konsole"
        );
        assert_eq!(parse_xprop_pid("_NET_WM_PID(CARDINAL) = 12345\n"), Some(12345));
        assert_eq!(parse_xprop_pid("_NET_WM_PID:  not found.\n"), None);
        assert_eq!(parse_kwin_load_script_id("i 3\n"), Some(3));
        assert_eq!(parse_kwin_load_script_id("i 0\n"), Some(0));
        assert_eq!(parse_kwin_load_script_id("i -1\n"), None);
    }
}
