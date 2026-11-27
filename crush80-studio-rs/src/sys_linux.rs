//! Native Linux system integration:
//! - Single-instance `flock` guard + Unix domain socket window wake (`$XDG_RUNTIME_DIR`)
//! - XDG autostart (`~/.config/autostart/crush80-studio.desktop`)
//! - Native file dialogs (`kdialog` -> `zenity`, argument arrays, zero shell interpolation)
//! - Bluetooth battery discovery (`/sys/class/power_supply` + `upower -d`)

use crate::tray::TrayState;
use eframe::egui;
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub const SPECIAL_KEY_COUNT: usize = 15;

pub struct SingleInstanceGuard {
    lock_fd: i32,
    sock_path: Option<PathBuf>,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if let Some(p) = self.sock_path.take() {
            let _ = std::fs::remove_file(p);
        }
        if self.lock_fd >= 0 {
            unsafe {
                libc::flock(self.lock_fd, libc::LOCK_UN);
                libc::close(self.lock_fd);
            }
            self.lock_fd = -1;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothBatteryInfo {
    pub name: String,
    pub battery: Option<u8>,
}

fn runtime_base_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/crush80-studio-{}", uid))
}

fn wake_socket_path() -> PathBuf {
    runtime_base_dir().join("crush80-studio.sock")
}

/// Acquires an exclusive `flock` single-instance lock.
/// If another instance is already running, pings its Unix socket to restore/focus its window and returns `None`.
pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    let dir = runtime_base_dir();
    let _ = std::fs::create_dir_all(&dir);
    let lock_path = dir.join("crush80-studio.lock");
    let sock_path = wake_socket_path();

    let Ok(cpath) = CString::new(lock_path.as_os_str().as_bytes()) else {
        return Some(SingleInstanceGuard {
            lock_fd: -1,
            sock_path: None,
        });
    };

    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Some(SingleInstanceGuard {
            lock_fd: -1,
            sock_path: None,
        });
    }

    let locked = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
    if locked != 0 {
        unsafe {
            libc::close(fd);
        }
        if let Ok(mut stream) = UnixStream::connect(&sock_path) {
            let _ = stream.write_all(b"SHOW\n");
        }
        return None;
    }

    Some(SingleInstanceGuard {
        lock_fd: fd,
        sock_path: Some(sock_path),
    })
}

/// Listens on the single-instance Unix socket so launching a duplicate instance restores & focuses the window.
pub fn spawn_wake_listener(tray: Arc<TrayState>, ctx: egui::Context) {
    let sock_path = wake_socket_path();
    let _ = std::fs::remove_file(&sock_path);
    let Ok(listener) = UnixListener::bind(&sock_path) else {
        return;
    };
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut stream = conn;
            let mut buf = [0u8; 32];
            let _ = stream.read(&mut buf);
            tray.window_hidden.store(false, Ordering::SeqCst);
            tray.show_requested.store(true, Ordering::SeqCst);
            ctx.request_repaint();
        }
    });
}

/// On Wayland, KWin/compositors handle initial window placement natively.
pub fn center_own_main_window() -> bool {
    true
}

pub fn poll_win32_special_keys() -> [bool; SPECIAL_KEY_COUNT] {
    [false; SPECIAL_KEY_COUNT]
}

pub fn step_special_keys(
    prev: [bool; SPECIAL_KEY_COUNT],
    cur: [bool; SPECIAL_KEY_COUNT],
    hids: &[u8; SPECIAL_KEY_COUNT],
    focused: bool,
) -> (Vec<u8>, Vec<u8>, [bool; SPECIAL_KEY_COUNT]) {
    let mut pressed = Vec::new();
    let mut released = Vec::new();
    let mut next = [false; SPECIAL_KEY_COUNT];
    for i in 0..SPECIAL_KEY_COUNT {
        if focused {
            if !prev[i] && cur[i] {
                pressed.push(hids[i]);
            } else if prev[i] && !cur[i] {
                released.push(hids[i]);
            }
            next[i] = cur[i];
        } else {
            if prev[i] && !cur[i] {
                released.push(hids[i]);
            }
            next[i] = prev[i] && cur[i];
        }
    }
    (pressed, released, next)
}

fn autostart_desktop_path() -> Option<PathBuf> {
    let cfg = crate::storage::resolve_linux_config_root(
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .as_deref(),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
    )?;
    Some(cfg.join("autostart").join("crush80-studio.desktop"))
}

pub fn render_autostart_desktop(exe: &Path) -> String {
    let escaped = exe
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Crush 80 Studio\n\
         Comment=WOBKEY Crush 80 Mechanical Keyboard Studio\n\
         Exec=\"{}\" --minimized\n\
         Icon=crush80-studio\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n",
        escaped
    )
}

pub fn desktop_exec_matches(content: &str, exe: &Path) -> bool {
    let target = exe.to_string_lossy();
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Exec=") {
            let trimmed = rest.trim();
            if let Some(after_q) = trimmed.strip_prefix('"') {
                if let Some(end_q) = after_q.find('"') {
                    return &after_q[..end_q] == target.as_ref();
                }
            } else if let Some(first_tok) = trimmed.split_whitespace().next() {
                return first_tok == target.as_ref();
            }
        }
    }
    false
}

pub fn is_autostart_enabled() -> bool {
    let (Some(path), Ok(cur_exe)) = (autostart_desktop_path(), std::env::current_exe()) else {
        return false;
    };
    std::fs::read_to_string(path)
        .map(|content| desktop_exec_matches(&content, &cur_exe))
        .unwrap_or(false)
}

