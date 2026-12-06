use anyhow::{Context, Result, ensure};
use std::fmt::Write as _;

const MAX_BOOT_OPTION_BYTES: usize = 64 * 1024;
const MAX_PCI_HOPS: usize = 16;

fn direct_usb_route(option: &[u8]) -> Result<String> {
    let [a, b, c, d, low, high, description_and_paths @ ..] = option else {
        anyhow::bail!("UEFI 启动项不完整。");
    };
    let attributes = u32::from_le_bytes([*a, *b, *c, *d]);
    const ACTIVE: u32 = 1;
    const HIDDEN: u32 = 8;
    ensure!(
        attributes & ACTIVE != 0 && attributes & !(ACTIVE | HIDDEN) == 0,
        "无法确认活动的 UEFI 启动项。"
    );
    let path_length = usize::from(u16::from_le_bytes([*low, *high]));
    let description_length = description_and_paths
        .as_chunks::<2>()
        .0
        .iter()
        .position(|unit| *unit == [0, 0])
        .context("UEFI 启动项描述未结束。")?;
    let path_start = (description_length + 1) * 2;
    // OptionalData follows the declared path list. The firmware can use it as
    // opaque load options, so it contributes no device path nodes.
    let mut path = description_and_paths
        .get(path_start..path_start + path_length)
        .context("UEFI 启动项设备路径长度无效。")?;

    let root = take_node(&mut path)?;
    ensure!(
        matches!(
            root,
            [0x02, 0x01, 12, 0, 0xd0, 0x41, 0x03 | 0x08, 0x0a, 0, 0, 0, 0]
        ),
        "无法将 UEFI ACPI 根设备映射到唯一的 Windows PCI 根。"
    );
    let mut route = String::from("PCIROOT(0)");
    let mut hops = 0;
    while path.starts_with(&[0x01, 0x01]) {
        let [0x01, 0x01, 6, 0, function, device] = take_node(&mut path)? else {
            anyhow::bail!("UEFI PCI 节点长度无效。");
        };
        hops += 1;
        ensure!(
            *function <= 7 && *device <= 31 && hops <= MAX_PCI_HOPS,
            "UEFI PCI 路径无效。"
        );
        write!(&mut route, "#PCI({device:02X}{function:02X})")?;
    }
    ensure!(hops != 0, "UEFI USB 启动路径缺少 PCI 控制器。");

    let [0x03, 0x05, 6, 0, port, 0] = take_node(&mut path)? else {
        anyhow::bail!("UEFI 启动路径无法确认直连 USB 接口。");
    };
    let port = port.checked_add(1).context("UEFI USB 端口编号无效。")?;
    ensure!(
        path == [0x7f, 0xff, 4, 0],
        "UEFI USB 启动路径包含其他设备或实例。"
    );
    write!(&mut route, "#USBROOT(0)#USB({port})")?;
    Ok(route)
}

fn take_node<'a>(path: &mut &'a [u8]) -> Result<&'a [u8]> {
    let [_, _, low, high, ..] = *path else {
        anyhow::bail!("UEFI 设备路径节点不完整。");
    };
    let length = usize::from(u16::from_le_bytes([*low, *high]));
    ensure!(length >= 4, "UEFI 设备路径节点长度无效。");
    let (node, remaining) = path
        .split_at_checked(length)
        .context("UEFI 设备路径节点超出范围。")?;
    *path = remaining;
    Ok(node)
}

fn stable_boot_option(mut read: impl FnMut(&str, &mut [u8]) -> Result<usize>) -> Result<Vec<u8>> {
    let current = boot_current(&mut read)?;
    let name = format!("Boot{current:04X}");
    let first = boot_option(&mut read, &name)?;
    ensure!(
        boot_current(&mut read)? == current,
        "UEFI 当前启动项已变化。"
    );
    let second = boot_option(&mut read, &name)?;
    ensure!(
        boot_current(&mut read)? == current && first == second,
        "UEFI 当前启动项已变化。"
    );
    Ok(first)
}

fn boot_current(read: &mut impl FnMut(&str, &mut [u8]) -> Result<usize>) -> Result<u16> {
    let mut data = [0; 2];
    ensure!(
        read("BootCurrent", &mut data)? == data.len(),
        "UEFI BootCurrent 长度无效。"
    );
    Ok(u16::from_le_bytes(data))
}

fn boot_option(
    read: &mut impl FnMut(&str, &mut [u8]) -> Result<usize>,
    name: &str,
) -> Result<Vec<u8>> {
    let mut data = vec![0; MAX_BOOT_OPTION_BYTES];
    let length = read(name, &mut data)?;
    ensure!((8..=data.len()).contains(&length), "UEFI 启动项长度无效。");
    data.truncate(length);
    Ok(data)
}

