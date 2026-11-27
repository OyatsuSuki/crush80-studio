#[cfg(windows)]
#[path = "tray_win.rs"]
mod imp;

#[cfg(target_os = "linux")]
#[path = "tray_linux.rs"]
mod imp;

pub use imp::*;
