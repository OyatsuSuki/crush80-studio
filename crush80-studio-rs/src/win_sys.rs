#[cfg(windows)]
#[path = "sys_win.rs"]
mod imp;

#[cfg(target_os = "linux")]
mod imp {
    use std::path::PathBuf;

    pub const SPECIAL_KEY_COUNT: usize = 15;

    pub struct SingleInstanceGuard;

    #[derive(Clone, Debug)]
    pub struct BluetoothBatteryInfo {
        pub name: String,
        pub battery: Option<u8>,
    }

    pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
        Some(SingleInstanceGuard)
    }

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

    pub fn is_autostart_enabled() -> bool {
        false
    }

    pub fn set_autostart_enabled(_enable: bool) -> Result<(), String> {
        Ok(())
    }

    pub fn has_minimized_arg() -> bool {
        std::env::args().any(|a| a == "--minimized")
    }

    pub fn open_file_dialog(_title: &str, _filter_label: &str, _filter_ext: &str) -> Option<PathBuf> {
        None
    }

    pub fn save_file_dialog(
        _title: &str,
        _default_name: &str,
        _filter_label: &str,
        _filter_ext: &str,
    ) -> Option<PathBuf> {
        None
    }

    pub fn query_bluetooth_crush80() -> Option<BluetoothBatteryInfo> {
        None
    }
}

pub use imp::*;
