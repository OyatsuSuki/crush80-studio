#[cfg(windows)]
#[path = "tray_win.rs"]
mod imp;

#[cfg(target_os = "linux")]
mod imp {
    use crate::hid::Crush80Hid;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    pub struct TrayState {
        pub show_requested: AtomicBool,
        pub window_hidden: Arc<AtomicBool>,
        pub _hid: Arc<Crush80Hid>,
    }

    impl TrayState {
        pub fn new(hid: Arc<Crush80Hid>) -> Arc<Self> {
            Arc::new(Self {
                show_requested: AtomicBool::new(false),
                window_hidden: Arc::new(AtomicBool::new(false)),
                _hid: hid,
            })
        }

        pub fn capture_main_hwnd(&self) {}

        pub fn hide_main_window(&self) {
            self.window_hidden.store(true, Ordering::SeqCst);
        }

        pub fn update_tooltip(&self, _tip: String) {}

        pub fn update_menu_labels(&self, _show: &str, _quit: &str) {}
    }

    pub fn spawn_tray(_state: Arc<TrayState>) {}

    pub fn hide_main_window() {}
}

pub use imp::*;
