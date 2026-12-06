#[cfg(windows)]
use super::native_disks::visit_disk_interfaces;
#[cfg(windows)]
use anyhow::bail;
use anyhow::{Context, Result, ensure};
#[cfg(windows)]
use std::mem::size_of_val;
#[cfg(windows)]
use windows_sys::Win32::{
    Devices::DeviceAndDriverInstallation::{
        CM_DRP_LOCATION_PATHS, CM_DRP_SERVICE, CM_Get_DevNode_Registry_PropertyW,
        CM_Get_Device_IDW, CM_Get_Parent, CR_SUCCESS,
    },
    System::Registry::{REG_MULTI_SZ, REG_SZ},
};

pub(super) struct DiskRoute {
    pub number: u32,
    pub pnp_id: String,
    pub path: String,
    pub route: String,
}

#[cfg(windows)]
pub(super) fn usb_routes() -> Result<Vec<DiskRoute>> {
    let mut result = Vec::new();
    visit_disk_interfaces(|disk| {
        let Some(usb) = nearest_usb_device(disk.device_node)? else {
            return Ok(());
        };
        let routes = location_paths(usb)
            .with_context(|| format!("无法验证 USB 磁盘 {} 的位置", disk.pnp_id))?;
        let (number, path) = disk.route_identity()?;
        // Shared locations are kept as separate observations, including disks on separate LUNs.
        for route in routes {
            result.push(DiskRoute {
                number,
                pnp_id: disk.pnp_id.clone(),
                path: path.clone(),
                route,
            });
        }
        Ok(())
    })?;
    Ok(result)
}

#[cfg(windows)]
fn nearest_usb_device(mut node: u32) -> Result<Option<u32>> {
    for _ in 0..64 {
        let mut name = [0_u16; 1_024];
        // SAFETY: The identifier output buffer is writable and its length is in UTF-16 units.
        let status = unsafe { CM_Get_Device_IDW(node, name.as_mut_ptr(), name.len() as u32, 0) };
        ensure!(
            status == CR_SUCCESS,
            "无法读取 USB 拓扑设备标识（{status:#x}）。"
        );
        let end = name
            .iter()
            .position(|&unit| unit == 0)
            .context("USB 拓扑设备标识未终止。")?;
        let id = String::from_utf16(&name[..end]).context("USB 拓扑设备标识编码无效。")?;
        if id.eq_ignore_ascii_case(r"HTREE\ROOT\0") {
            return Ok(None);
        }
        if is_usb_device(&id) {
            require_usb_storage_service(node)?;
            return Ok(Some(node));
        }
        let mut parent = 0;
        // SAFETY: Configuration Manager writes the live parent device instance to parent.
        let status = unsafe { CM_Get_Parent(&mut parent, node, 0) };
        ensure!(
            status == CR_SUCCESS && parent != node,
            "无法核对磁盘的 PnP 上级设备（{status:#x}）。"
        );
        node = parent;
    }
    bail!("磁盘的 PnP 拓扑深度超出范围。")
}

#[cfg(windows)]
fn require_usb_storage_service(node: u32) -> Result<()> {
    let mut data = [u16::MAX; 256];
    let data = property(node, CM_DRP_SERVICE, REG_SZ, &mut data)?;
    let name = data
        .strip_suffix(&[0])
        .context("USB 设备服务名称未终止。")?;
    let service = String::from_utf16(name).context("USB 设备服务名称编码无效。")?;
    ensure!(
        service.eq_ignore_ascii_case("USBSTOR") || service.eq_ignore_ascii_case("UASPStor"),
        "USB 设备未使用可验证的存储服务。"
    );
    Ok(())
}

fn is_usb_device(id: &str) -> bool {
    let id = id.to_ascii_uppercase();
    let Some((hardware, instance)) = id
        .strip_prefix(r"USB\VID_")
        .and_then(|value| value.split_once('\\'))
    else {
        return false;
    };
    let Some((vendor, hardware)) = hardware.split_once("&PID_") else {
        return false;
    };
    let product = hardware.split('&').next().unwrap_or_default();
    !instance.is_empty() && fixed_hex(vendor, 4) && fixed_hex(product, 4)
}

#[cfg(windows)]
fn location_paths(node: u32) -> Result<Vec<String>> {
    let mut data = [u16::MAX; 8_192];
    parse_locations(property(
        node,
        CM_DRP_LOCATION_PATHS,
        REG_MULTI_SZ,
        &mut data,
    )?)
}

#[cfg(windows)]
fn property(node: u32, key: u32, expected_kind: u32, data: &mut [u16]) -> Result<&[u16]> {
    let mut length = size_of_val(data) as u32;
    let mut kind = 0;
    // SAFETY: Both scalar outputs and the bounded UTF-16 property buffer are writable.
    let status = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            node,
            key,
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut length,
            0,
        )
    };
    ensure!(
        status == CR_SUCCESS && kind == expected_kind,
        "无法读取 USB 设备属性 {key}（{status:#x}）。"
    );
    let length = length as usize;
    ensure!(
        length <= size_of_val(data) && length.is_multiple_of(2),
        "USB 设备属性长度无效。"
    );
    Ok(&data[..length / 2])
}

