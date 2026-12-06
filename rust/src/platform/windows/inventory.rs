#[cfg(windows)]
mod native_disks;
#[cfg(any(windows, test))]
mod native_routes;
#[cfg(windows)]
mod native_volumes;
#[cfg(any(windows, test))]
mod uefi_usb;

use super::{Machine, run};
use crate::local::read_pe_install;
use crate::platform::{Drive, Inventory};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};

const STORAGE_SNAPSHOT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$physical = @{}
try {
    Get-CimInstance -ClassName Win32_DiskDrive | ForEach-Object {
        $physical[[int]$_.Index] = $_
    }
} catch {
    # Keep Storage discovery available and discard incomplete CIM identities.
    $physical.Clear()
}
$partitions = @(Get-Partition)
$disks = @(Get-Disk | ForEach-Object {
    $disk = $_
    $hw = $physical[[int]$disk.Number]
    $items = @($partitions | Where-Object { $_.DiskNumber -eq $disk.Number } | ForEach-Object {
        $part = $_
        $volume = $part | Get-Volume -ErrorAction SilentlyContinue | Select-Object -First 1
        [ordered]@{
            number = [uint32]$part.PartitionNumber
            letter = [string]$part.DriveLetter
            accessPaths = @($part.AccessPaths | Where-Object { $_ })
            volumePath = [string]$volume.Path
            fileSystem = if ($volume.FileSystem) { [string]$volume.FileSystem } else { [string]$volume.FileSystemType }
            mbrType = [int]$part.MbrType
            gptType = [string]$part.GptType
            partitionGuid = [string]$part.Guid
            active = [bool]$part.IsActive
            offset = [uint64]$part.Offset
            size = [uint64]$part.Size
        }
    })
    [ordered]@{
        number = [uint32]$disk.Number
        name = [string]$disk.FriendlyName
        manufacturerModel = [string]$hw.Model
        path = [string]$disk.Path
        serial = [string]$hw.SerialNumber
        storageSerial = [string]$disk.SerialNumber
        pnpId = [string]$hw.PNPDeviceID
        bus = [string]$disk.BusType
        size = [uint64]$disk.Size
        readOnly = [bool]$disk.IsReadOnly
        offline = [bool]$disk.IsOffline
        system = [bool]($disk.IsSystem -or $disk.IsBoot)
        style = switch ([string]$disk.PartitionStyle) { '0' { 'RAW' }; '1' { 'MBR' }; '2' { 'GPT' }; default { [string]$disk.PartitionStyle } }
        partitions = $items
    }
})
ConvertTo-Json -InputObject $disks -Depth 6 -Compress
"#;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum InventorySource {
    #[default]
    Storage,
    Native,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct RawDisk {
    pub number: u32,
    name: String,
    manufacturer_model: String,
    path: String,
    serial: String,
    storage_serial: String,
    pnp_id: String,
    bus: String,
    pub size: u64,
    read_only: bool,
    offline: bool,
    system: bool,
    pub style: String,
    pub partitions: Vec<RawPartition>,
    #[serde(skip)]
    source: InventorySource,
    #[serde(skip)]
    native_boot_verified: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct RawPartition {
    pub number: u32,
    letter: String,
    access_paths: Vec<String>,
    volume_path: String,
    #[serde(deserialize_with = "deserialize_file_system")]
    pub file_system: String,
    pub mbr_type: u8,
    pub gpt_type: String,
    pub partition_guid: String,
    pub active: bool,
    pub offset: u64,
    pub size: u64,
}

fn deserialize_file_system<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    // The Storage provider's FileSystemType fallback is a UInt16 enumeration.
    Ok(match value.as_str() {
        "6" => "FAT32".into(),
        "14" => "NTFS".into(),
        _ => value,
    })
}

impl RawPartition {
    pub fn drive_letter(&self) -> Option<char> {
        let letter = self.letter.as_bytes();
        if letter.len() == 1 && letter[0].is_ascii_alphabetic() {
            Some(char::from(letter[0].to_ascii_uppercase()))
        } else {
            None
        }
    }

    pub fn root(&self) -> Option<PathBuf> {
        self.drive_letter()
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
    }

    pub fn volume_roots(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.root().into_iter().chain(
            self.access_paths
                .iter()
                .chain(std::iter::once(&self.volume_path))
                .filter(|path| is_volume_path(path))
                .map(PathBuf::from),
        )
    }

