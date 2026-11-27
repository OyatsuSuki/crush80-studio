//! Pure-Rust Linux `hidraw` HID transport backend (zero C library deps beyond `libc`).
//!
//! Verified against WOBKEY Crush 80 Pro (`320f:5055`) real descriptors:
//! - `hidraw1`: Usage Page `0xFF60` (VIA Raw HID, unnumbered 32-byte reports -> normalized to 33B with leading `0x00`)
//! - `hidraw2`: Multi-collection HID containing Report ID `0x05` Usage Page `0xFFEF` (64-byte Telink OTA packets;
//!   concurrent NKRO/Consumer/Mouse packets with Report IDs `0x01`/`0x02`/`0x03`/`0x06` are filtered out).

use super::{HidTransport, PID_24G, PID_USB, USAGE_OTA, VID};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(crate) const PERM_ERR_TAG: &str = "HIDRAW_EACCES";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DescriptorCollection {
    pub(crate) usage_page: u16,
    pub(crate) report_id: Option<u8>,
}

pub(crate) struct HidMatch {
    pub(crate) path: PathBuf,
    pub(crate) pid: u16,
    pub(crate) usage_page: u16,
    pub(crate) report_id: Option<u8>,
    pub(crate) input_len: usize,
    pub(crate) output_len: usize,
}

pub(crate) fn is_permission_error(err: &str) -> bool {
    err.contains(PERM_ERR_TAG)
}

/// Parses `HID_ID=BBBB:VVVVVVVV:PPPPPPPP` from `/sys/class/hidraw/hidrawN/device/uevent`.
pub(crate) fn parse_uevent_vid_pid(uevent: &str) -> Option<(u16, u16)> {
    for line in uevent.lines() {
        if let Some(rest) = line.strip_prefix("HID_ID=") {
            let mut parts = rest.trim().split(':');
            let _bus = parts.next()?;
            let vid_hex = parts.next()?;
            let pid_hex = parts.next()?;
            let vid = u32::from_str_radix(vid_hex, 16).ok()?;
            let pid = u32::from_str_radix(pid_hex, 16).ok()?;
            if vid <= 0xFFFF && pid <= 0xFFFF {
                return Some((vid as u16, pid as u16));
            }
        }
    }
    None
}

/// Parses top-level collections from a raw USB HID report descriptor, returning each collection's
/// primary Usage Page and optional Report ID.
pub(crate) fn parse_descriptor_usage_pages(desc: &[u8]) -> Vec<DescriptorCollection> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut cur_usage_page: u16 = 0;
    let mut cur_report_id: Option<u8> = None;
    let mut top_usage_page: u16 = 0;
    let mut top_report_id: Option<u8> = None;
    let mut saw_report_id_in_col = false;
    let mut stack: Vec<(u16, Option<u8>)> = Vec::new();

    while i < desc.len() {
        let prefix = desc[i];
        if prefix == 0xFE {
            // Long item: [0xFE, data_size, long_item_tag, data...]
            if i + 1 >= desc.len() {
                break;
            }
            let data_len = desc[i + 1] as usize;
            i = i.saturating_add(3).saturating_add(data_len);
            continue;
        }
        let size = match prefix & 0x03 {
            0 => 0usize,
            1 => 1usize,
            2 => 2usize,
            _ => 4usize,
        };
        if i + 1 + size > desc.len() {
            break;
        }
        let mut val: u32 = 0;
        for b in 0..size {
            val |= (desc[i + 1 + b] as u32) << (8 * b);
        }
        let item_type = (prefix >> 2) & 0x03;
        let item_tag = (prefix >> 4) & 0x0F;

        match (item_type, item_tag) {
            // Global: Usage Page (0x04)
            (1, 0x00) => {
                cur_usage_page = val as u16;
            }
            // Global: Report ID (0x84)
            (1, 0x08) => {
                let rid = if val == 0 { None } else { Some(val as u8) };
                cur_report_id = rid;
                if depth > 0 && !saw_report_id_in_col {
                    top_report_id = rid;
                    saw_report_id_in_col = true;
                }
            }
            // Global: Push (0xA4)
            (1, 0x0A) => {
                stack.push((cur_usage_page, cur_report_id));
            }
            // Global: Pop (0xB4)
            (1, 0x0B) => {
                if let Some((up, rid)) = stack.pop() {
                    cur_usage_page = up;
                    cur_report_id = rid;
                }
            }
            // Main: Collection (0xA0)
            (0, 0x0A) => {
                if depth == 0 {
                    top_usage_page = cur_usage_page;
                    top_report_id = None;
                    saw_report_id_in_col = false;
                }
                depth += 1;
            }
            // Main: End Collection (0xC0)
            (0, 0x0C) if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let rid = if saw_report_id_in_col {
                        top_report_id
                    } else {
                        cur_report_id
                    };
                    out.push(DescriptorCollection {
                        usage_page: top_usage_page,
                        report_id: rid,
                    });
                }
            }
            _ => {}
        }

        i += 1 + size;
    }

    out
}