pub fn set_autostart_enabled(enable: bool) -> Result<(), String> {
    let path = autostart_desktop_path().ok_or_else(|| "无法确定 XDG 配置目录".to_string())?;
    if enable {
        let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径: {}", e))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建 autostart 目录失败: {}", e))?;
        }
        std::fs::write(&path, render_autostart_desktop(&exe))
            .map_err(|e| format!("写入自启项失败: {}", e))?;
    } else if path.exists() {
        std::fs::remove_file(&path).map_err(|e| format!("移除自启项失败: {}", e))?;
    }
    Ok(())
}

pub fn has_minimized_arg() -> bool {
    std::env::args().any(|a| a == "--minimized")
}

/// Native file open dialog using `kdialog` (KDE) with fallback to `zenity` (GTK/GNOME).
pub fn open_file_dialog(title: &str, filter_label: &str, filter_ext: &str) -> Option<PathBuf> {
    let start_dir = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let kfilter = format!("{} ({})", filter_label, filter_ext);
    if let Ok(out) = Command::new("kdialog")
        .args(["--title", title, "--getopenfilename", &start_dir, &kfilter])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
        return None;
    }

    let zfilter = format!("{} | {}", filter_label, filter_ext);
    if let Ok(out) = Command::new("zenity")
        .args(["--file-selection", "--title", title, "--file-filter", &zfilter])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    None
}

/// Native file save dialog using `kdialog` (KDE) with fallback to `zenity` (GTK/GNOME).
pub fn save_file_dialog(
    title: &str,
    default_name: &str,
    filter_label: &str,
    filter_ext: &str,
) -> Option<PathBuf> {
    let start_path = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
        .join(default_name)
        .to_string_lossy()
        .to_string();
    let kfilter = format!("{} ({})", filter_label, filter_ext);
    if let Ok(out) = Command::new("kdialog")
        .args(["--title", title, "--getsavefilename", &start_path, &kfilter])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
        return None;
    }

    let zfilter = format!("{} | {}", filter_label, filter_ext);
    if let Ok(out) = Command::new("zenity")
        .args([
            "--file-selection",
            "--save",
            "--confirm-overwrite",
            "--title",
            title,
            "--filename",
            &start_path,
            "--file-filter",
            &zfilter,
        ])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    None
}

#[allow(dead_code)]
pub fn notify_warning(title: &str, message: &str) {
    if Command::new("kdialog")
        .args(["--title", title, "--sorry", message])
        .spawn()
        .is_ok()
    {
        return;
    }
    let _ = Command::new("notify-send").args([title, message]).spawn();
}

/// Parses `upower -d` output for a Bluetooth Crush 80 keyboard battery entry.
pub fn parse_upower_crush80_battery(output: &str) -> Option<BluetoothBatteryInfo> {
    let mut cur_model: Option<String> = None;
    let mut cur_pct: Option<u8> = None;

    let flush = |model: &Option<String>, pct: Option<u8>| -> Option<BluetoothBatteryInfo> {
        let m = model.as_deref()?;
        let lower = m.to_ascii_lowercase();
        if lower.contains("crush 80") || lower.contains("crush80") {
            Some(BluetoothBatteryInfo {
                name: m.to_string(),
                battery: pct,
            })
        } else {
            None
        }
    };

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Device:") {
            if let Some(found) = flush(&cur_model, cur_pct) {
                return Some(found);
            }
            cur_model = None;
            cur_pct = None;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("model:") {
            cur_model = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("percentage:") {
            let num = rest.trim().trim_end_matches('%').trim();
            if let Ok(v) = num.parse::<f32>() {
                let clamped = v.round().clamp(0.0, 100.0) as u8;
                cur_pct = Some(clamped);
            }
        }
    }
    flush(&cur_model, cur_pct)
}

/// Queries connected Bluetooth Crush 80 battery via `/sys/class/power_supply` (fast path) or `upower -d`.
pub fn query_bluetooth_crush80() -> Option<BluetoothBatteryInfo> {
    if let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") {
        for entry in entries.flatten() {
            let dir = entry.path();
            let model = std::fs::read_to_string(dir.join("model_name")).unwrap_or_default();
            let lower = model.to_ascii_lowercase();
            if lower.contains("crush 80") || lower.contains("crush80") {
                let cap = std::fs::read_to_string(dir.join("capacity"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u8>().ok())
                    .filter(|&v| v <= 100);
                return Some(BluetoothBatteryInfo {
                    name: model.trim().to_string(),
                    battery: cap,
                });
            }
        }
    }

    if let Ok(out) = Command::new("upower").arg("-d").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            return parse_upower_crush80_battery(&text);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_and_match_autostart_desktop() {
        let exe = Path::new("/home/oyatsu/.local/bin/crush80-studio");
        let content = render_autostart_desktop(exe);
        assert!(content.contains("[Desktop Entry]"));
        assert!(content.contains("--minimized"));
        assert!(desktop_exec_matches(&content, exe));
        assert!(!desktop_exec_matches(
            &content,
            Path::new("/usr/local/bin/crush80-studio")
        ));
    }

    #[test]
    fn test_parse_upower_crush80_battery() {
        let sample = "\
Device: /org/freedesktop/UPower/devices/battery_BAT0
  model: System Battery
  percentage: 95%

Device: /org/freedesktop/UPower/devices/keyboard_dev_AA_BB_CC_DD_EE_FF
  native-path: /org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF
  model: Crush 80 BT
  power supply: no
  percentage: 87%
";
        assert_eq!(
            parse_upower_crush80_battery(sample),
            Some(BluetoothBatteryInfo {
                name: "Crush 80 BT".into(),
                battery: Some(87),
            })
        );
        assert_eq!(
            parse_upower_crush80_battery("Device: BAT0\n  model: ThinkPad\n  percentage: 99%\n"),
            None
        );
    }
}