    pub(super) fn volume_guid_root(&self) -> Option<PathBuf> {
        let reported_paths = std::iter::once(&self.volume_path)
            .filter(|path| !path.is_empty())
            .chain(self.access_paths.iter().filter(|path| {
                path.strip_prefix(r"\\?\")
                    .and_then(|component| component.get(..6))
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Volume"))
            }));
        let mut selected: Option<&str> = None;
        for path in reported_paths {
            let component = path.strip_prefix(r"\\?\")?;
            let component = component.strip_suffix('\\').unwrap_or(component);
            let guid = volume_component_guid(component)?;
            if selected.is_some_and(|prior| !prior.eq_ignore_ascii_case(guid)) {
                return None;
            }
            selected.get_or_insert(guid);
        }
        selected.map(|guid| PathBuf::from(format!(r"\\?\Volume{{{}}}\", guid.to_ascii_lowercase())))
    }

    pub fn is_fat32(&self) -> bool {
        let name = self.file_system.trim();
        name.eq_ignore_ascii_case("FAT32") || name.eq_ignore_ascii_case("FAT32LBA")
    }

    pub fn is_exfat(&self) -> bool {
        self.file_system.trim().eq_ignore_ascii_case("exFAT")
    }
}

fn is_volume_path(path: &str) -> bool {
    path.strip_prefix(r"\\?\")
        .and_then(|path| path.strip_suffix('\\'))
        .is_some_and(is_volume_component)
}

fn is_volume_component(component: &str) -> bool {
    volume_component_guid(component).is_some()
}

fn volume_component_guid(component: &str) -> Option<&str> {
    let (prefix, suffix) = component.split_at_checked(7)?;
    let guid = suffix.strip_suffix('}')?;
    (prefix.eq_ignore_ascii_case("Volume{") && valid_guid(guid)).then_some(guid)
}

pub(super) fn valid_guid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

impl RawDisk {
    fn is_usb(&self) -> bool {
        self.bus.eq_ignore_ascii_case("USB") || self.bus == "7"
    }

    fn hardware_identity(&self) -> Option<String> {
        let id = self.pnp_id.trim();
        let serial = nonempty(&self.serial).or_else(|| nonempty(&self.storage_serial));
        match (id.is_empty(), self.path.trim().is_empty(), serial) {
            (false, false, Some(serial)) => {
                // The disk signature/partition style is deliberately excluded. It
                // changes when DiskPart repartitions the same physical USB drive.
                let source = match self.source {
                    InventorySource::Storage => "",
                    InventorySource::Native => "win32/",
                };
                Some(format!(
                    "{source}{:?}/{:?}/{:?}/{}",
                    id.to_ascii_uppercase(),
                    serial.to_ascii_uppercase(),
                    self.path.trim().to_ascii_uppercase(),
                    self.size,
                ))
            }
            _ => None,
        }
    }

    fn ui_id(&self) -> String {
        match self.hardware_identity() {
            Some(id) => format!("disk-{}/{id}", self.number),
            None if self.source == InventorySource::Native => {
                format!("disk-{}:win32-unverified", self.number)
            }
            None => format!("disk-{}:unverified", self.number),
        }
    }

    fn boot_source_allows_usb_write(&self) -> bool {
        self.source == InventorySource::Storage || self.native_boot_verified
    }

    fn is_system(&self, system_root: &Path) -> bool {
        self.system
            || self
                .partitions
                .iter()
                .any(|part| part.root().as_deref() == Some(system_root))
    }

    fn contains_path(&self, path: &Path) -> bool {
        self.partitions.iter().any(|part| {
            part.root()
                .is_some_and(|root| path_is_under_windows_root(path, &root.to_string_lossy()))
                || part
                    .access_paths
                    .iter()
                    .chain(std::iter::once(&part.volume_path))
                    .any(|root| path_is_under_windows_root(path, root))
        })
    }

    fn describe(
        &self,
        system_root: &Path,
        root: Option<PathBuf>,
        version: Option<String>,
    ) -> Drive {
        let name = nonempty(&self.name)
            .or_else(|| nonempty(&self.manufacturer_model))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("磁盘 {}", self.number));
        let disk_id = self.ui_id();
        Drive {
            id: disk_id.clone(),
            disk_id,
            hardware_identity: self.hardware_identity(),
            disk_number: self.number,
            name,
            size_bytes: self.size,
            size_label: size_label(self.size),
            is_usb: self.is_usb(),
            is_system: self.is_system(system_root),
            identity_verified: self.hardware_identity().is_some(),
            usb_write_blocked: self.is_usb()
                && (self.read_only || self.offline || !self.boot_source_allows_usb_write()),
            mounted_roots: self
                .partitions
                .iter()
                .filter_map(RawPartition::root)
                .collect(),
            root,
            volume_guid_root: None,
            pe_version: version,
        }
    }
}

fn nonempty(value: &str) -> Option<&str> {
    let value = value.trim_matches([' ', '\0']);
    (!value.is_empty()).then_some(value)
}

fn size_label(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub(super) fn snapshot(machine: &Machine<'_>) -> Result<Vec<RawDisk>> {
    let storage = storage_snapshot(machine);
    #[cfg(windows)]
    let storage = storage.or_else(|error| {
        native_snapshot().with_context(|| format!("Windows Storage 清单不可用：{error:#}"))
    });
    storage
}

fn storage_snapshot(machine: &Machine<'_>) -> Result<Vec<RawDisk>> {
    let output = run(machine
        .system_tool("WindowsPowerShell/v1.0/powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            STORAGE_SNAPSHOT,
        ]))
    .context("无法读取 Windows 磁盘和分区信息。")?;
    parse_snapshot(&output.stdout)
}

#[cfg(windows)]
fn native_snapshot() -> Result<Vec<RawDisk>> {
    checked_native_snapshot(native_disks::read, |disks| {
        native_volumes::attach(disks)?;
        observe_native_boot(disks);
        Ok(())
    })
}

#[cfg(windows)]
fn read_winpe_boot_registry() -> Option<(String, String, String)> {
    Some((
        winpe_registry_string("PEBootType")?,
        winpe_registry_string("PEBootRamdiskSourceDrive")?,
        winpe_registry_string("SystemBootDevice")?,
    ))
}

#[cfg(windows)]
fn observe_native_boot(disks: &mut [RawDisk]) {
    let Some(registry) = read_winpe_boot_registry() else {
        return;
    };
    let boot_disk = |disks: &[RawDisk]| {
        winpe_boot_disk_index(
            disks,
            &registry.0,
            &registry.1,
            &registry.2,
            resolve_windows_volume,
        )
    };
    let Some(boot) = boot_disk(disks) else {
        return;
    };
    disks[boot].system = true;
    let Ok(firmware_route) = uefi_usb::current_route() else {
        return;
    };
    let Ok(windows_routes) = native_routes::usb_routes() else {
        return;
    };
    if read_winpe_boot_registry().as_ref() == Some(&registry) && boot_disk(disks) == Some(boot) {
        apply_verified_native_usb_scope(disks, boot, &firmware_route, &windows_routes);
    }
}

#[cfg(any(windows, test))]
fn apply_verified_native_usb_scope(
    disks: &mut [RawDisk],
    boot: usize,
    firmware_route: &str,
    windows_routes: &[native_routes::DiskRoute],
) {
    for disk in disks.iter_mut() {
        disk.native_boot_verified = false;
    }
    let Some(boot_disk) = disks.get(boot).filter(|disk| disk.system && disk.is_usb()) else {
        return;
    };
    let route_for = |disk: &RawDisk| {
        let mut matches = windows_routes
            .iter()
            .filter(|row| row.number == disk.number);
        let route = matches.next()?;
        if matches.next().is_some()
            || disk.hardware_identity().is_none()
            || !route.path.eq_ignore_ascii_case(&disk.path)
            || !route.pnp_id.eq_ignore_ascii_case(&disk.pnp_id)
        {
            return None;
        }
        Some(route.route.as_str())
    };
    if route_for(boot_disk) != Some(firmware_route)
        || windows_routes.len() != disks.iter().filter(|disk| disk.is_usb()).count()
        || windows_routes.iter().enumerate().any(|(index, row)| {
            windows_routes[..index]
                .iter()
                .any(|prior| prior.route == row.route)
        })
        || disks
            .iter()
            .filter(|disk| disk.is_usb())
            .any(|disk| route_for(disk).is_none())
    {
        return;
    }

    // A hub or composite device on the same USB branch can expose multiple disks.
    let boot_branch = format!("{firmware_route}#");
    for disk in disks.iter_mut().filter(|disk| disk.is_usb()) {
        let Some(route) = route_for(disk) else {
            continue;
        };
        disk.native_boot_verified =
            !disk.system && route != firmware_route && !route.starts_with(&boot_branch);
    }
}

#[cfg(windows)]
fn winpe_registry_string(name: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };

    let key: Vec<u16> = r"SYSTEM\CurrentControlSet\Control"
        .encode_utf16()
        .chain([0])
        .collect();
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut data = [0_u16; 128];
    let mut size = std::mem::size_of_val(&data) as u32;
    let mut kind = 0;
    // SAFETY: key and name are terminated, and size is the writable byte capacity of data.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS || kind != REG_SZ || !size.is_multiple_of(2) {
        return None;
    }
    let (terminator, text) = data.get(..size as usize / 2)?.split_last()?;
    if *terminator != 0 || text.contains(&0) {
        return None;
    }
    String::from_utf16(text).ok()
}

#[cfg(any(windows, test))]
fn winpe_boot_disk_index(
    disks: &[RawDisk],
    boot_type: &str,
    source: &str,
    system_boot_device: &str,
    resolve: impl FnOnce(&Path) -> Result<(PathBuf, PathBuf)>,
) -> Option<usize> {
    if !boot_type.eq_ignore_ascii_case("Ramdisk:SourceIdentified")
        || !system_boot_device.eq_ignore_ascii_case("ramdisk(0)")
    {
        return None;
    }
    let letter = exact_drive_root_letter(source)?;
    let (mount, volume) = resolve(Path::new(source)).ok()?;
    let mount = mount.to_str()?;
    if exact_drive_root_letter(mount.strip_prefix(r"\\?\").unwrap_or(mount)) != Some(letter) {
        return None;
    }
    let (index, partition) = unique_volume_partition(disks, &volume)?;
    if partition.drive_letter() != Some(letter) {
        return None;
    }
    let number = disks[index].number;
    (disks.iter().filter(|disk| disk.number == number).count() == 1
        && disks
            .iter()
            .flat_map(|disk| &disk.partitions)
            .filter(|partition| partition.drive_letter() == Some(letter))
            .count()
            == 1)
        .then_some(index)
}

#[cfg(any(windows, test))]
fn unique_volume_partition<'a>(
    disks: &'a [RawDisk],
    volume: &Path,
) -> Option<(usize, &'a RawPartition)> {
    let volume = volume.to_str().filter(|volume| is_volume_path(volume))?;
    let mut candidates = disks
        .iter()
        .enumerate()
        .flat_map(|(index, disk)| {
            disk.partitions
                .iter()
                .map(move |partition| (index, partition))
        })
        .filter(|(_, partition)| {
            partition.volume_guid_root().is_some_and(|root| {
                root.to_str()
                    .is_some_and(|guid| guid.eq_ignore_ascii_case(volume))
            })
        });
    let result = candidates.next()?;
    candidates.next().is_none().then_some(result)
}

#[cfg(any(windows, test))]
fn exact_drive_root_letter(root: &str) -> Option<char> {
    match root.as_bytes() {
        [letter, b':', b'\\'] if letter.is_ascii_alphabetic() => {
            Some(char::from(letter.to_ascii_uppercase()))
        }
        _ => None,
    }
}

#[cfg(any(windows, test))]
fn checked_native_snapshot(
    mut read_disks: impl FnMut() -> Result<Vec<RawDisk>>,
    attach_volumes: impl FnOnce(&mut [RawDisk]) -> Result<()>,
) -> Result<Vec<RawDisk>> {
    let before = read_disks().context("无法通过 Win32 读取磁盘和分区信息。")?;
    let mut disks = before.clone();
    attach_volumes(&mut disks).context("无法通过 Win32 核对 Windows 卷信息。")?;
    // The volume extents identify a disk number. Hotplug can reuse that number
    // even when the replacement partition has the same offset and length.
    let after = read_disks().context("无法通过 Win32 复核磁盘和分区信息。")?;
    ensure!(
        before == after,
        "核对 Windows 卷时磁盘清单已变化，请刷新后重试。"
    );
    for disk in &mut disks {
        disk.source = InventorySource::Native;
    }
    Ok(disks)
}

fn parse_snapshot(bytes: &[u8]) -> Result<Vec<RawDisk>> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    serde_json::from_slice(bytes).context("Windows 磁盘清单的格式无效。")
}

pub(super) fn verify_data_volume_extent(
    disk: u32,
    partition: &RawPartition,
    root: &Path,
) -> Result<()> {
    #[cfg(windows)]
    return native_volumes::verify_extent(disk, partition, root);
    #[cfg(not(windows))]
    {
        let _ = (disk, partition, root);
        anyhow::bail!("Windows 数据卷验证不可用。")
    }
}

#[cfg(windows)]
pub(super) fn native_storage_serial(selected: &RawDisk) -> Result<String> {
    let disks = native_disks::read().context("无法核对原生磁盘序列号。")?;
    let disk = disks
        .iter()
        .find(|disk| disk.number == selected.number)
        .context("所选 U 盘的原生磁盘编号已改变。")?;
    ensure!(
        disk.is_usb()
            && !disk.offline
            && !disk.read_only
            && disk.size == selected.size
            && !disk.pnp_id.is_empty()
            && disk.pnp_id.eq_ignore_ascii_case(selected.pnp_id.trim())
            && !disk.path.is_empty()
            && disk.path.eq_ignore_ascii_case(selected.path.trim()),
        "原生磁盘设备与所选 U 盘的硬件标识不符。"
    );
    let serial = nonempty(&disk.storage_serial).context("所选 U 盘没有原生存储序列号。")?;
    ensure!(
        disks
            .iter()
            .filter(|disk| {
                nonempty(&disk.storage_serial)
                    .is_some_and(|other| other.eq_ignore_ascii_case(serial))
            })
            .count()
            == 1,
        "当前磁盘的原生存储序列号不唯一。"
    );
    Ok(serial.to_owned())
}

pub(super) fn read(machine: &Machine<'_>) -> Result<Inventory> {
    let disks = snapshot(machine)?;
    let mut result = Inventory {
        firmware: machine.firmware(),
        system_root: Some(machine.system_root.clone()),
        ..Inventory::default()
    };
    for disk in disks.iter().rev() {
        let mut partitions: Vec<_> = disk
            .partitions
            .iter()
            .filter_map(|partition| partition.root().map(|root| (partition, root)))
            .collect();
        partitions.sort_by_key(|(_, root)| root != &machine.system_root);
        let mut physical = disk.describe(
            &machine.system_root,
            partitions.first().map(|(_, root)| root.clone()),
            None,
        );
        let mut first = true;
        for (partition, root) in partitions {
            let volume_guid_root = partition.volume_guid_root();
            let marker_root = volume_guid_root.as_deref().unwrap_or(&root);
            let Ok(Some(install)) = read_pe_install(marker_root) else {
                continue;
            };
            let version = install.release_id.map(|id| id.to_string());
            let mut entry =
                disk.describe(&machine.system_root, Some(root.clone()), version.clone());
            entry.volume_guid_root = volume_guid_root;
            if first {
                physical.root = Some(root.clone());
                physical.pe_version = version;
            } else {
                entry.id = format!("{}@{}", entry.id, root.display());
            }
            result.installations.push(entry);
            first = false;
        }
        result.drives.push(physical);
    }
    Ok(result)
}

pub(super) fn selected_usb(machine: &Machine<'_>, id: &str) -> Result<RawDisk> {
    selected_usb_with_inputs(machine, id, &[])
}

pub(super) fn selected_usb_with_inputs(
    machine: &Machine<'_>,
    id: &str,
    inputs: &[&Path],
) -> Result<RawDisk> {
    let disks = snapshot(machine)?;
    let drive = select_usb(&disks, id, &machine.system_root)?;
    let exe = std::env::current_exe().context("无法定位当前 HotPE 客户端。")?;
    let paths = [
        exe.as_path(),
        machine.paths.root.as_path(),
        machine.paths.temp.as_path(),
    ];
    let mut protected = paths.to_vec();
    // The embedded tools live under %TEMP% and may not share the portable temp directory.
    protected.push(machine.paths.tools.as_path());
    protected.extend_from_slice(inputs);
    if drive.source == InventorySource::Native {
        #[cfg(windows)]
        {
            let ram_volume = winpe_system_ram_volume(&machine.system_root)
                .context("无法独立确认 Windows PE 系统卷位于 RAM 中。")?;
            ensure_client_is_off_disk(&drive, &protected, |path| {
                let (mount, volume) = resolve_windows_volume(path)?;
                ensure!(
                    native_volume_is_off_disk(&disks, drive.number, &volume, &ram_volume),
                    "无法确认该卷位于目标 U 盘之外。"
                );
                Ok((mount, volume))
            })?;
        }
        #[cfg(not(windows))]
        {
            anyhow::bail!("Windows 卷信息不可用。");
        }
    } else {
        ensure_client_is_off_disk(&drive, &protected, resolve_windows_volume)?;
    }
    Ok(drive)
}

#[cfg(any(windows, test))]
fn native_volume_is_off_disk(
    disks: &[RawDisk],
    target: u32,
    volume: &Path,
    ram_volume: &Path,
) -> bool {
    if let Some((index, _)) = unique_volume_partition(disks, volume) {
        return disks[index].number != target;
    }
    volume
        .to_str()
        .zip(ram_volume.to_str())
        .is_some_and(|(volume, ram)| is_volume_path(volume) && volume.eq_ignore_ascii_case(ram))
}

#[cfg(windows)]
fn winpe_system_ram_volume(system_root: &Path) -> Option<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, QueryDosDeviceW};
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_RAMDISK;

