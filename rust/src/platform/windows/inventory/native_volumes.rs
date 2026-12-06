use super::{RawDisk, RawPartition, volume_component_guid};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_DEVICE_NOT_CONNECTED, ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE,
        ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DRIVE, ERROR_INVALID_FUNCTION, ERROR_IO_DEVICE,
        ERROR_MEDIA_CHANGED, ERROR_MORE_DATA, ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_MORE_FILES,
        ERROR_NOT_READY, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
        ERROR_UNRECOGNIZED_VOLUME, HANDLE, INVALID_HANDLE_VALUE,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FindFirstVolumeW,
        FindNextVolumeW, FindVolumeClose, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
        GetVolumePathNamesForVolumeNameW, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
    },
    System::{IO::DeviceIoControl, Ioctl::VOLUME_DISK_EXTENTS},
};

const VOLUME_NAME_LEN: usize = 50;
const MAX_MOUNT_NAMES_LEN: usize = 32_768;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Extent {
    disk: u32,
    offset: u64,
    length: u64,
}

struct Volume {
    extent: Extent,
    guid: String,
    file_system: String,
    aliases: Vec<String>,
}

pub(super) fn verify_extent(disk: u32, partition: &RawPartition, root: &Path) -> Result<()> {
    let guid = root.to_str().context("HotPE 数据卷标识无效。")?;
    let expected = checked_extent(disk, partition.offset, partition.size);
    ensure!(
        partition.volume_guid_root().as_deref() == Some(root)
            && expected.is_some()
            && volume_extent(guid)? == expected,
        "HotPE 数据卷的物理范围已变化。"
    );
    Ok(())
}

pub(super) fn attach(disks: &mut [RawDisk]) -> Result<()> {
    let mut disk_counts = HashMap::new();
    for disk in disks.iter() {
        *disk_counts.entry(disk.number).or_insert(0) += 1;
    }
    let mut partitions = HashMap::new();
    for (disk_index, disk) in disks.iter().enumerate() {
        if disk_counts[&disk.number] != 1 {
            continue;
        }
        for (partition_index, partition) in disk.partitions.iter().enumerate() {
            if let Some(extent) = checked_extent(disk.number, partition.offset, partition.size) {
                insert_unique(&mut partitions, extent, (disk_index, partition_index));
            }
        }
    }
    if partitions.is_empty() {
        return Ok(());
    }

    let mut candidates = HashMap::new();
    for guid in volume_names()? {
        if let Some(extent) = volume_extent(&guid)?
            && partitions.get(&extent).is_some_and(Option::is_some)
        {
            insert_unique(&mut candidates, extent, guid);
        }
    }

    let mut volumes = Vec::new();
    let mut alias_extents = HashMap::new();
    for (extent, guid) in candidates
        .into_iter()
        .filter_map(|(extent, guid)| guid.map(|guid| (extent, guid)))
    {
        let file_system = file_system(&guid)?;
        let mut aliases = mount_names(&guid)?;
        // A format or removal between enumeration and the Mount Manager queries can
        // invalidate the original extent. Check the identity again before publishing it.
        if volume_extent(&guid)? != Some(extent) {
            continue;
        }
        aliases.retain(|alias| mount_guid(alias).as_deref() == Some(&guid));
        for alias in &aliases {
            insert_unique(&mut alias_extents, alias.to_ascii_lowercase(), extent);
        }
        volumes.push(Volume {
            extent,
            guid,
            file_system,
            aliases,
        });
    }

    for volume in volumes {
        let Some(&(disk_index, partition_index)) =
            partitions.get(&volume.extent).and_then(Option::as_ref)
        else {
            continue;
        };
        let mut aliases = volume.aliases;
        aliases.retain(|alias| {
            alias_extents.get(&alias.to_ascii_lowercase()) == Some(&Some(volume.extent))
                && mount_guid(alias).as_deref() == Some(&volume.guid)
        });
        let partition = &mut disks[disk_index].partitions[partition_index];
        partition.letter = sole_drive_letter(&aliases);
        partition.volume_path = volume.guid;
        partition.access_paths = aliases;
        partition.file_system = volume.file_system;
    }
    Ok(())
}

// An exact identifier is usable only when it occurs once in this snapshot.
fn insert_unique<K: Eq + std::hash::Hash, V>(
    entries: &mut HashMap<K, Option<V>>,
    key: K,
    value: V,
) {
    entries
        .entry(key)
        .and_modify(|current| *current = None)
        .or_insert(Some(value));
}

fn checked_extent(disk: u32, offset: u64, length: u64) -> Option<Extent> {
    offset.checked_add(length)?;
    (length > 0).then_some(Extent {
        disk,
        offset,
        length,
    })
}

struct VolumeSearch(HANDLE);

impl Drop for VolumeSearch {
    fn drop(&mut self) {
        // SAFETY: The handle was returned by FindFirstVolumeW and is closed once.
        unsafe { FindVolumeClose(self.0) };
    }
}