/// Normalizes a raw `hidraw` read packet to match the cross-platform `HidTransport` contract:
/// - For numbered reports (`report_id = Some(id)`): discards unrelated Report IDs (e.g. NKRO/mouse on `hidraw2`)
///   and returns matching packets unchanged.
/// - For unnumbered reports (`report_id = None`, e.g. VIA `0xFF60`): prepends `0x00` so the 32-byte payload
///   becomes 33 bytes `[0x00, payload...]` identically to Win32 `ReadFile`.
pub(crate) fn normalize_hidraw_read(raw: &[u8], report_id: Option<u8>) -> Option<Vec<u8>> {
    if raw.is_empty() {
        return None;
    }
    match report_id {
        Some(expected_id) => {
            if raw[0] == expected_id {
                Some(raw.to_vec())
            } else {
                None
            }
        }
        None => {
            let mut out = Vec::with_capacity(raw.len() + 1);
            out.push(0x00);
            out.extend_from_slice(raw);
            Some(out)
        }
    }
}

pub(crate) fn find_hid_devices(target_usage_page: u16) -> Vec<HidMatch> {
    let Ok(entries) = std::fs::read_dir("/sys/class/hidraw") else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();

    let mut results = Vec::new();
    for name in names {
        let sys_dev = PathBuf::from("/sys/class/hidraw").join(&name).join("device");
        let Ok(uevent) = std::fs::read_to_string(sys_dev.join("uevent")) else {
            continue;
        };
        let Some((vid, pid)) = parse_uevent_vid_pid(&uevent) else {
            continue;
        };
        if vid != VID || (pid != PID_USB && pid != PID_24G) {
            continue;
        }
        let Ok(desc) = std::fs::read(sys_dev.join("report_descriptor")) else {
            continue;
        };
        let cols = parse_descriptor_usage_pages(&desc);
        if let Some(col) = cols.into_iter().find(|c| c.usage_page == target_usage_page) {
            let (in_len, out_len) = if target_usage_page == USAGE_OTA {
                (64, 64)
            } else {
                (33, 33)
            };
            results.push(HidMatch {
                path: PathBuf::from("/dev").join(&name),
                pid,
                usage_page: col.usage_page,
                report_id: col.report_id,
                input_len: in_len,
                output_len: out_len,
            });
        }
    }
    results
}

pub(crate) struct PlatformHidHandle {
    fd: i32,
    report_id: Option<u8>,
    input_len: usize,
    output_len: usize,
}

