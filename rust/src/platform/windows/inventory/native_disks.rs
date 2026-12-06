use super::{RawDisk, RawPartition};
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashSet;
use std::ffi::c_void;
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW,
    SetupDiGetDeviceInterfaceDetailW,
};
use windows_sys::Win32::Foundation::{
    ERROR_DEVICE_NOT_CONNECTED, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA,
    ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_MORE_ITEMS, ERROR_NOT_READY, GENERIC_READ,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_DEVICE_DISK, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DISK_ATTRIBUTE_OFFLINE, DISK_ATTRIBUTE_READ_ONLY, DISK_GEOMETRY_EX,
    DRIVE_LAYOUT_INFORMATION_EX, GET_DISK_ATTRIBUTES, GUID_DEVINTERFACE_DISK,
    IOCTL_DISK_GET_DISK_ATTRIBUTES, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_IS_WRITABLE, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    IOCTL_STORAGE_QUERY_PROPERTY, PARTITION_INFORMATION_EX, PARTITION_INFORMATION_GPT,
    PARTITION_INFORMATION_MBR, PARTITION_STYLE_GPT, PARTITION_STYLE_MBR, PARTITION_STYLE_RAW,
    PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER,
    STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
};

const MAX_METADATA_BYTES: usize = 1024 * 1024;

struct DeviceList(HDEVINFO);