fn volume_names() -> Result<Vec<String>> {
    let mut name = [0_u16; VOLUME_NAME_LEN];
    // SAFETY: The buffer is writable and its capacity is provided in UTF-16 units.
    let handle = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if handle == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        if has_code(&error, ERROR_NO_MORE_FILES) {
            return Ok(Vec::new());
        }
        return Err(error).context("无法枚举 Windows 卷");
    }
    let search = VolumeSearch(handle);
    let mut volumes = Vec::new();
    loop {
        if let Some(guid) = canonical_volume_name(&name) {
            volumes.push(guid);
        }
        name.fill(0);
        // SAFETY: The volume search is open and the buffer is writable.
        if unsafe { FindNextVolumeW(search.0, name.as_mut_ptr(), name.len() as u32) } == 0 {
            let error = io::Error::last_os_error();
            if !has_code(&error, ERROR_NO_MORE_FILES) {
                return Err(error).context("无法继续枚举 Windows 卷");
            }
            break;
        }
    }
    volumes.sort_unstable();
    volumes.dedup();
    Ok(volumes)
}

fn canonical_volume_name(name: &[u16]) -> Option<String> {
    let end = name.iter().position(|&unit| unit == 0)?;
    let path = String::from_utf16(&name[..end]).ok()?;
    let component = path.strip_prefix(r"\\?\")?.strip_suffix('\\')?;
    let guid = volume_component_guid(component)?;
    Some(format!(r"\\?\Volume{{{}}}\", guid.to_ascii_lowercase()))
}

fn wide_path(path: &str) -> Vec<u16> {
    path.encode_utf16().chain([0]).collect()
}

fn volume_extent(guid: &str) -> Result<Option<Extent>> {
    let device = wide_path(guid.trim_end_matches('\\'));
    // SAFETY: The device path is NUL-terminated. No data or write access is requested.
    let handle = unsafe {
        CreateFileW(
            device.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        if unavailable_volume(&error) {
            return Ok(None);
        }
        return Err(error).with_context(|| format!("无法打开 Windows 卷 {guid}"));
    }
    // SAFETY: CreateFileW succeeded and transferred ownership of the handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut extents = VOLUME_DISK_EXTENTS::default();
    let mut size = 0;
    // SAFETY: This read-only IOCTL uses no input buffer and the output has space for one extent.
    let success = unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            null(),
            0,
            std::ptr::from_mut(&mut extents).cast(),
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            &mut size,
            null_mut(),
        )
    };
    if success == 0 {
        let error = io::Error::last_os_error();
        // A spanned volume does not establish a single partition association.
        if unavailable_volume(&error)
            || has_code(&error, ERROR_MORE_DATA)
            || has_code(&error, ERROR_INSUFFICIENT_BUFFER)
        {
            return Ok(None);
        }
        return Err(error).with_context(|| format!("无法读取 Windows 卷 {guid} 的磁盘范围"));
    }
    Ok(single_extent(&extents, size))
}

fn single_extent(extents: &VOLUME_DISK_EXTENTS, size: u32) -> Option<Extent> {
    if size as usize != size_of::<VOLUME_DISK_EXTENTS>() || extents.NumberOfDiskExtents != 1 {
        return None;
    }
    let extent = extents.Extents[0];
    checked_extent(
        extent.DiskNumber,
        u64::try_from(extent.StartingOffset).ok()?,
        u64::try_from(extent.ExtentLength).ok()?,
    )
}

fn unavailable_volume(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        matches!(
            code as u32,
            ERROR_ACCESS_DENIED
                | ERROR_DEVICE_NOT_CONNECTED
                | ERROR_FILE_NOT_FOUND
                | ERROR_GEN_FAILURE
                | ERROR_INVALID_DRIVE
                | ERROR_INVALID_FUNCTION
                | ERROR_IO_DEVICE
                | ERROR_MEDIA_CHANGED
                | ERROR_NO_MEDIA_IN_DRIVE
                | ERROR_NOT_READY
                | ERROR_NOT_SUPPORTED
                | ERROR_PATH_NOT_FOUND
                | ERROR_SHARING_VIOLATION
                | ERROR_UNRECOGNIZED_VOLUME
        )
    })
}

