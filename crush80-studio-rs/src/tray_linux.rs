//! Native Linux KDE / Freedesktop StatusNotifierItem system tray via pure-Rust `ksni`.

use crate::hid::Crush80Hid;
use crate::win_sys::notify_warning;
use eframe::egui;
use ksni::blocking::{Handle, TrayMethods};
use ksni::{Icon, MenuItem, OfflineReason, ToolTip};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// On Linux, `winit 0.30` only implements programmatic `set_visible(false)` / `focus_window()` on X11;
/// on native Wayland those calls are no-ops, so hide-to-tray is only enabled on X11 / XWayland.
pub(crate) fn supports_hide_to_tray_env(
    session_type: Option<&str>,
    winit_backend: Option<&str>,
) -> bool {
    if winit_backend.is_some_and(|b| b.eq_ignore_ascii_case("x11")) {
        return true;
    }
    !session_type.is_some_and(|s| s.eq_ignore_ascii_case("wayland"))
}

pub(crate) fn supports_hide_to_tray() -> bool {
    let session = std::env::var("XDG_SESSION_TYPE").ok();
    let backend = std::env::var("WINIT_UNIX_BACKEND").ok();
    supports_hide_to_tray_env(session.as_deref(), backend.as_deref())
}

pub(crate) fn rgba_to_argb32(rgba: &[u8]) -> Vec<u8> {
    let mut argb = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        argb.push(px[3]); // A
        argb.push(px[0]); // R
        argb.push(px[1]); // G
        argb.push(px[2]); // B
    }
    argb
}

struct Crush80KsnTray {
    state: Arc<TrayState>,
    icon_argb: Vec<u8>,
}

impl ksni::Tray for Crush80KsnTray {
    fn id(&self) -> String {
        "crush80-studio".into()
    }

    fn title(&self) -> String {
        "Crush 80 Studio".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![Icon {
            width: 64,
            height: 64,
            data: self.icon_argb.clone(),
        }]
    }

    fn tool_tip(&self) -> ToolTip {
        let tip = self
            .state
            .tooltip
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "Crush 80 Studio".into());
        ToolTip {
            title: tip,
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.state.restore_main_window();
    }

    fn watcher_online(&self) {
        self.state.tray_available.store(true, Ordering::SeqCst);
    }

    fn watcher_offline(&self, _reason: OfflineReason) -> bool {
        self.state.tray_available.store(false, Ordering::SeqCst);
        true
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let show_lbl = self
            .state
            .menu_show
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "Show Window".into());
        let quit_lbl = self
            .state
            .menu_quit
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "Quit".into());
        vec![
            StandardItem {
                label: show_lbl,
                activate: Box::new(|this: &mut Self| {
                    this.state.restore_main_window();
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: quit_lbl,
                activate: Box::new(|this: &mut Self| {
                    if this.state.hid.is_ota_busy() {
                        notify_warning(
                            "Crush 80 Studio",
                            "正在刷写键盘固件，禁止此时退出程序，请等待刷写完成！",
                        );
                    } else {
                        this.state.quit_requested.store(true, Ordering::SeqCst);
                        this.state.request_repaint();
                    }
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub struct TrayState {
    pub show_requested: AtomicBool,
    pub quit_requested: AtomicBool,
    pub window_hidden: Arc<AtomicBool>,
    pub tray_available: AtomicBool,
    pub hid: Arc<Crush80Hid>,
    pub tooltip: Mutex<String>,
    pub menu_show: Mutex<String>,
    pub menu_quit: Mutex<String>,
    egui_ctx: Mutex<Option<egui::Context>>,
    handle: Mutex<Option<Handle<Crush80KsnTray>>>,
}

impl TrayState {
    pub fn new(hid: Arc<Crush80Hid>) -> Arc<Self> {
        Arc::new(Self {
            show_requested: AtomicBool::new(false),
            quit_requested: AtomicBool::new(false),
            window_hidden: Arc::new(AtomicBool::new(false)),
            tray_available: AtomicBool::new(false),
            hid,
            tooltip: Mutex::new("Crush 80 Studio".into()),
            menu_show: Mutex::new("显示主窗口".into()),
            menu_quit: Mutex::new("彻底退出".into()),
            egui_ctx: Mutex::new(None),
            handle: Mutex::new(None),
        })
    }

    pub fn set_egui_ctx(&self, ctx: egui::Context) {
        if let Ok(mut g) = self.egui_ctx.lock() {
            *g = Some(ctx);
        }
    }

    fn request_repaint(&self) {
        if let Ok(g) = self.egui_ctx.lock() {
            if let Some(ctx) = g.as_ref() {
                ctx.request_repaint();
            }
        }
    }

    pub fn is_available(&self) -> bool {
        self.tray_available.load(Ordering::Acquire)
    }

    pub fn can_hide_to_tray(&self) -> bool {
        self.is_available() && supports_hide_to_tray()
    }

    pub fn take_quit_requested(&self) -> bool {
        self.quit_requested.swap(false, Ordering::SeqCst)
    }

    pub fn capture_main_hwnd(&self) {}

    pub fn hide_main_window(&self) {
        self.window_hidden.store(true, Ordering::SeqCst);
    }

    pub fn restore_main_window(&self) {
        self.window_hidden.store(false, Ordering::SeqCst);
        self.show_requested.store(true, Ordering::SeqCst);
        self.request_repaint();
    }

    pub fn update_tooltip(&self, tip: String) {
        if let Ok(mut guard) = self.tooltip.lock() {
            if *guard == tip {
                return;
            }
            *guard = tip;
        }
        if let Ok(g) = self.handle.lock() {
            if let Some(h) = g.as_ref() {
                h.update(|_| {});
            }
        }
    }

    pub fn update_menu_labels(&self, show: &str, quit: &str) {
        if let Ok(mut g) = self.menu_show.lock() {
            *g = show.to_string();
        }
        if let Ok(mut g) = self.menu_quit.lock() {
            *g = quit.to_string();
        }
        if let Ok(g) = self.handle.lock() {
            if let Some(h) = g.as_ref() {
                h.update(|_| {});
            }
        }
    }
}

pub fn spawn_tray(state: Arc<TrayState>) {
    let icon_argb = rgba_to_argb32(include_bytes!("../assets/icon_64.rgba"));
    let tray = Crush80KsnTray {
        state: state.clone(),
        icon_argb,
    };
    std::thread::spawn(move || {
        if let Ok(handle) = tray.spawn() {
            state.tray_available.store(true, Ordering::SeqCst);
            if let Ok(mut g) = state.handle.lock() {
                *g = Some(handle);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rgba_to_argb32_converts_network_byte_order() {
        let rgba = [0xF5, 0x9E, 0x0B, 0xFF, 0x10, 0x20, 0x30, 0x80];
        let argb = rgba_to_argb32(&rgba);
        assert_eq!(argb, vec![0xFF, 0xF5, 0x9E, 0x0B, 0x80, 0x10, 0x20, 0x30]);

        let icon = rgba_to_argb32(include_bytes!("../assets/icon_64.rgba"));
        assert_eq!(icon.len(), 64 * 64 * 4);
    }

    #[test]
    fn test_supports_hide_to_tray_env_disables_wayland_allows_x11() {
        assert!(!supports_hide_to_tray_env(Some("wayland"), None));
        assert!(supports_hide_to_tray_env(Some("wayland"), Some("x11")));
        assert!(supports_hide_to_tray_env(Some("x11"), None));
    }
}