impl Drop for DeviceList {
    fn drop(&mut self) {
        // SAFETY: This value owns the device information set returned by SetupAPI.
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

pub(super) fn read() -> Result<Vec<RawDisk>> {
    let mut disks = Vec::new();
    let mut numbers = HashSet::new();
    for_each_interface(|devices, interface| {
        let disk = match read_disk(devices, interface) {
            Ok(disk) => disk,
            Err(error) if unavailable_device(&error) => return Ok(()),
            Err(error) => return Err(error),
        };
        ensure!(numbers.insert(disk.number), "Windows 原生磁盘编号不唯一。");
        disks.push(disk);
        Ok(())
    })?;
    disks.sort_unstable_by_key(|disk: &RawDisk| disk.number);
    Ok(disks)
}

fn for_each_interface(
    mut visit: impl FnMut(&DeviceList, &SP_DEVICE_INTERFACE_DATA) -> Result<()>,
) -> Result<()> {
    // SAFETY: The class GUID is valid, and the optional enumerator and window are null.
    let devices = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_DISK,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if devices == INVALID_HANDLE_VALUE as HDEVINFO {
        return Err(io::Error::last_os_error()).context("无法枚举当前磁盘设备。");
    }
    let devices = DeviceList(devices);
    for index in 0..u32::MAX {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: The device information set remains live and interface is writable.
        if unsafe {
            SetupDiEnumDeviceInterfaces(
                devices.0,
                null(),
                &GUID_DEVINTERFACE_DISK,
                index,
                &mut interface,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                return Ok(());
            }
            return Err(error).context("Windows 磁盘设备清单不完整。");
        }
        visit(&devices, &interface)?;
    }
    bail!("Windows 原生磁盘设备数量超出范围。")
}

fn unavailable_device(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .and_then(io::Error::raw_os_error)
        .is_some_and(|code| {
            matches!(
                code as u32,
                ERROR_NOT_READY | ERROR_NO_MEDIA_IN_DRIVE | ERROR_DEVICE_NOT_CONNECTED
            )
        })
}

fn read_disk(devices: &DeviceList, interface: &SP_DEVICE_INTERFACE_DATA) -> Result<RawDisk> {
    let DiskInterface { path, pnp_id, .. } = interface_identity(devices, interface)?;
    let handle = open_metadata(&path, GENERIC_READ)
        .or_else(|_| open_metadata(&path, 0))
        .context("无法读取磁盘设备的元数据。")?;
    let number = interface_disk_number(&handle)?;

    let mut disk = RawDisk {
        number,
        path: wide_string(&path).context("磁盘接口路径无效。")?,
        pnp_id,
        read_only: true,
        ..RawDisk::default()
    };
    let descriptor_query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    if let Ok(data) = query(
        &handle,
        IOCTL_STORAGE_QUERY_PROPERTY,
        Some(&descriptor_query),
    ) && let Some(descriptor) = descriptor(data.as_bytes())
    {
        disk.bus = descriptor.bus.to_string();
        disk.name = [descriptor.vendor, descriptor.product]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        disk.storage_serial = descriptor.serial.unwrap_or_default().to_owned();
    }

    disk.size = query(&handle, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None)
        .ok()
        .and_then(|data| signed_size(data.as_bytes(), offset_of!(DISK_GEOMETRY_EX, DiskSize)))
        .filter(|size| *size > 0)
        .unwrap_or_default();
    if disk.size == 0 {
        disk.storage_serial.clear();
        return Ok(disk);
    }

    let attributes = query(&handle, IOCTL_DISK_GET_DISK_ATTRIBUTES, None)
        .ok()
        .and_then(|data| uint64(data.as_bytes(), offset_of!(GET_DISK_ATTRIBUTES, Attributes)));
    if let Some(attributes) = attributes {
        disk.offline = attributes & DISK_ATTRIBUTE_OFFLINE != 0;
        disk.read_only = attributes & DISK_ATTRIBUTE_READ_ONLY != 0 || !is_writable(&handle);
    }
    if let Ok(data) = query(&handle, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, None)
        && let Some((style, partitions)) = disk_layout(data.as_bytes(), disk.size)
    {
        disk.style = style.to_owned();
        disk.partitions = partitions;
    } else {
        disk.read_only = true;
    }
    Ok(disk)
}

pub(super) struct DiskInterface {
    path: Vec<u16>,
    pub pnp_id: String,
    pub device_node: u32,
}

impl DiskInterface {
    pub(super) fn route_identity(&self) -> Result<(u32, String)> {
        ensure!(!self.pnp_id.is_empty(), "无法核对 USB 磁盘的 PnP 实例。");
        let handle = open_metadata(&self.path, 0).context("无法读取 USB 磁盘的原生编号。")?;
        let number = interface_disk_number(&handle)?;
        let path = wide_string(&self.path).context("磁盘接口路径无效。")?;
        Ok((number, path))
    }
}

pub(super) fn visit_disk_interfaces(
    mut visit: impl FnMut(DiskInterface) -> Result<()>,
) -> Result<()> {
    for_each_interface(|devices, interface| visit(interface_identity(devices, interface)?))
}

fn interface_disk_number(handle: &OwnedHandle) -> Result<u32> {
    let data =
        query(handle, IOCTL_STORAGE_GET_DEVICE_NUMBER, None).context("无法验证原生磁盘编号。")?;
    disk_number(data.as_bytes()).context("原生磁盘编号无效。")
}

fn interface_identity(
    devices: &DeviceList,
    interface: &SP_DEVICE_INTERFACE_DATA,
) -> Result<DiskInterface> {
    let mut needed = 0;
    // SAFETY: SetupAPI writes the required size when given no detail buffer.
    let sized = unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            devices.0,
            interface,
            null_mut(),
            0,
            &mut needed,
            null_mut(),
        )
    };
    let error = io::Error::last_os_error();
    ensure!(
        sized == 0 && error.raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER as i32),
        "无法确定 Windows 磁盘接口路径大小：{error}。"
    );
    let needed = needed as usize;
    ensure!(
        (size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>()..=MAX_METADATA_BYTES).contains(&needed),
        "Windows 磁盘接口路径大小无效。"
    );
    let mut buffer = Output::new(needed);
    let detail = buffer
        .words
        .as_mut_ptr()
        .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    let mut instance = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    // SAFETY: The detail buffer is aligned, initialized, and large enough for its header.
    unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
    // SAFETY: Both output buffers are writable and the detail capacity was reported by SetupAPI.
    if unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            devices.0,
            interface,
            detail,
            needed as u32,
            null_mut(),
            &mut instance,
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("无法读取 Windows 磁盘接口路径。");
    }
    let start = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
    let path = buffer.as_bytes()[start..]
        .chunks_exact(2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]));
    let mut path: Vec<u16> = path.take_while(|unit| *unit != 0).collect();
    ensure!(
        !path.is_empty() && (path.len() + 1) * size_of::<u16>() <= needed - start,
        "Windows 磁盘接口路径不完整。"
    );
    path.push(0);

    let mut identifier = [0_u16; 1024];
    // SAFETY: instance describes the same interface and identifier holds 1024 UTF-16 code units.
    let ok = unsafe {
        SetupDiGetDeviceInstanceIdW(
            devices.0,
            &instance,
            identifier.as_mut_ptr(),
            identifier.len() as u32,
            null_mut(),
        )
    };
    let pnp_id = if ok != 0 {
        wide_string(&identifier).unwrap_or_default()
    } else {
        String::new()
    };
    Ok(DiskInterface {
        path,
        pnp_id,
        device_node: instance.DevInst,
    })
}