fn has_code(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

fn file_system(guid: &str) -> Result<String> {
    let name = wide_path(guid);
    let mut system = [0_u16; 64];
    // SAFETY: The root path is NUL-terminated and the optional outputs are null.
    let success = unsafe {
        GetVolumeInformationW(
            name.as_ptr(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            system.as_mut_ptr(),
            system.len() as u32,
        )
    };
    if success == 0 {
        let error = io::Error::last_os_error();
        if unavailable_volume(&error) {
            // For RAW, offline, encrypted or hidden volumes no filesystem is inferred.
            return Ok(String::new());
        }
        return Err(error).with_context(|| format!("无法读取 Windows 卷 {guid} 的文件系统"));
    }
    let end = system
        .iter()
        .position(|&unit| unit == 0)
        .context("卷文件系统名称未终止")?;
    String::from_utf16(&system[..end]).context("卷文件系统名称编码无效")
}

fn mount_names(guid: &str) -> Result<Vec<String>> {
    let name = wide_path(guid);
    let mut buffer = vec![u16::MAX; 256];
    loop {
        let mut size = 0;
        // SAFETY: The name is NUL-terminated and the output count is in UTF-16 units.
        let success = unsafe {
            GetVolumePathNamesForVolumeNameW(
                name.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                &mut size,
            )
        };
        if success != 0 {
            let data = buffer
                .get(..size as usize)
                .context("卷挂载路径返回长度无效")?;
            return parse_mount_names(data);
        }
        let error = io::Error::last_os_error();
        if unavailable_volume(&error) {
            return Ok(Vec::new());
        }
        if !has_code(&error, ERROR_MORE_DATA) {
            return Err(error).with_context(|| format!("无法枚举 Windows 卷 {guid} 的挂载路径"));
        }
        let size = size as usize;
        if size <= buffer.len() || size > MAX_MOUNT_NAMES_LEN {
            return Ok(Vec::new());
        }
        buffer.resize(size, u16::MAX);
    }
}

fn parse_mount_names(mut data: &[u16]) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    if !data.is_empty() {
        loop {
            let end = data
                .iter()
                .position(|&unit| unit == 0)
                .context("卷挂载路径未终止")?;
            let (entry, remaining) = data.split_at(end);
            data = &remaining[1..];
            if entry.is_empty() {
                ensure!(data.iter().all(|&unit| unit == 0), "卷挂载路径多字符串无效");
                break;
            }
            if let Ok(path) = String::from_utf16(entry)
                && is_drive_path(&path)
            {
                paths.push(path);
            }
        }
    }
    paths.sort_unstable_by_key(|path| path.to_ascii_lowercase());
    paths.dedup_by(|right, left| right.eq_ignore_ascii_case(left));
    Ok(paths)
}

fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic())
        && path.ends_with('\\')
}

fn mount_guid(path: &str) -> Option<String> {
    let path = wide_path(path);
    let mut name = [0_u16; VOLUME_NAME_LEN];
    // SAFETY: The path is NUL-terminated and the buffer is writable.
    let success = unsafe {
        GetVolumeNameForVolumeMountPointW(path.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    (success != 0)
        .then(|| canonical_volume_name(&name))
        .flatten()
}

fn sole_drive_letter(aliases: &[String]) -> String {
    let mut letters = aliases.iter().filter(|path| path.len() == 3);
    match (letters.next(), letters.next()) {
        (Some(path), None) => path[..1].to_ascii_uppercase(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_exactly_one_complete_partition_extent() {
        let mut extents = VOLUME_DISK_EXTENTS {
            NumberOfDiskExtents: 1,
            ..Default::default()
        };
        extents.Extents[0].DiskNumber = 7;
        extents.Extents[0].StartingOffset = 1_048_576;
        extents.Extents[0].ExtentLength = 8_388_608;
        let size = size_of::<VOLUME_DISK_EXTENTS>() as u32;
        let expected = Extent {
            disk: 7,
            offset: 1_048_576,
            length: 8_388_608,
        };
        assert_eq!(single_extent(&extents, size), Some(expected));
        assert_eq!(single_extent(&extents, size - 1), None);
        extents.NumberOfDiskExtents = 2;
        assert_eq!(single_extent(&extents, size), None);
        extents.NumberOfDiskExtents = 1;
        extents.Extents[0].StartingOffset = -1;
        assert_eq!(single_extent(&extents, size), None);

        let mut map = HashMap::new();
        insert_unique(&mut map, expected, 1);
        assert_eq!(map[&expected], Some(1));
        insert_unique(&mut map, expected, 2);
        insert_unique(&mut map, expected, 3);
        assert_eq!(map[&expected], None);
    }

    #[test]
    fn parses_only_terminated_drive_roots_and_folder_paths() {
        let data = "e:\\\0E:\\\0C:\\Mounted\\USB\\\0\\\\host\\share\\\0G:\\MissingSlash\0\0";
        let paths = parse_mount_names(&data.encode_utf16().collect::<Vec<_>>()).unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], "C:\\Mounted\\USB\\");
        assert_eq!(sole_drive_letter(&paths), "E");
        assert_eq!(sole_drive_letter(&["E:\\".into(), "F:\\".into()]), "");
        assert!(parse_mount_names(&wide_path("E:\\")).is_err());
        assert!(parse_mount_names(&[0, 0]).unwrap().is_empty());
    }

    #[test]
    fn verifies_the_volume_guid_namespace() {
        let expected = r"\\?\Volume{12345678-abcd-4321-abcd-123456789abc}\";
        assert_eq!(
            canonical_volume_name(&wide_path(&expected.to_ascii_uppercase())).as_deref(),
            Some(expected)
        );
        assert_eq!(canonical_volume_name(&wide_path(r"E:\")), None);
        assert_eq!(
            canonical_volume_name(&wide_path(expected.trim_end_matches('\\'))),
            None
        );
    }
}