#[cfg(windows)]
pub(super) fn current_route() -> Result<String> {
    direct_usb_route(&windows::current_boot_option()?)
}

#[cfg(windows)]
mod windows {
    use super::{Context, Result, ensure, stable_boot_option};
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        ERROR_NO_TOKEN, ERROR_SUCCESS, GetLastError, SetLastError,
    };
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, DuplicateTokenEx, LookupPrivilegeValueW, RevertToSelf,
        SE_PRIVILEGE_ENABLED, SecurityImpersonation, TOKEN_ADJUST_PRIVILEGES, TOKEN_DUPLICATE,
        TOKEN_IMPERSONATE, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenImpersonation,
    };
    use windows_sys::Win32::System::SystemInformation::{FirmwareTypeUefi, GetFirmwareType};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken, SetThreadToken,
    };
    use windows_sys::Win32::System::WindowsProgramming::GetFirmwareEnvironmentVariableW;

    pub(super) fn current_boot_option() -> Result<Vec<u8>> {
        let mut firmware = 0;
        // SAFETY: firmware is writable storage for GetFirmwareType.
        ensure!(
            unsafe { GetFirmwareType(&mut firmware) } != 0 && firmware == FirmwareTypeUefi,
            "无法确认当前 Windows 使用 UEFI 启动。"
        );
        let mut caller_token = null_mut();
        // SAFETY: The current thread pseudo-handle is valid and caller_token is writable.
        let impersonating =
            unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut caller_token) };
        if impersonating != 0 {
            // SAFETY: OpenThreadToken returned a new, owned handle.
            drop(unsafe { OwnedHandle::from_raw_handle(caller_token) });
            anyhow::bail!("当前线程已有模拟令牌，无法读取 UEFI 启动路径。");
        }
        if unsafe { GetLastError() } != ERROR_NO_TOKEN {
            return Err(io::Error::last_os_error()).context("无法检查当前线程的安全令牌。");
        }
        // The privilege belongs only to a short-lived worker's duplicate token.
        // Even if its firmware query panics, the worker exits with that token.
        std::thread::Builder::new()
            .name("HotPE UEFI boot read".into())
            .spawn(read_on_worker)
            .context("无法启动 UEFI 读取线程。")?
            .join()
            .map_err(|_| anyhow::anyhow!("UEFI 读取线程意外退出。"))?
    }

    fn read_on_worker() -> Result<Vec<u8>> {
        let mut raw = null_mut();
        // SAFETY: The current process pseudo-handle is valid and raw is writable.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE, &mut raw) } == 0 {
            return Err(io::Error::last_os_error()).context("无法读取进程安全令牌。");
        }
        // SAFETY: OpenProcessToken returned a new, owned handle.
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut duplicate = null_mut();
        // SAFETY: process is live, the optional attributes are null, and duplicate is writable.
        if unsafe {
            DuplicateTokenEx(
                process.as_raw_handle(),
                TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES | TOKEN_IMPERSONATE,
                null(),
                SecurityImpersonation,
                TokenImpersonation,
                &mut duplicate,
            )
        } == 0
        {
            return Err(io::Error::last_os_error()).context("无法创建 UEFI 读取线程令牌。");
        }
        // SAFETY: DuplicateTokenEx returned a new, owned handle.
        let token = unsafe { OwnedHandle::from_raw_handle(duplicate) };
        let mut privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        let name: Vec<u16> = "SeSystemEnvironmentPrivilege"
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: name is terminated and the privilege identifier is writable.
        if unsafe {
            LookupPrivilegeValueW(null(), name.as_ptr(), &mut privileges.Privileges[0].Luid)
        } == 0
        {
            return Err(io::Error::last_os_error()).context("无法查找 UEFI 读取权限。");
        }
        privileges.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        // SAFETY: Only the worker's private token is adjusted. No previous-state buffer is requested.
        let (adjusted, status) = unsafe {
            SetLastError(ERROR_SUCCESS);
            let adjusted = AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &privileges,
                0,
                null_mut(),
                null_mut(),
            );
            (adjusted, GetLastError())
        };
        if adjusted == 0 || status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32))
                .context("当前帐户没有 UEFI 读取权限。");
        }
        // SAFETY: A null thread pointer selects this worker, and token is a live impersonation token.
        if unsafe { SetThreadToken(null(), token.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error()).context("无法设置 UEFI 读取线程令牌。");
        }
        let result = stable_boot_option(read_firmware_variable);
        // SAFETY: This call only clears the current worker's impersonation token.
        if unsafe { RevertToSelf() } == 0 {
            return Err(io::Error::last_os_error()).context("无法释放 UEFI 读取线程令牌。");
        }
        result
    }

    fn read_firmware_variable(name: &str, data: &mut [u8]) -> Result<usize> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let global: Vec<u16> = "{8BE4DF61-93CA-11D2-AA0D-00E098032B8C}"
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: Both strings are terminated and the writable capacity is given in bytes.
        let read = unsafe {
            GetFirmwareEnvironmentVariableW(
                name.as_ptr(),
                global.as_ptr(),
                data.as_mut_ptr().cast(),
                data.len() as u32,
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error()).context("无法读取 UEFI 启动变量。");
        }
        Ok(read as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ACPI PNP0A03 UID 0 / PCI device 3 function 0 / USB port 0 interface 0 / EndEntire.
    const DIRECT: &[u8] = b"\x02\x01\x0c\x00\xd0\x41\x03\x0a\x00\x00\x00\x00\
        \x01\x01\x06\x00\x00\x03\x03\x05\x06\x00\x00\x00\x7f\xff\x04\x00";
    const ROUTE: &str = "PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(1)";

    fn option(path: &[u8]) -> Vec<u8> {
        let mut option = 1_u32.to_le_bytes().to_vec();
        option.extend((path.len() as u16).to_le_bytes());
        option.extend(b"U\0S\0B\0\0\0");
        option.extend(path);
        option.extend([0x88; 16]);
        option
    }

    #[test]
    fn direct_efi_usb_route_matches_windows_location_path() {
        assert_eq!(direct_usb_route(&option(DIRECT)).unwrap(), ROUTE);
        let mut path = DIRECT.to_vec();
        path[6] = 0x08; // PCIe ACPI root HID, still UID 0.
        path[22] = 254;
        path.splice(18..18, [1, 1, 6, 0, 7, 0x1a]);
        assert_eq!(
            direct_usb_route(&option(&path)).unwrap(),
            "PCIROOT(0)#PCI(0300)#PCI(1A07)#USBROOT(0)#USB(255)"
        );
    }

    #[test]
    fn direct_efi_usb_route_rejects_invalid_or_indirect_device_paths() {
        for (offset, bad) in [
            (2, 11),
            (6, 4),
            (8, 1),
            (14, 3),
            (16, 8),
            (17, 32),
            (19, 1),
            (22, 255),
            (23, 1),
            (25, 1),
        ] {
            let mut path = DIRECT.to_vec();
            path[offset] = bad;
            assert!(
                direct_usb_route(&option(&path)).is_err(),
                "path byte {offset}"
            );
        }

        let mut chain = DIRECT.to_vec();
        chain.splice(24..24, [4, 4, 8, 0, b'x', 0, 0, 0]); // EFI FilePath node.
        assert!(direct_usb_route(&option(&chain)).is_err());
        let mut hub = DIRECT.to_vec();
        hub.splice(24..24, [3, 5, 6, 0, 1, 0]);
        assert!(direct_usb_route(&option(&hub)).is_err());
        let mut multiple = DIRECT.to_vec();
        multiple[25] = 1;
        multiple.extend(DIRECT);
        assert!(direct_usb_route(&option(&multiple)).is_err());
        let mut no_pci = DIRECT.to_vec();
        no_pci.drain(12..18);
        assert!(direct_usb_route(&option(&no_pci)).is_err());
    }

    #[test]
    fn efi_load_option_requires_active_boot_attributes_and_complete_bounds() {
        let mut disabled = option(DIRECT);
        disabled[0] = 0;
        assert!(direct_usb_route(&disabled).is_err());
        let mut application = option(DIRECT);
        application[1] = 1;
        assert!(direct_usb_route(&application).is_err());
        let mut too_large = option(DIRECT);
        too_large[5] = 1;
        assert!(direct_usb_route(&too_large).is_err());
        assert!(direct_usb_route(&option(DIRECT)[..40]).is_err());
        assert!(direct_usb_route(b"\x01\x00\x00\x00\x1c\x00U\x00").is_err());
    }

    #[test]
    fn efi_boot_reads_recheck_current_and_all_load_option_bytes() {
        let first = option(DIRECT);
        let replay = |last_current: [u8; 2], second: &[u8]| {
            let mut reads = [
                ("BootCurrent", &[1, 0][..]),
                ("Boot0001", first.as_slice()),
                ("BootCurrent", &[1, 0][..]),
                ("Boot0001", second),
                ("BootCurrent", &last_current[..]),
            ]
            .into_iter();
            let result = stable_boot_option(|name, data| {
                let (expected, value) = reads.next().unwrap();
                assert_eq!(name, expected);
                data[..value.len()].copy_from_slice(value);
                Ok(value.len())
            });
            assert!(reads.next().is_none());
            result
        };
        assert_eq!(replay([1, 0], &first).unwrap(), first);
        assert!(replay([2, 0], &first).is_err());
        let mut changed = first.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(replay([1, 0], &changed).is_err());
        assert!(stable_boot_option(|_, _| Ok(1)).is_err());
    }
}