impl PlatformHidHandle {
    pub(crate) fn open(m: &HidMatch) -> Result<Self, String> {
        let cpath = CString::new(m.path.as_os_str().as_bytes())
            .map_err(|_| "无效的 hidraw 路径".to_string())?;
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            let raw = err.raw_os_error().unwrap_or(0);
            if raw == libc::EACCES || raw == libc::EPERM {
                return Err(format!(
                    "{}: 无权访问 {} (0x{:04X})，请运行 linux/install.sh 安装 udev 规则",
                    PERM_ERR_TAG,
                    m.path.display(),
                    m.usage_page
                ));
            }
            return Err(format!(
                "无法打开 {} (0x{:04X}): {}",
                m.path.display(),
                m.usage_page,
                err
            ));
        }
        Ok(Self {
            fd,
            report_id: m.report_id,
            input_len: m.input_len.max(33),
            output_len: m.output_len.max(33),
        })
    }

    pub(crate) fn write_report(&self, data: &[u8]) -> Result<(), String> {
        let mut buf = vec![0u8; self.output_len];
        let copy_len = data.len().min(buf.len());
        buf[..copy_len].copy_from_slice(&data[..copy_len]);

        let deadline = Instant::now() + Duration::from_millis(2000);
        loop {
            let written = unsafe {
                libc::write(self.fd, buf.as_ptr() as *const libc::c_void, buf.len())
            };
            if written >= 0 {
                if (written as usize) != buf.len() {
                    return Err(format!(
                        "HID 写入不完整: 期望 {} 字节，实际 {}",
                        buf.len(),
                        written
                    ));
                }
                return Ok(());
            }
            let err = std::io::Error::last_os_error();
            let raw = err.raw_os_error().unwrap_or(0);
            if raw == libc::EINTR {
                continue;
            }
            if raw == libc::EAGAIN || raw == libc::EWOULDBLOCK {
                let now = Instant::now();
                if now >= deadline {
                    return Err("HID 写入超时".into());
                }
                let rem = deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .min(i32::MAX as u128) as i32;
                let mut pfd = libc::pollfd {
                    fd: self.fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let pr = unsafe { libc::poll(&mut pfd, 1, rem) };
                if pr == 0 {
                    return Err("HID 写入超时".into());
                }
                if pr < 0 {
                    let pe = std::io::Error::last_os_error();
                    if pe.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return Err(format!("HID 写入 poll 失败: {}", pe));
                }
                continue;
            }
            return Err(format!("HID 写入失败: {}", err));
        }
    }

    pub(crate) fn read_report(&self, timeout_ms: u32) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let mut raw_buf = vec![0u8; self.input_len.max(64)];

        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err("HID 读取超时".into());
            }
            let rem = deadline
                .saturating_duration_since(now)
                .as_millis()
                .clamp(1, i32::MAX as u128) as i32;

            let mut pfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let pr = unsafe { libc::poll(&mut pfd, 1, rem) };
            if pr == 0 {
                return Err("HID 读取超时".into());
            }
            if pr < 0 {
                let pe = std::io::Error::last_os_error();
                if pe.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(format!("HID 读取 poll 失败: {}", pe));
            }
            if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                return Err("HID 设备已断开".into());
            }

            let n = unsafe {
                libc::read(
                    self.fd,
                    raw_buf.as_mut_ptr() as *mut libc::c_void,
                    raw_buf.len(),
                )
            };
            if n < 0 {
                let re = std::io::Error::last_os_error();
                let raw = re.raw_os_error().unwrap_or(0);
                if raw == libc::EINTR || raw == libc::EAGAIN || raw == libc::EWOULDBLOCK {
                    continue;
                }
                return Err(format!("HID 读取失败: {}", re));
            }
            if n == 0 {
                continue;
            }
            if let Some(normalized) = normalize_hidraw_read(&raw_buf[..n as usize], self.report_id) {
                return Ok(normalized);
            }
            // Packet belonged to a different Report ID on a multi-collection hidraw device; keep waiting.
        }
    }
}

impl HidTransport for PlatformHidHandle {
    fn write_report(&self, data: &[u8]) -> Result<(), String> {
        PlatformHidHandle::write_report(self, data)
    }

    fn read_report(&self, timeout_ms: u32) -> Result<Vec<u8>, String> {
        PlatformHidHandle::read_report(self, timeout_ms)
    }
}

