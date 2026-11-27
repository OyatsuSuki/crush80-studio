//! Pure-Rust native Win32 HID transport backend (SetupAPI + Overlapped ReadFile/WriteFile).

use super::{HidTransport, PID_24G, PID_USB, VID};
use std::mem::{offset_of, size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::*;
use windows_sys::Win32::System::Threading::*;

pub(crate) struct HidMatch {
    path: Vec<u16>,
    pub(crate) pid: u16,
    pub(crate) usage_page: u16,
    input_len: usize,
    output_len: usize,
}

pub(crate) fn is_permission_error(_err: &str) -> bool {
    false
}

pub(crate) fn find_hid_devices(target_usage_page: u16) -> Vec<HidMatch> {
    unsafe {
        let mut hid_guid = zeroed();
        HidD_GetHidGuid(&mut hid_guid);

        let dev_info = SetupDiGetClassDevsW(
            &hid_guid,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        );
        if dev_info == INVALID_HANDLE_VALUE as isize {
            return Vec::new();
        }

        let mut results = Vec::new();
        let mut idx: u32 = 0;
        loop {
            let mut iface_data: SP_DEVICE_INTERFACE_DATA = zeroed();
            iface_data.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(dev_info, null(), &hid_guid, idx, &mut iface_data) == 0 {
                break;
            }
            idx += 1;

            let mut req_size: u32 = 0;
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                null_mut(),
                0,
                &mut req_size,
                null_mut(),
            );
            let min_size = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            if (req_size as usize) < min_size {
                continue;
            }

            // Allocate 4-byte aligned backing storage to satisfy SP_DEVICE_INTERFACE_DETAIL_DATA_W alignment.
            let mut aligned_buf = vec![0u32; (req_size as usize).div_ceil(4)];
            let detail = aligned_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = if size_of::<usize>() == 8 { 8 } else { 6 };

            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                detail,
                req_size,
                null_mut(),
                null_mut(),
            ) == 0
            {
                continue;
            }

            // Bounded extraction of null-terminated UTF-16 path within `req_size`.
            let path_offset = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
            let max_u16 = (req_size as usize).saturating_sub(path_offset) / size_of::<u16>();
            if max_u16 == 0 {
                continue;
            }
            let path_ptr = &(*detail).DevicePath as *const u16;
            let raw_slice = std::slice::from_raw_parts(path_ptr, max_u16);
            let nul_pos = raw_slice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(raw_slice.len());
            let mut path = Vec::with_capacity(nul_pos + 1);
            path.extend_from_slice(&raw_slice[..nul_pos]);
            path.push(0);

            // Query attributes with zero access (works even if exclusively held)
            let h = CreateFileW(
                path.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                continue;
            }

            let mut attrs: HIDD_ATTRIBUTES = zeroed();
            attrs.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
            let ok_attr = HidD_GetAttributes(h, &mut attrs) != 0;

            if ok_attr
                && attrs.VendorID == VID
                && (attrs.ProductID == PID_USB || attrs.ProductID == PID_24G)
            {
                let mut ppd: isize = 0;
                if HidD_GetPreparsedData(h, &mut ppd) != 0 {
                    let mut caps: HIDP_CAPS = zeroed();
                    if HidP_GetCaps(ppd, &mut caps) == HIDP_STATUS_SUCCESS
                        && caps.UsagePage == target_usage_page
                    {
                        results.push(HidMatch {
                            path: path.clone(),
                            pid: attrs.ProductID,
                            usage_page: caps.UsagePage,
                            input_len: caps.InputReportByteLength as usize,
                            output_len: caps.OutputReportByteLength as usize,
                        });
                    }
                    HidD_FreePreparsedData(ppd);
                }
            }
            CloseHandle(h);
        }

        SetupDiDestroyDeviceInfoList(dev_info);
        results
    }
}