fn wide_string(bytes: &[u16]) -> Option<String> {
    let end = bytes.iter().position(|unit| *unit == 0)?;
    String::from_utf16(&bytes[..end]).ok()
}

fn open_metadata(path: &[u16], access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: path is a terminated SetupAPI device interface and receives at most GENERIC_READ.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful CreateFileW handle is new and uniquely owned.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn is_writable(device: &OwnedHandle) -> bool {
    let mut returned = 0;
    // SAFETY: This status query takes no buffers and does not change disk contents or attributes.
    unsafe {
        DeviceIoControl(
            device.as_raw_handle(),
            IOCTL_DISK_IS_WRITABLE,
            null(),
            0,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        ) != 0
    }
}

struct Output {
    words: Vec<u64>,
    length: usize,
}

impl Output {
    fn new(length: usize) -> Self {
        Self {
            words: vec![0; length.div_ceil(size_of::<u64>())],
            length,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        // SAFETY: words are initialized, and length is at most the allocated byte count.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast(), self.length) }
    }
}

fn query(
    device: &OwnedHandle,
    code: u32,
    input: Option<&STORAGE_PROPERTY_QUERY>,
) -> io::Result<Output> {
    let (input, size) = input.map_or((null(), 0), |input| {
        (
            (input as *const STORAGE_PROPERTY_QUERY).cast::<c_void>(),
            size_of_val(input) as u32,
        )
    });
    let mut capacity = 4096;
    loop {
        let mut output = Output::new(capacity);
        let mut returned = 0;
        // SAFETY: These read-only queries have a live read/query handle and sized, aligned buffers.
        if unsafe {
            DeviceIoControl(
                device.as_raw_handle(),
                code,
                input,
                size,
                output.words.as_mut_ptr().cast(),
                capacity as u32,
                &mut returned,
                null_mut(),
            )
        } != 0
        {
            output.length = returned as usize;
            if output.length > capacity {
                return Err(io::ErrorKind::InvalidData.into());
            }
            return Ok(output);
        }
        let error = io::Error::last_os_error();
        if capacity == MAX_METADATA_BYTES
            || !matches!(error.raw_os_error(), Some(raw) if raw == ERROR_MORE_DATA as i32 || raw == ERROR_INSUFFICIENT_BUFFER as i32)
        {
            return Err(error);
        }
        capacity *= 2;
    }
}

fn disk_number(bytes: &[u8]) -> Option<u32> {
    let kind = uint32(bytes, offset_of!(STORAGE_DEVICE_NUMBER, DeviceType))?;
    let number = uint32(bytes, offset_of!(STORAGE_DEVICE_NUMBER, DeviceNumber))?;
    let partition = uint32(bytes, offset_of!(STORAGE_DEVICE_NUMBER, PartitionNumber))?;
    (kind == FILE_DEVICE_DISK && number != u32::MAX && (partition == 0 || partition == u32::MAX))
        .then_some(number)
}

struct Descriptor<'a> {
    bus: u32,
    serial: Option<&'a str>,
    vendor: Option<&'a str>,
    product: Option<&'a str>,
}

fn descriptor(bytes: &[u8]) -> Option<Descriptor<'_>> {
    let size = uint32(bytes, offset_of!(STORAGE_DEVICE_DESCRIPTOR, Size))? as usize;
    let tail = offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawDeviceProperties);
    let bytes = bytes.get(..size)?;
    if bytes.len() < tail {
        return None;
    }
    let text = |field| {
        let offset = uint32(bytes, field)? as usize;
        let value = (offset >= tail).then(|| bytes.get(offset..)).flatten()?;
        let length = value.iter().position(|byte| *byte == 0)?;
        let value = &value[..length];
        if !value.iter().all(|byte| (b' '..=b'~').contains(byte)) {
            return None;
        }
        let value = std::str::from_utf8(value).ok()?.trim();
        (!value.is_empty()).then_some(value)
    };
    let serial = text(offset_of!(STORAGE_DEVICE_DESCRIPTOR, SerialNumberOffset)).filter(|value| {
        !value.bytes().all(|byte| byte == b'0')
            && !["unknown", "none", "n/a", "default", "not applicable"]
                .iter()
                .any(|placeholder| value.eq_ignore_ascii_case(placeholder))
    });
    Some(Descriptor {
        bus: uint32(bytes, offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType))?,
        serial,
        vendor: text(offset_of!(STORAGE_DEVICE_DESCRIPTOR, VendorIdOffset)),
        product: text(offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset)),
    })
}

