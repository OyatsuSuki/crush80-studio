#[cfg(windows)]
#[path = "sys_win.rs"]
mod imp;

#[cfg(target_os = "linux")]
#[path = "sys_linux.rs"]
mod imp;

pub use imp::*;