fn parse_locations(mut paths: &[u16]) -> Result<Vec<String>> {
    let mut routes = Vec::new();
    loop {
        let end = paths
            .iter()
            .position(|&unit| unit == 0)
            .context("USB 设备位置路径未终止。")?;
        let (entry, rest) = paths.split_at(end);
        paths = &rest[1..];
        if entry.is_empty() {
            ensure!(
                paths.iter().all(|&unit| unit == 0),
                "USB 设备位置路径格式无效。"
            );
            break;
        }
        let path = String::from_utf16(entry).context("USB 设备位置路径编码无效。")?;
        if let Some(route) = canonical_route(&path) {
            routes.push(route);
        }
    }
    ensure!(!routes.is_empty(), "找不到 USB 设备的 PCI 端口路径。");
    Ok(routes)
}

fn canonical_route(raw: &str) -> Option<String> {
    let path = raw.to_ascii_uppercase();
    let mut nodes = path.split('#').peekable();
    numeric_node(nodes.next()?, "PCIROOT(", u32::MAX)?;
    let mut bridge_count = 0;
    while let Some(node) = nodes.next_if(|node| node.starts_with("PCI(")) {
        let address = node.strip_prefix("PCI(")?.strip_suffix(')')?;
        if !fixed_hex(address, 4)
            || u8::from_str_radix(&address[..2], 16).ok()? > 31
            || u8::from_str_radix(&address[2..], 16).ok()? > 7
        {
            return None;
        }
        bridge_count += 1;
    }
    if bridge_count == 0 {
        return None;
    }
    numeric_node(nodes.next()?, "USBROOT(", u32::from(u8::MAX))?;
    if numeric_node(nodes.next()?, "USB(", u32::from(u8::MAX))? == 0 {
        return None;
    }
    while let Some(node) = nodes.next_if(|node| node.starts_with("USB(")) {
        if numeric_node(node, "USB(", u32::from(u8::MAX))? == 0 {
            return None;
        }
    }
    if let Some(interface) = nodes.next() {
        numeric_node(interface, "USBMI(", u32::from(u8::MAX))?;
    }
    nodes.next().is_none().then_some(path)
}

fn numeric_node(node: &str, kind: &str, max: u32) -> Option<u32> {
    let value = node.strip_prefix(kind)?.strip_suffix(')')?;
    if value.is_empty() || value.len() > 8 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let number = u32::from_str_radix(value, 16).ok()?;
    (number <= max).then_some(number)
}

fn fixed_hex(value: &str, width: usize) -> bool {
    value.len() == width && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_an_actual_usb_device_over_the_usb_storage_namespace_or_hub() {
        assert!(is_usb_device(r"USB\VID_46F4&PID_0001\HPQABOOT01"));
        assert!(is_usb_device(r"usb\vid_46f4&pid_0001&mi_00\6&2c3d&0&0000"));
        assert!(!is_usb_device(r"USBSTOR\DISK&VEN_QEMU\HPQABOOT01&0"));
        assert!(!is_usb_device(r"USB\ROOT_HUB30\4&16740021&0&0"));
        assert!(!is_usb_device(r"PCI\VEN_1B36&DEV_000D\3&13c0b0c5&0&18"));
    }

    #[test]
    fn keeps_complete_usb_routes_distinct_from_hubs_and_interfaces() {
        const DIRECT: &str = "PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(1)";
        assert_eq!(
            canonical_route(&DIRECT.to_ascii_lowercase()).as_deref(),
            Some(DIRECT)
        );
        for suffix in ["#USB(2)", "#USBMI(0)"] {
            let longer = format!("{DIRECT}{suffix}");
            assert_eq!(canonical_route(&longer).as_deref(), Some(longer.as_str()));
        }
        for invalid in [
            "PCIROOT(0)#PCI(0300)#USBROOT(0)",
            "PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(0)",
            "PCIROOT(0)#PCI(0320)#USBROOT(0)#USB(1)",
            "PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(1)#VENDOR(0)",
            "ACPI(_SB_)#ACPI(PCI0)#ACPI(S18_)#USBROOT(0)#USB(1)",
        ] {
            assert!(canonical_route(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn keeps_duplicate_routes_visible_and_requires_a_terminated_property() {
        const DIRECT: &str = "PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(1)";
        let both = format!("{DIRECT}\0ACPI(_SB_)#ACPI(PCI0)#USBROOT(0)#USB(1)\0{DIRECT}\0\0");
        assert_eq!(
            parse_locations(&both.encode_utf16().collect::<Vec<_>>()).unwrap(),
            [DIRECT, DIRECT]
        );
        assert!(
            parse_locations(&format!("{DIRECT}\0").encode_utf16().collect::<Vec<_>>()).is_err()
        );
        assert!(parse_locations(&[0, 0]).is_err());
    }
}