pub(crate) struct PlatformHidHandle {
    handle: HANDLE,
    input_len: usize,
    output_len: usize,
}

impl PlatformHidHandle {
    pub(crate) fn open(m: &HidMatch) -> Result<Self, String> {
        unsafe {
            let h = CreateFileW(
                m.path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return Err(format!(
                    "无法打开 HID 接口 (0x{:04X}), GetLastError={}",
                    m.usage_page,
                    GetLastError()
                ));
            }
            Ok(Self {
                handle: h,
                input_len: m.input_len.max(33),
                output_len: m.output_len.max(33),
            })
        }
    }

    pub(crate) fn write_report(&self, data: &[u8]) -> Result<(), String> {
        let mut buf = vec![0u8; self.output_len];
        let copy_len = data.len().min(buf.len());
        buf[..copy_len].copy_from_slice(&data[..copy_len]);

        unsafe {
            let ev = CreateEventW(null(), 1, 0, null());
            if ev.is_null() {
                return Err(format!("创建 HID 写入事件失败: err={}", GetLastError()));
            }
            let mut ov: OVERLAPPED = zeroed();
            ov.hEvent = ev;
            let mut written: u32 = 0;
            let ok = WriteFile(
                self.handle,
                buf.as_ptr(),
                buf.len() as u32,
                &mut written,
                &mut ov,
            );
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    CloseHandle(ev);
                    return Err(format!("HID 写入失败: err={}", err));
                }
                let wait = WaitForSingleObject(ev, 2000);
                if wait != WAIT_OBJECT_0 {
                    // Must wait for cancelled IRP completion before freeing `ov` and `buf`.
                    CancelIoEx(self.handle, &ov);
                    let mut cancelled_bytes: u32 = 0;
                    GetOverlappedResult(self.handle, &ov, &mut cancelled_bytes, 1);
                    CloseHandle(ev);
                    return Err("HID 写入超时".into());
                }
                if GetOverlappedResult(self.handle, &ov, &mut written, 0) == 0 {
                    let ov_err = GetLastError();
                    CloseHandle(ev);
                    return Err(format!("HID 写入结果异常: err={}", ov_err));
                }
            }
            CloseHandle(ev);
            if (written as usize) != buf.len() {
                return Err(format!(
                    "HID 写入不完整: 期望 {} 字节，实际 {}",
                    buf.len(),
                    written
                ));
            }
            Ok(())
        }
    }

    pub(crate) fn read_report(&self, timeout_ms: u32) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; self.input_len];
        unsafe {
            let ev = CreateEventW(null(), 1, 0, null());
            if ev.is_null() {
                return Err(format!("创建 HID 读取事件失败: err={}", GetLastError()));
            }
            let mut ov: OVERLAPPED = zeroed();
            ov.hEvent = ev;
            let mut read_bytes: u32 = 0;
            let ok = ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read_bytes,
                &mut ov,
            );
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    CloseHandle(ev);
                    return Err(format!("HID 读取失败: err={}", err));
                }
                let wait = WaitForSingleObject(ev, timeout_ms);
                if wait != WAIT_OBJECT_0 {
                    // Must wait for cancelled IRP completion before freeing `ov` and `buf`.
                    CancelIoEx(self.handle, &ov);
                    let mut cancelled_bytes: u32 = 0;
                    GetOverlappedResult(self.handle, &ov, &mut cancelled_bytes, 1);
                    CloseHandle(ev);
                    return Err("HID 读取超时".into());
                }
                if GetOverlappedResult(self.handle, &ov, &mut read_bytes, 0) == 0 {
                    let ov_err = GetLastError();
                    CloseHandle(ev);
                    return Err(format!("HID 读取结果异常: err={}", ov_err));
                }
            }
            CloseHandle(ev);
            buf.truncate(read_bytes as usize);
            Ok(buf)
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
        unsafe {
            if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
                CloseHandle(self.handle);
            }
        }
    }
}