    let root = system_root.to_str()?;
    let letter = exact_drive_root_letter(root)?;
    let (mount, volume) = resolve_windows_volume(system_root).ok()?;
    let mount = mount.to_str()?;
    if exact_drive_root_letter(mount.strip_prefix(r"\\?\").unwrap_or(mount)) != Some(letter)
        || !volume.to_str().is_some_and(is_volume_path)
        || !winpe_registry_string("SystemBootDevice")?.eq_ignore_ascii_case("ramdisk(0)")
    {
        return None;
    }

    let name = [letter as u16, b':' as u16, 0];
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    let mut target = [0_u16; 256];
    // SAFETY: The names are terminated and the target buffer is writable for its declared size.
    let (kind, length) = unsafe {
        (
            GetDriveTypeW(root.as_ptr()),
            QueryDosDeviceW(name.as_ptr(), target.as_mut_ptr(), target.len() as u32),
        )
    };
    let target = target.get(..length as usize)?;
    let (end, name) = target.split_last()?;
    let (terminator, name) = name.split_last()?;
    if name.is_empty() || name.contains(&0) {
        return None;
    }
    let name = String::from_utf16(name).ok()?;
    let ram_device = winpe_ram_device_matches_volume(&name, &volume);
    (*end == 0 && *terminator == 0 && (kind == DRIVE_RAMDISK || ram_device)).then_some(volume)
}

#[cfg(any(windows, test))]
fn winpe_ram_device_matches_volume(name: &str, volume: &Path) -> bool {
    let name = name.to_ascii_lowercase();
    if name
        .strip_prefix(r"\device\ramdiskvolume")
        .is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return true;
    }
    let Some(device_guid) = name
        .strip_prefix(r"\device\ramdisk{")
        .and_then(|tail| tail.strip_suffix('}'))
    else {
        return false;
    };
    volume
        .to_str()
        .and_then(|root| root.strip_prefix(r"\\?\"))
        .and_then(|root| root.strip_suffix('\\'))
        .and_then(volume_component_guid)
        .is_some_and(|guid| guid.eq_ignore_ascii_case(device_guid))
}

fn ensure_client_is_off_disk(
    disk: &RawDisk,
    paths: &[&Path],
    mut resolve: impl FnMut(&Path) -> Result<(PathBuf, PathBuf)>,
) -> Result<()> {
    const ON_DISK: &str = "所选 U 盘包含正在使用的客户端或任务数据。";
    for path in paths {
        ensure!(!disk.contains_path(path), ON_DISK);
        let (mount, volume) = resolve(path)
            .with_context(|| format!("无法确定客户端路径 {path:?} 所在的 Windows 卷。"))?;
        ensure!(
            !disk.contains_path(&mount) && !disk.contains_path(&volume),
            ON_DISK
        );
    }
    Ok(())
}

fn path_is_under_windows_root(path: &Path, root: &str) -> bool {
    let path = path.to_string_lossy();
    let (Some(path), Some(root)) = (local_windows_path(&path), local_windows_path(root)) else {
        return false;
    };
    let mut components = path.split_terminator('\\');
    root.split_terminator('\\').all(|expected| {
        components
            .next()
            .is_some_and(|actual| same_windows_component(expected, actual))
    })
}

fn local_windows_path(value: &str) -> Option<&str> {
    let path = value.strip_prefix(r"\\?\").unwrap_or(value);
    let (first, _) = path.split_once('\\')?;
    (matches!(first.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
        || (path != value && is_volume_component(first)))
    .then_some(path)
}

#[cfg(windows)]
fn same_windows_component(left: &str, right: &str) -> bool {
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    let left: Vec<_> = left.encode_utf16().collect();
    let right: Vec<_> = right.encode_utf16().collect();
    // SAFETY: The pointers refer to UTF-16 arrays of the given lengths.
    unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        ) == CSTR_EQUAL
    }
}

#[cfg(not(windows))]
fn same_windows_component(left: &str, right: &str) -> bool {
    left.to_uppercase() == right.to_uppercase()
}

#[cfg(any(windows, test))]
fn mount_point_for_guid_lookup(mount: &[u16]) -> &[u16] {
    const BACKSLASH: u16 = b'\\' as u16;
    const QUESTION: u16 = b'?' as u16;
    const COLON: u16 = b':' as u16;

    match mount {
        [
            BACKSLASH,
            BACKSLASH,
            QUESTION,
            BACKSLASH,
            drive,
            COLON,
            BACKSLASH,
            0,
            ..,
        ] if u8::try_from(*drive).is_ok_and(|letter| letter.is_ascii_alphabetic()) => &mount[4..],
        _ => mount,
    }
}

#[cfg(windows)]
pub(super) fn resolve_windows_volume(path: &Path) -> Result<(PathBuf, PathBuf)> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };

    let path = std::fs::canonicalize(path)?;
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut mount = [0_u16; 32_768];
    let mut volume = [0_u16; 50];
    // SAFETY: Path is null-terminated and the output buffer capacities are exact.
    if unsafe { GetVolumePathNameW(path.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } == 0 {
        return Err(std::io::Error::last_os_error()).context("无法读取客户端卷的挂载点。");
    }
    let lookup = mount_point_for_guid_lookup(&mount);
    // SAFETY: GetVolumePathNameW succeeded. The lookup path retains the terminator.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(lookup.as_ptr(), volume.as_mut_ptr(), volume.len() as u32)
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("无法读取客户端卷的标识。");
    }
    let from_wide = |value: &[u16]| {
        let end = value
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(value.len());
        PathBuf::from(std::ffi::OsString::from_wide(&value[..end]))
    };
    Ok((from_wide(&mount), from_wide(&volume)))
}

#[cfg(not(windows))]
pub(super) fn resolve_windows_volume(_path: &Path) -> Result<(PathBuf, PathBuf)> {
    anyhow::bail!("Windows 卷信息不可用。")
}

fn select_usb(disks: &[RawDisk], id: &str, system_root: &Path) -> Result<RawDisk> {
    let drive = disks
        .iter()
        .find(|drive| drive.ui_id() == id)
        .context("选中的 U 盘已拔出或磁盘编号已变化，请刷新后重新选择。")?;
    ensure!(
        disks
            .iter()
            .filter(|disk| disk.number == drive.number)
            .count()
            == 1,
        "Windows 磁盘清单中的目标磁盘编号不唯一。"
    );
    ensure!(
        drive.is_usb() && !drive.is_system(system_root),
        "目标必须是非系统的 USB 磁盘。"
    );
    ensure!(
        !drive.read_only && !drive.offline,
        "目标 U 盘为只读或脱机状态。"
    );
    let identity = drive
        .hardware_identity()
        .context("无法验证 U 盘硬件标识。")?;
    ensure!(
        disks
            .iter()
            .filter(|disk| disk.hardware_identity().as_ref() == Some(&identity))
            .count()
            == 1,
        "U 盘硬件标识不唯一。"
    );
    ensure!(
        drive.boot_source_allows_usb_write(),
        "无法独立确认 Windows 启动来源，已暂停 U 盘写入。"
    );
    Ok(drive.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    const USB: &str = r#"[
        {"number":2,"name":"Kingston","path":"USB storage path","serial":"1a4E",
        "pnpId":"USBSTOR\\DISK\\1a4E","bus":"USB","size":16000000000,
        "style":"MBR","partitions":[{"number":1,"letter":"E","fileSystem":"exFAT"}]}
    ]"#;

    #[test]
    fn revalidates_removable_identity_after_repartitioning() {
        let mut disks = parse_snapshot(USB.as_bytes()).unwrap();
        let root = Path::new("C:\\");
        let id = disks[0].ui_id();
        assert!(select_usb(&disks, &id, root).is_ok());
        disks[0].style = "RAW".into();
        disks[0].partitions.clear();
        assert!(select_usb(&disks, &id, root).is_ok());
        disks[0].pnp_id = "USBSTOR\\DISK\\different".into();
        assert!(select_usb(&disks, &id, root).is_err());
    }

    #[test]
    fn reads_storage_disks_without_cim_and_refuses_usb_writes() {
        let disks = parse_snapshot(
            br#"[
                {"number":0,"name":"SSD","system":true,"partitions":[{"letter":"C"}]},
                {"number":2,"name":"USB","path":"storage-usb","storageSerial":"serial-2",
                 "bus":"USB","partitions":[{"letter":"E","fileSystem":"exFAT"}]}
            ]"#,
        )
        .unwrap();
        let system_root = Path::new(r"C:\");
        let system = disks[0].describe(system_root, disks[0].partitions[0].root(), None);
        assert!(system.is_system);
        assert_eq!(system.root.as_deref(), Some(system_root));
        let usb = disks[1].describe(system_root, disks[1].partitions[0].root(), None);
        assert!(usb.is_usb && !usb.identity_verified);
        assert_eq!(usb.root.as_deref(), Some(Path::new(r"E:\")));
        let error = select_usb(&disks, &usb.id, system_root).unwrap_err();
        assert_eq!(error.to_string(), "无法验证 U 盘硬件标识。");
    }

    #[test]
    fn native_usb_is_visible_but_cannot_authorize_a_disk_write() {
        let storage = parse_snapshot(USB.as_bytes()).unwrap();
        let system_root = Path::new(r"C:\");
        let storage_id = storage[0].ui_id();
        assert!(select_usb(&storage, &storage_id, system_root).is_ok());

        let mut native = storage.clone();
        native[0].source = InventorySource::Native;
        let visible = native[0].describe(system_root, None, None);
        assert!(visible.is_usb && visible.identity_verified && visible.usb_write_blocked);
        assert_eq!(
            select_usb(&native, &visible.id, system_root)
                .unwrap_err()
                .to_string(),
            "无法独立确认 Windows 启动来源，已暂停 U 盘写入。"
        );
        assert!(select_usb(&native, &storage_id, system_root).is_err());
        assert!(select_usb(&storage, &visible.id, system_root).is_err());
    }

    #[test]
    fn native_write_scope_requires_one_uefi_source_and_the_same_disk_interfaces() {
        use native_routes::DiskRoute;

        const BOOT: &str = "PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(1)";
        const TARGET: &str = "PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(2)";
        const BOOT_BRANCH: &str = "PCIROOT(0)#PCI(0300)#USBROOT(0)#USB(1)#USB(2)";
        let root = Path::new(r"X:\");
        let disk = |number, identity: &str| RawDisk {
            number,
            path: format!("interface-{identity}"),
            pnp_id: format!("pnp-{identity}"),
            storage_serial: format!("serial-{identity}"),
            bus: "7".into(),
            size: 3 * 1024_u64.pow(3),
            source: InventorySource::Native,
            ..RawDisk::default()
        };
        let mut disks = [disk(0, "boot"), disk(1, "target"), disk(2, "shared")];
        disks[0].system = true;
        let routes: Vec<_> = disks
            .iter()
            .zip([BOOT, TARGET, BOOT_BRANCH])
            .map(|(disk, route)| DiskRoute {
                number: disk.number,
                pnp_id: disk.pnp_id.clone(),
                path: disk.path.clone(),
                route: route.into(),
            })
            .collect();
        let target = disks[1].ui_id();
        apply_verified_native_usb_scope(&mut disks, 0, BOOT, &routes);
        assert!(select_usb(&disks, &target, root).is_ok());
        assert!(select_usb(&disks, &disks[0].ui_id(), root).is_err());
        assert!(select_usb(&disks, &disks[2].ui_id(), root).is_err());

        // The same disk number no longer grants access after an incomplete census.
        apply_verified_native_usb_scope(&mut disks, 0, BOOT, &routes[..2]);
        assert!(select_usb(&disks, &target, root).is_err());
        apply_verified_native_usb_scope(&mut disks, 0, TARGET, &routes);
        assert!(select_usb(&disks, &target, root).is_err());
        let mut routes = routes;
        let original = std::mem::replace(&mut routes[1].route, BOOT.into());
        apply_verified_native_usb_scope(&mut disks, 0, BOOT, &routes);
        assert!(select_usb(&disks, &target, root).is_err());
        routes[1].route = original;
        routes[1].pnp_id = "replacement on the same port".into();
        apply_verified_native_usb_scope(&mut disks, 0, BOOT, &routes);
        assert!(select_usb(&disks, &target, root).is_err());
    }

    #[test]
    fn native_write_paths_need_a_positive_disjoint_volume_owner() {
        let target = Path::new(r"\\?\Volume{11111111-1111-1111-1111-111111111111}\");
        let work = Path::new(r"\\?\Volume{22222222-2222-2222-2222-222222222222}\");
        let ram = Path::new(r"\\?\Volume{33333333-3333-3333-3333-333333333333}\");
        let disk = |number, volume: &Path| RawDisk {
            number,
            partitions: vec![RawPartition {
                volume_path: volume.to_str().unwrap().into(),
                ..RawPartition::default()
            }],
            ..RawDisk::default()
        };
        let disks = [disk(1, target), disk(2, work)];
        assert!(native_volume_is_off_disk(&disks, 1, work, ram));
        assert!(native_volume_is_off_disk(&disks, 1, ram, ram));
        assert!(!native_volume_is_off_disk(&disks, 1, target, ram));
        assert!(!native_volume_is_off_disk(&disks[..1], 1, work, ram));
        assert!(!native_volume_is_off_disk(
            &[disk(2, work), disk(3, work)],
            1,
            work,
            ram
        ));
    }

    #[test]
    fn winpe_ram_volume_accepts_the_live_dos_device_guid() {
        let guid = Path::new(r"\\?\Volume{d9b257fc-684e-4dcb-ab79-03cfa2f6b750}\");
        assert!(winpe_ram_device_matches_volume(
            r"\Device\Ramdisk{d9b257fc-684e-4dcb-ab79-03cfa2f6b750}",
            guid
        ));
        assert!(!winpe_ram_device_matches_volume(
            r"\Device\Ramdisk{d9b257fc-684e-4dcb-ab79-03cfa2f6b751}",
            guid
        ));
        assert!(!winpe_ram_device_matches_volume(
            r"\Device\HarddiskVolume1",
            guid
        ));
    }

    #[test]
    fn native_volume_attachment_rejects_a_disk_replaced_at_the_same_extent() {
        let disk = RawDisk {
            number: 2,
            path: "USB storage path".into(),
            pnp_id: "USBSTOR\\DISK\\same-port".into(),
            storage_serial: "old USB serial".into(),
            bus: "7".into(),
            size: 64 * 1024 * 1024,
            style: "MBR".into(),
            partitions: vec![RawPartition {
                number: 1,
                offset: 1024 * 1024,
                size: 32 * 1024 * 1024,
                mbr_type: 7,
                ..RawPartition::default()
            }],
            ..RawDisk::default()
        };
        let snapshot = |after: &RawDisk| {
            let attached = std::cell::Cell::new(false);
            checked_native_snapshot(
                || {
                    Ok(vec![if attached.get() {
                        after.clone()
                    } else {
                        disk.clone()
                    }])
                },
                |disks| {
                    disks[0].partitions[0].letter = "F".into();
                    disks[0].partitions[0].volume_path =
                        r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\".into();
                    attached.set(true);
                    Ok(())
                },
            )
        };

        let stable = snapshot(&disk).unwrap();
        assert_eq!(stable[0].source, InventorySource::Native);
        assert_eq!(
            stable[0].partitions[0].root().as_deref(),
            Some(Path::new(r"F:\"))
        );

        let replacement = RawDisk {
            storage_serial: "new USB serial".into(),
            ..disk.clone()
        };
        assert!(snapshot(&replacement).is_err());
    }

    #[test]
    fn winpe_boot_source_requires_the_same_live_volume_and_unique_drive_root() {
        const FIRST: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        const SECOND: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\";
        let disk = |number, letter: &str, volume: &str| RawDisk {
            number,
            source: InventorySource::Native,
            partitions: vec![RawPartition {
                letter: letter.into(),
                volume_path: volume.into(),
                ..RawPartition::default()
            }],
            ..RawDisk::default()
        };
        let protect = |disks: &mut [RawDisk], mount: &str, guid: &str| {
            if let Some(index) = winpe_boot_disk_index(
                disks,
                "Ramdisk:SourceIdentified",
                r"C:\",
                "ramdisk(0)",
                |path| {
                    assert_eq!(path, Path::new(r"C:\"));
                    Ok((mount.into(), guid.into()))
                },
            ) {
                disks[index].system = true;
            }
        };
        let inventory = [disk(3, "C", FIRST), disk(4, "D", SECOND)];
        let mut stable = inventory.clone();
        protect(&mut stable, r"\\?\c:\", &FIRST.to_ascii_uppercase());
        assert!(stable[0].system);
        assert!(!stable[1].system);

        let mut stale = inventory.clone();
        protect(&mut stale, r"C:\", SECOND);
        protect(&mut stale, r"D:\", FIRST);
        protect(&mut stale, r"C:\Mounted\", FIRST);
        assert!(stale.iter().all(|disk| !disk.system));

        let mut duplicated = [disk(3, "C", FIRST), disk(4, "D", FIRST)];
        protect(&mut duplicated, r"C:\", FIRST);
        assert!(duplicated.iter().all(|disk| !disk.system));
    }

    #[test]
    fn rejects_reused_numbers_and_system_usb() {
        let mut disks = parse_snapshot(USB.as_bytes()).unwrap();
        let id = disks[0].ui_id();
        assert!(select_usb(&disks, &id, Path::new("E:\\")).is_err());
        disks[0].number = 9;
        assert!(select_usb(&disks, &id, Path::new("C:\\")).is_err());
        disks[0].number = 2;
        disks[0].serial.clear();
        assert!(select_usb(&disks, &disks[0].ui_id(), Path::new("C:\\")).is_err());
    }

    #[test]
    fn rejects_a_duplicate_disk_number_even_when_hardware_identities_differ() {
        let mut disks = parse_snapshot(USB.as_bytes()).unwrap();
        let mut stale = disks[0].clone();
        stale.serial = "different serial".into();
        stale.pnp_id = "different PNP ID".into();
        assert_ne!(disks[0].hardware_identity(), stale.hardware_identity());
        let id = disks[0].ui_id();
        disks.push(stale);
        let root = Path::new(r"C:\");
        assert_eq!(
            select_usb(&disks, &id, root).unwrap_err().to_string(),
            "Windows 磁盘清单中的目标磁盘编号不唯一。"
        );
        disks[1].number += 1;
        assert!(select_usb(&disks, &id, root).is_ok());
    }

    #[test]
    fn task_affinity_tracks_the_disk_across_partitions_and_renumbering() {
        let mut disks = parse_snapshot(USB.as_bytes()).unwrap();
        let system_root = Path::new(r"C:\");
        let mut volume = disks[0].describe(
            system_root,
            Some(PathBuf::from(r"F:\")),
            Some("251209".into()),
        );
        volume.id.push_str(r"@F:\");
        let original = disks[0].describe(system_root, None, None);
        assert_eq!(volume.disk_id, original.disk_id);
        assert!(volume.same_physical_disk(&original));
        disks[0].number = 5;
        let renumbered = disks[0].describe(system_root, None, None);
        assert_ne!(original.disk_id, renumbered.disk_id);
        assert!(volume.same_physical_disk(&renumbered));
        disks[0].serial = "different".into();
        let swapped = disks[0].describe(system_root, None, None);
        assert!(!volume.same_physical_disk(&swapped));
    }

    #[test]
    fn accepts_only_drive_letter_or_volume_guid_access() {
        assert!(is_volume_path(
            r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\"
        ));
        assert!(!is_volume_path(r"C:\MountedVolume"));
        assert!(!is_volume_path(
            r"\\?\GLOBALROOT\Device\Harddisk2\Partition1"
        ));
    }

    #[test]
    fn guid_lookup_normalizes_only_extended_drive_roots() {
        for (mount, expected) in [(r"\\?\C:\", r"C:\"), (r"\\?\h:\", r"h:\")] {
            let mount: Vec<_> = mount.encode_utf16().chain([0, 0]).collect();
            let expected: Vec<_> = expected.encode_utf16().chain([0, 0]).collect();
            assert_eq!(mount_point_for_guid_lookup(&mount), expected);
        }
        for mount in [
            r"C:\",
            r"\\?\C:",
            r"\\?\C:\Media\Ü盘\",
            r"\\?\UNC\server\share\",
            r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\",
            r"\\.\C:\",
            r"\\?\7:\",
        ] {
            let wide: Vec<_> = mount.encode_utf16().chain([0]).collect();
            assert_eq!(mount_point_for_guid_lookup(&wide), wide, "{mount}");
        }
    }

    #[test]
    fn installation_volume_guid_ignores_mount_letter_changes_and_rejects_conflicts() {
        const FIRST: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        const SECOND: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\";
        let mut partition = RawPartition {
            letter: "E".into(),
            access_paths: vec![r"C:\Mount\HotPE\".into(), FIRST.into()],
            volume_path: r"\\?\VOLUME{AABBBCCC-AAAA-BBBB-CCCC-0123456789AB}".into(),
            ..RawPartition::default()
        };
        let expected = Some(PathBuf::from(FIRST));
        assert_eq!(partition.volume_guid_root(), expected);
        partition.letter = "G".into();
        assert_eq!(partition.volume_guid_root(), expected);

        partition.access_paths.push(SECOND.into());
        assert_eq!(partition.volume_guid_root(), None);
        partition.access_paths.pop();
        partition.volume_path = r"\\?\Volume{invalid}\".into();
        assert_eq!(partition.volume_guid_root(), None);

        partition.volume_path.clear();
        assert_eq!(partition.volume_guid_root(), expected);
        partition.access_paths.push(r"\\?\Volume{invalid}\".into());
        assert_eq!(partition.volume_guid_root(), None);
        partition.access_paths.truncate(1);
        assert_eq!(partition.volume_guid_root(), None);
    }

    #[test]
    fn normalizes_storage_provider_file_system_codes() {
        let disks = parse_snapshot(
            br#"[{"partitions":[{"fileSystem":"6"},{"fileSystem":"14"},{"fileSystem":"0"},{"fileSystem":"exFAT"},{}]}]"#,
        )
        .unwrap();
        let parts = &disks[0].partitions;
        assert!(parts[0].is_fat32());
        assert_eq!(parts[1].file_system, "NTFS");
        assert_eq!(parts[2].file_system, "0");
        assert!(parts[3].is_exfat());
        assert!(parts[4].file_system.is_empty());
    }

    #[test]
    fn exposes_all_mounted_drive_letters_in_partition_order() {
        let disks =
            parse_snapshot(br#"[{"partitions":[{"letter":"G"},{"letter":""},{"letter":"e"}]}]"#)
                .unwrap();
        let selected_root = PathBuf::from(r"E:\");
        let drive = disks[0].describe(Path::new(r"C:\"), Some(selected_root.clone()), None);
        assert_eq!(
            drive.mounted_roots,
            [PathBuf::from(r"G:\"), selected_root.clone()]
        );
        assert_eq!(drive.root, Some(selected_root));
        assert!(drive.volume_guid_root.is_none());
        assert!(Drive::default().mounted_roots.is_empty());
    }

    #[test]
    fn checks_client_paths_on_letters_mount_folders_and_volume_guids() {
        let disks = parse_snapshot(
            br#"[{"partitions":[{"letter":"E"},{"accessPaths":["C:\\Media\\\u00dcber\\","\\\\?\\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\\"]}]}]"#,
        )
        .unwrap();
        let disk = &disks[0];
        for path in [
            r"e:\HotPE\HotPE_Client.exe",
            r"\\?\E:\HotPE\resources\temp",
            r"c:\media\über",
            r"\\?\c:\MEDIA\ÜBER\HotPE\HotPE_Client.exe",
            r"\\?\volume{AABBBCCC-AAAA-BBBB-CCCC-0123456789AB}\HotPE\resources\temp",
        ] {
            assert!(disk.contains_path(Path::new(path)), "{path}");
        }
        for path in [
            r"C:\Media\Über-old\HotPE\HotPE_Client.exe",
            r"C:\Media\Übe\HotPE\HotPE_Client.exe",
            r"F:\HotPE\HotPE_Client.exe",
            r"E:HotPE\HotPE_Client.exe",
            r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\HotPE\resources\temp",
        ] {
            assert!(!disk.contains_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn resolves_client_volume_even_when_partition_has_no_mount_aliases() {
        const VOLUME: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        let disks = parse_snapshot(
            br#"[{"partitions":[{"volumePath":"\\\\?\\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\\"}]}]"#,
        )
        .unwrap();
        let disk = &disks[0];
        let exe = Path::new(r"C:\PortableMount\HotPE_Client.exe");
        assert!(!disk.contains_path(exe));
        let outcome = ensure_client_is_off_disk(disk, &[exe], |_| {
            Ok((PathBuf::from(r"C:\PortableMount\"), PathBuf::from(VOLUME)))
        });
        assert!(
            outcome
                .unwrap_err()
                .to_string()
                .contains("包含正在使用的客户端")
        );

        let other = ensure_client_is_off_disk(disk, &[exe], |_| {
            Ok((
                PathBuf::from(r"C:\PortableMount\"),
                PathBuf::from(r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\"),
            ))
        });
        assert!(other.is_ok());
        assert!(
            ensure_client_is_off_disk(disk, &[exe], |_| anyhow::bail!("resolve failed")).is_err()
        );
    }
}