fn disk_layout(bytes: &[u8], disk_size: u64) -> Option<(&'static str, Vec<RawPartition>)> {
    let style = uint32(
        bytes,
        offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionStyle),
    )? as i32;
    let count = uint32(
        bytes,
        offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionCount),
    )? as usize;
    let header = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry);
    let record_size = size_of::<PARTITION_INFORMATION_EX>();
    let end = header.checked_add(count.checked_mul(record_size)?)?;
    let records = bytes.get(header..end)?.chunks_exact(record_size);

    let mut partitions = Vec::new();
    let mut numbers = HashSet::new();
    for record in records {
        let number = uint32(
            record,
            offset_of!(PARTITION_INFORMATION_EX, PartitionNumber),
        )?;
        let offset = signed_size(record, offset_of!(PARTITION_INFORMATION_EX, StartingOffset))?;
        let size = signed_size(
            record,
            offset_of!(PARTITION_INFORMATION_EX, PartitionLength),
        )?;
        if number == 0 && size == 0 {
            continue;
        }
        if number == 0
            || size == 0
            || offset.checked_add(size)? > disk_size
            || !numbers.insert(number)
        {
            return None;
        }
        if uint32(record, offset_of!(PARTITION_INFORMATION_EX, PartitionStyle))? as i32 != style {
            return None;
        }
        let fields = &record[offset_of!(PARTITION_INFORMATION_EX, Anonymous)..];
        let mut partition = RawPartition {
            number,
            offset,
            size,
            ..Default::default()
        };
        match style {
            PARTITION_STYLE_MBR => {
                partition.mbr_type =
                    *fields.get(offset_of!(PARTITION_INFORMATION_MBR, PartitionType))?;
                partition.active =
                    *fields.get(offset_of!(PARTITION_INFORMATION_MBR, BootIndicator))? != 0;
                if partition.mbr_type == 0 {
                    return None;
                }
            }
            PARTITION_STYLE_GPT => {
                partition.gpt_type =
                    guid(fields, offset_of!(PARTITION_INFORMATION_GPT, PartitionType))?;
                partition.partition_guid =
                    guid(fields, offset_of!(PARTITION_INFORMATION_GPT, PartitionId))?;
            }
            _ => return None,
        }
        partitions.push(partition);
    }

    if style == PARTITION_STYLE_RAW && partitions.is_empty() {
        return Some(("RAW", partitions));
    }
    if style == PARTITION_STYLE_MBR
        && matches!(partitions.as_slice(), [only] if only.number == 1 && only.offset == 0
            && only.size == disk_size && only.mbr_type == 0x04 && !only.active)
    {
        // Windows can report an unpartitioned removable disk as one synthesized MBR record.
        // A whole-disk record at offset zero is never a partition for volume association.
        return Some(("RAW", Vec::new()));
    }
    partitions.sort_unstable_by_key(|partition| partition.offset);
    if partitions.iter().any(|part| part.offset == 0)
        || partitions
            .windows(2)
            .any(|pair| pair[0].offset + pair[0].size > pair[1].offset)
    {
        return None;
    }
    match style {
        PARTITION_STYLE_MBR => Some(("MBR", partitions)),
        PARTITION_STYLE_GPT => Some(("GPT", partitions)),
        _ => None,
    }
}