impl Drop for PlatformHidHandle {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
            self.fd = -1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn test_parse_uevent_vid_pid() {
        let uevent_usb =
            "DRIVER=hid-generic\nHID_ID=0003:0000320F:00005055\nHID_NAME=RDR Crush 80\n";
        assert_eq!(parse_uevent_vid_pid(uevent_usb), Some((0x320F, 0x5055)));

        let uevent_24g = "HID_ID=0003:0000320F:00005088\n";
        assert_eq!(parse_uevent_vid_pid(uevent_24g), Some((0x320F, 0x5088)));

        assert_eq!(parse_uevent_vid_pid("HID_ID=invalid\n"), None);
    }

    #[test]
    fn test_parse_descriptor_real_crush80_via_and_ota() {
        // Real 34-byte hidraw1 descriptor from Crush 80 Pro (VIA Usage Page 0xFF60, unnumbered)
        let via_desc = hex_bytes(
            "0660ff0961a1010962150026ff009520750881020963150026ff00952075089102c0",
        );
        let via_cols = parse_descriptor_usage_pages(&via_desc);
        assert!(via_cols.contains(&DescriptorCollection {
            usage_page: 0xFF60,
            report_id: None,
        }));

        // Real 193-byte hidraw2 descriptor from Crush 80 Pro (multi-collection containing 0xFFEF Report ID 5)
        let ota_desc = hex_bytes(
            "05010906a101850105071904297015002501750195788102c0\
             05010980a101850205011981298315002501750195038102950175058101c0\
             050c0901a1018503150026ff1f19002aff1f751095018100c0\
             06efff0900a1018505150026ff00953f750809018102090291020903b102c0\
             05010902a10185060901a10005091901290515002501950575018102950175038101\
             05010930093116008026ff7f75109502810609381581257f750895018106\
             050c0a38021581257f750895018106c0c0",
        );
        let ota_cols = parse_descriptor_usage_pages(&ota_desc);
        assert!(ota_cols.contains(&DescriptorCollection {
            usage_page: 0xFFEF,
            report_id: Some(0x05),
        }));
        assert!(!ota_cols.iter().any(|c| c.usage_page == 0xFF60));

        // Real 37-byte hidraw3 descriptor (0xFF1C vendor lighting) must NOT match VIA or OTA
        let led_desc = hex_bytes(
            "061cff0992a101850419002aff00150026ff007508953f910019002aff00750895078100c0",
        );
        let led_cols = parse_descriptor_usage_pages(&led_desc);
        assert!(!led_cols
            .iter()
            .any(|c| c.usage_page == 0xFF60 || c.usage_page == 0xFFEF));
    }

    #[test]
    fn test_normalize_hidraw_read_via_prepends_zero_and_ota_filters_report_id() {
        // VIA (unnumbered): Linux hidraw reads 32 bytes -> normalize to 33 bytes with leading 0x00
        let mut raw_via = vec![0u8; 32];
        raw_via[0] = 0x08;
        raw_via[3] = 0x42;
        let norm_via = normalize_hidraw_read(&raw_via, None).unwrap();
        assert_eq!(norm_via.len(), 33);
        assert_eq!(norm_via[0], 0x00);
        assert_eq!(norm_via[1], 0x08);
        assert_eq!(norm_via[4], 0x42);

        // OTA (Report ID 0x05): unrelated NKRO keyboard (0x01), consumer (0x03), mouse (0x06) must be discarded!
        assert_eq!(normalize_hidraw_read(&[0x01, 0x00, 0x04], Some(0x05)), None);
        assert_eq!(normalize_hidraw_read(&[0x03, 0xE2, 0x00], Some(0x05)), None);
        assert_eq!(normalize_hidraw_read(&[0x06, 0x00, 0x01], Some(0x05)), None);

        // Matching Report ID 0x05 passes through intact
        let ota_pkt = vec![0x05, 0x01, 0x08, 0x00, 1, 2, 3, 4, 0x26, 0x63, 0x6B, 0x67];
        assert_eq!(normalize_hidraw_read(&ota_pkt, Some(0x05)), Some(ota_pkt));
    }

    #[test]
    fn test_detect_permission_denied_flag() {
        assert!(is_permission_error("HIDRAW_EACCES: /dev/hidraw1"));
        assert!(!is_permission_error("HID 读取超时"));
    }
}