fn uint32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn uint64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn signed_size(bytes: &[u8], offset: usize) -> Option<u64> {
    let value = i64::from_le_bytes(bytes.get(offset..offset + 8)?.try_into().ok()?);
    u64::try_from(value).ok()
}

fn guid(bytes: &[u8], offset: usize) -> Option<String> {
    let data = bytes.get(offset..offset + 16)?;
    if data.iter().all(|byte| *byte == 0) {
        return None;
    }
    let a = uint32(data, 0)?;
    let b = u16::from_le_bytes([data[4], data[5]]);
    let c = u16::from_le_bytes([data[6], data[7]]);
    Some(format!(
        "{a:08x}-{b:04x}-{c:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        data[8], data[9], data[10], data[11], data[12], data[13], data[14], data[15]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_uint32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_int64(bytes: &mut [u8], offset: usize, value: i64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn layout_with_one_partition(style: i32, offset: i64, size: i64) -> Vec<u8> {
        let header = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry);
        let mut bytes = vec![0; header + size_of::<PARTITION_INFORMATION_EX>()];
        write_uint32(
            &mut bytes,
            offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionStyle),
            style as u32,
        );
        write_uint32(
            &mut bytes,
            offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionCount),
            1,
        );
        let partition = &mut bytes[header..];
        write_uint32(
            partition,
            offset_of!(PARTITION_INFORMATION_EX, PartitionStyle),
            style as u32,
        );
        write_uint32(
            partition,
            offset_of!(PARTITION_INFORMATION_EX, PartitionNumber),
            1,
        );
        write_int64(
            partition,
            offset_of!(PARTITION_INFORMATION_EX, StartingOffset),
            offset,
        );
        write_int64(
            partition,
            offset_of!(PARTITION_INFORMATION_EX, PartitionLength),
            size,
        );
        bytes
    }

    const PARTITION_FIELDS: usize = offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry)
        + offset_of!(PARTITION_INFORMATION_EX, Anonymous);

    #[test]
    fn native_mbr_superfloppy_record_is_never_a_partition() {
        const SIZE: i64 = 3072 * 1024 * 1024;
        let partition_type =
            PARTITION_FIELDS + offset_of!(PARTITION_INFORMATION_MBR, PartitionType);
        let mut bytes = layout_with_one_partition(PARTITION_STYLE_MBR, 0, SIZE);
        bytes[partition_type] = 0x04;
        let (style, partitions) = disk_layout(&bytes, SIZE as u64).unwrap();
        assert_eq!(style, "RAW");
        assert!(partitions.is_empty());

        bytes[PARTITION_FIELDS + offset_of!(PARTITION_INFORMATION_MBR, BootIndicator)] = 1;
        assert!(disk_layout(&bytes, SIZE as u64).is_none());
        let offset = 1024 * 1024;
        let mut bytes = layout_with_one_partition(PARTITION_STYLE_MBR, offset, SIZE - offset);
        bytes[partition_type] = 0xef;
        bytes[PARTITION_FIELDS + offset_of!(PARTITION_INFORMATION_MBR, BootIndicator)] = 1;
        let (style, partitions) = disk_layout(&bytes, SIZE as u64).unwrap();
        assert_eq!(style, "MBR");
        assert_eq!(partitions[0].offset, offset as u64);
        assert_eq!(partitions[0].mbr_type, 0xef);
        assert!(partitions[0].active);
        assert!(disk_layout(&bytes[..bytes.len() - 1], SIZE as u64).is_none());
        assert!(disk_layout(&bytes, SIZE as u64 - 1).is_none());
    }

    #[test]
    fn native_gpt_preserves_partition_identity_separately_from_its_type() {
        let mut bytes =
            layout_with_one_partition(PARTITION_STYLE_GPT, 1024 * 1024, 32 * 1024 * 1024);
        let kind = PARTITION_FIELDS + offset_of!(PARTITION_INFORMATION_GPT, PartitionType);
        let id = PARTITION_FIELDS + offset_of!(PARTITION_INFORMATION_GPT, PartitionId);
        bytes[kind..kind + 16].copy_from_slice(&[
            0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e,
            0xc9, 0x3b,
        ]);
        assert!(disk_layout(&bytes, 64 * 1024 * 1024).is_none());
        bytes[id..id + 16].copy_from_slice(&[
            0x78, 0x56, 0x34, 0x12, 0xbc, 0x9a, 0xf0, 0xde, 0x12, 0x34, 0x56, 0x78, 0x90, 0xab,
            0xcd, 0xef,
        ]);
        let (style, entries) = disk_layout(&bytes, 64 * 1024 * 1024).unwrap();
        assert_eq!(style, "GPT");
        assert_eq!(entries[0].gpt_type, "c12a7328-f81f-11d2-ba4b-00a0c93ec93b");
        assert_eq!(
            entries[0].partition_guid,
            "12345678-9abc-def0-1234-567890abcdef"
        );
    }

    #[test]
    fn native_descriptor_requires_an_independent_valid_serial() {
        let tail = offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawDeviceProperties);
        let serial_offset = offset_of!(STORAGE_DEVICE_DESCRIPTOR, SerialNumberOffset);
        let mut bytes = vec![0; tail];
        bytes.extend_from_slice(b" HPQAREMOVABLE01 \0");
        let size = bytes.len();
        write_uint32(
            &mut bytes,
            offset_of!(STORAGE_DEVICE_DESCRIPTOR, Size),
            size as u32,
        );
        write_uint32(
            &mut bytes,
            offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType),
            7,
        );
        write_uint32(&mut bytes, serial_offset, tail as u32);
        assert_eq!(descriptor(&bytes).unwrap().serial, Some("HPQAREMOVABLE01"));
        write_uint32(&mut bytes, serial_offset, 0);
        assert!(descriptor(&bytes).unwrap().serial.is_none());
        write_uint32(&mut bytes, serial_offset, (tail - 1) as u32);
        assert!(descriptor(&bytes).unwrap().serial.is_none());
        write_uint32(&mut bytes, serial_offset, tail as u32);
        bytes[tail..size - 1].fill(b'0');
        assert!(descriptor(&bytes).unwrap().serial.is_none());
        bytes[tail..].fill(b'A');
        assert!(descriptor(&bytes).unwrap().serial.is_none());
        assert!(descriptor(&bytes[..size - 1]).is_none());
    }

    #[test]
    fn only_an_absent_device_or_medium_is_skippable() {
        for code in [
            ERROR_NOT_READY,
            ERROR_NO_MEDIA_IN_DRIVE,
            ERROR_DEVICE_NOT_CONNECTED,
        ] {
            let error =
                anyhow::Error::new(io::Error::from_raw_os_error(code as i32)).context("disk");
            assert!(unavailable_device(&error));
        }
        let denied = anyhow::Error::new(io::Error::from_raw_os_error(5)).context("disk");
        assert!(!unavailable_device(&denied));
        assert!(!unavailable_device(&anyhow::anyhow!("invalid disk number")));
    }
}
