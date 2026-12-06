use super::inventory::RawPartition;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::path::Path;

const BIOS_SECTOR_SIZE: usize = 512;
const BOOTMGR_CONTINUATION_SECTOR: u64 = 12;
const FAT32_CURRENT_HEAD: usize = 65;
const FAT32_VOLUME_DIRTY: u8 = 0x01;

// Windows 11 / WinPE 26100 FAT32 format and Bootsect NT60 template. The
// primary digest excludes the BPB. Its code reads one sector at hidden LBA
// plus 12. The continuation is not part of the FAT32 VBR backup at BPB_BkBootSec.
const WINDOWS_BOOTMGR: BootCode<'static> = BootCode {
    first: "9c65890df232ea746466e0bde7ac0991a0137f69c7fa379a0b9c7523f48bfb72",
    continuation: "451ed2338384c95de0560feffed85c8f45230ddeaee679ecf6e339736caacfa7",
};

struct BootCode<'a> {
    first: &'a str,
    continuation: &'a str,
}

// Windows direct volume I/O can require the buffer to be sector aligned.
#[repr(align(4096))]
struct Sector([u8; BIOS_SECTOR_SIZE]);

#[cfg(windows)]
pub(super) fn verify_pbr(disk: u32, efi: &RawPartition, root: &Path) -> Result<()> {
    use super::inventory::resolve_windows_volume;

    ensure!(
        efi.is_fat32() && efi.active && efi.root().as_deref() == Some(root),
        "目标不是已确认的活动 FAT32 分区。"
    );
    let expected = efi.volume_guid_root().context("找不到 EFI 分区卷标识。")?;
    let (_, volume) = resolve_windows_volume(root).context("无法复核 EFI 分区的挂载点。")?;
    let guid = volume.to_str().context("EFI 分区卷标识无效。")?;
    ensure!(
        expected
            .to_str()
            .is_some_and(|value| value.eq_ignore_ascii_case(guid)),
        "EFI 分区的挂载点已改变。"
    );

    read_volume_pbr(disk, efi, &volume, false)?;
    let (_, current) = resolve_windows_volume(root).context("无法再次复核 EFI 分区的挂载点。")?;
    ensure!(
        current
            .to_str()
            .is_some_and(|value| value.eq_ignore_ascii_case(guid)),
        "读取启动代码时 EFI 分区的挂载点已改变。"
    );
    Ok(())
}

#[cfg(windows)]
pub(super) fn verified_volume_pbr(
    disk: u32,
    efi: &RawPartition,
    root: &Path,
    allow_mounted_dirty_bit: bool,
) -> Result<[u8; 32]> {
    ensure!(
        efi.is_fat32() && efi.active && efi.volume_guid_root().as_deref() == Some(root),
        "目标不是已确认的活动 FAT32 EFI 卷。"
    );
    read_volume_pbr(disk, efi, root, allow_mounted_dirty_bit)
}

#[cfg(not(windows))]
pub(super) fn verified_volume_pbr(
    _disk: u32,
    _efi: &RawPartition,
    _root: &Path,
    _allow_mounted_dirty_bit: bool,
) -> Result<[u8; 32]> {
    anyhow::bail!("Windows EFI 分区启动代码验证不可用。")
}

#[cfg(windows)]
fn read_volume_pbr(
    disk: u32,
    efi: &RawPartition,
    volume: &Path,
    allow_mounted_dirty_bit: bool,
) -> Result<[u8; 32]> {
    use std::fs::OpenOptions;
    use std::io::{Read, Seek, SeekFrom};

    let guid = volume.to_str().context("EFI 分区卷标识无效。")?;
    let mut handle = OpenOptions::new()
        .read(true)
        .open(guid.trim_end_matches('\\'))
        .context("无法以只读方式打开 EFI 分区。")?;
    check_extent(&handle, disk, efi)?;
    let sector_size = volume_sector_size(volume)?;
    let fingerprint = verify_fat32_boot_code(
        sector_size,
        efi.offset,
        efi.size,
        &WINDOWS_BOOTMGR,
        allow_mounted_dirty_bit,
        |offset, buffer| {
            handle.seek(SeekFrom::Start(offset))?;
            handle.read_exact(buffer)?;
            Ok(())
        },
    )?;
    check_extent(&handle, disk, efi)?;
    Ok(fingerprint)
}

#[cfg(not(windows))]
pub(super) fn verify_pbr(_disk: u32, _efi: &RawPartition, _root: &Path) -> Result<()> {
    anyhow::bail!("Windows EFI 分区启动代码验证不可用。")
}

#[cfg(windows)]
fn volume_sector_size(volume: &Path) -> Result<usize> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceW;

    let wide: Vec<_> = volume.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes_per_sector = 0;
    // SAFETY: The GUID root is terminated and the optional outputs can be null.
    if unsafe {
        GetDiskFreeSpaceW(
            wide.as_ptr(),
            null_mut(),
            &mut bytes_per_sector,
            null_mut(),
            null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("无法读取 EFI 卷的扇区大小。");
    }
    Ok(bytes_per_sector as usize)
}

#[cfg(windows)]
fn check_extent(handle: &std::fs::File, disk: u32, efi: &RawPartition) -> Result<()> {
    use std::mem::size_of_val;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Storage::FileSystem::IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
        System::{IO::DeviceIoControl, Ioctl::VOLUME_DISK_EXTENTS},
    };

    let mut extents = VOLUME_DISK_EXTENTS::default();
    let mut returned = 0;
    // SAFETY: This query uses the live read-only volume handle and one bounded output extent.
    if unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            null(),
            0,
            std::ptr::from_mut(&mut extents).cast(),
            size_of_val(&extents) as u32,
            &mut returned,
            null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("无法核对 EFI 卷所在的物理范围。");
    }
    let extent = extents.Extents[0];
    ensure!(
        returned as usize == size_of_val(&extents)
            && extents.NumberOfDiskExtents == 1
            && extent.DiskNumber == disk
            && u64::try_from(extent.StartingOffset) == Ok(efi.offset)
            && u64::try_from(extent.ExtentLength) == Ok(efi.size),
        "EFI 卷的磁盘编号或物理范围已改变。"
    );
    Ok(())
}

fn verify_fat32_boot_code(
    sector_size: usize,
    partition_offset: u64,
    partition_size: u64,
    expected: &BootCode<'_>,
    allow_mounted_dirty_bit: bool,
    mut read_at: impl FnMut(u64, &mut [u8]) -> Result<()>,
) -> Result<[u8; 32]> {
    // The recognized bootstrap advances its BIOS I/O buffer by 512 bytes per
    // sector. It cannot establish Legacy boot compatibility on logical 4Kn media.
    ensure!(
        sector_size == BIOS_SECTOR_SIZE,
        "当前 BOOTMGR 传统 BIOS 启动代码需要 512 字节逻辑扇区。"
    );
    ensure!(
        partition_size.is_multiple_of(sector_size as u64) && partition_size >= sector_size as u64,
        "EFI 卷的 FAT32 扇区范围无效。"
    );
    let mut read_sector = |index: u64, sector: &mut Sector| {
        let offset = index * sector_size as u64;
        ensure!(
            offset + sector_size as u64 <= partition_size,
            "启动扇区超出 EFI 分区范围。"
        );
        read_at(offset, &mut sector.0)
            .with_context(|| format!("无法读取 EFI 分区的启动扇区 {index}。"))
    };

    let mut primary = Sector([0; BIOS_SECTOR_SIZE]);
    read_sector(0, &mut primary)?;
    let backup_index =
        fat32_backup_sector(&primary.0, sector_size, partition_offset, partition_size)?;
    let mut backup = Sector([0; BIOS_SECTOR_SIZE]);
    read_sector(backup_index, &mut backup)?;
    // Mounted Windows FAT32 can transiently set VolDirty in the primary VBR
    // during file writes. The backup and every other bit must match.
    if allow_mounted_dirty_bit
        && primary.0[FAT32_CURRENT_HEAD] == FAT32_VOLUME_DIRTY
        && backup.0[FAT32_CURRENT_HEAD] == 0
    {
        primary.0[FAT32_CURRENT_HEAD] = 0;
    }
    ensure!(primary.0 == backup.0, "FAT32 主启动扇区与备份不一致。");
    let mut continuation = Sector([0; BIOS_SECTOR_SIZE]);
    read_sector(BOOTMGR_CONTINUATION_SECTOR, &mut continuation)?;

    let first = Sha256::new()
        .chain_update(&primary.0[..3])
        .chain_update(&primary.0[90..510])
        .finalize();
    let continuation_code = Sha256::digest(continuation.0);
    ensure!(
        format!("{first:x}") == expected.first
            && format!("{continuation_code:x}") == expected.continuation,
        "无法确认 FAT32 分区上的 BOOTMGR 启动代码。"
    );
    // The code checks omit FAT metadata. File-only updates also compare the
    // full primary and backup (identical here) and the known continuation.
    Ok(Sha256::new()
        .chain_update(primary.0)
        .chain_update(continuation.0)
        .finalize()
        .into())
}

fn fat32_backup_sector(
    primary: &[u8; BIOS_SECTOR_SIZE],
    sector_size: usize,
    partition_offset: u64,
    partition_size: u64,
) -> Result<u64> {
    let word = |offset| u16::from_le_bytes([primary[offset], primary[offset + 1]]);
    let dword = |offset| {
        u32::from_le_bytes([
            primary[offset],
            primary[offset + 1],
            primary[offset + 2],
            primary[offset + 3],
        ])
    };
    let sectors_per_cluster = u32::from(primary[13]);
    let reserved = u32::from(word(14));
    let fats = u32::from(primary[16]);
    let total = dword(32);
    let fat_size = dword(36);
    let fs_info = u32::from(word(48));
    let backup = u32::from(word(50));
    let continuation = BOOTMGR_CONTINUATION_SECTOR as u32;
    ensure!(
        primary[510..512] == [0x55, 0xaa]
            && usize::from(word(11)) == sector_size
            && sectors_per_cluster.is_power_of_two()
            && sectors_per_cluster <= 128
            && matches!(fats, 1 | 2)
            && word(17) == 0
            && word(19) == 0
            && word(22) == 0
            && word(42) == 0
            && u64::from(dword(28)) * sector_size as u64 == partition_offset
            && u64::from(total) * sector_size as u64 <= partition_size
            && fat_size != 0
            && fs_info > 0
            && fs_info < reserved
            && fs_info != 2
            && fs_info != continuation
            && backup > 2
            && backup + 2 < reserved
            && continuation < reserved
            && !(backup..=backup + 2).contains(&continuation)
            && !(backup..=backup + 2).contains(&fs_info),
        "EFI 分区的 FAT32 启动扇区参数无效。"
    );
    let metadata = u64::from(reserved) + u64::from(fats) * u64::from(fat_size);
    let clusters = u64::from(total).saturating_sub(metadata) / u64::from(sectors_per_cluster);
    ensure!(
        (65_525..0x0fff_fff5).contains(&clusters)
            && (2..clusters + 2).contains(&u64::from(dword(44)))
            && u64::from(fat_size) * sector_size as u64 / 4 >= clusters + 2,
        "EFI 分区的 FAT32 簇范围无效。"
    );
    Ok(u64::from(backup))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOLUME_SECTORS: u32 = 131_072;
    const PARTITION_START: u32 = 2048;

    fn formatted_fat32(sector_size: usize) -> Vec<u8> {
        let mut sectors = vec![0_u8; sector_size * 13];
        sectors[..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
        sectors[11..13].copy_from_slice(&(sector_size as u16).to_le_bytes());
        sectors[13] = 1;
        sectors[14..16].copy_from_slice(&32_u16.to_le_bytes());
        sectors[16] = 2;
        sectors[28..32].copy_from_slice(&PARTITION_START.to_le_bytes());
        sectors[32..36].copy_from_slice(&VOLUME_SECTORS.to_le_bytes());
        let fat_size = (VOLUME_SECTORS * 4).div_ceil(sector_size as u32);
        sectors[36..40].copy_from_slice(&fat_size.to_le_bytes());
        sectors[44..48].copy_from_slice(&2_u32.to_le_bytes());
        sectors[48..50].copy_from_slice(&1_u16.to_le_bytes());
        sectors[50..52].copy_from_slice(&6_u16.to_le_bytes());
        sectors[365..376].copy_from_slice(b"BOOTMGR    ");
        sectors[510..512].copy_from_slice(&[0x55, 0xaa]);
        sectors[sector_size * 2 + 510..sector_size * 2 + 512].copy_from_slice(&[0x55, 0xaa]);
        sectors[sector_size * 12] = 0x42;
        sectors.copy_within(0..sector_size, sector_size * 6);
        sectors.copy_within(sector_size * 2..sector_size * 3, sector_size * 8);
        sectors
    }

    fn verify_fixture(
        sectors: &[u8],
        sector_size: usize,
        expected: &BootCode<'_>,
    ) -> Result<[u8; 32]> {
        verify_fixture_mounted(sectors, sector_size, expected, false)
    }

    fn verify_fixture_mounted(
        sectors: &[u8],
        sector_size: usize,
        expected: &BootCode<'_>,
        allow_mounted_dirty_bit: bool,
    ) -> Result<[u8; 32]> {
        let size = u64::from(VOLUME_SECTORS) * sector_size as u64;
        let start = u64::from(PARTITION_START) * sector_size as u64;
        verify_fat32_boot_code(
            sector_size,
            start,
            size,
            expected,
            allow_mounted_dirty_bit,
            |offset, buffer| {
                let offset = offset as usize;
                let bytes = sectors
                    .get(offset..offset + buffer.len())
                    .context("missing sector")?;
                buffer.copy_from_slice(bytes);
                Ok(())
            },
        )
    }

    fn fixture_fingerprints(sectors: &[u8], sector_size: usize) -> (String, String) {
        let mut first_code = sectors[..3].to_vec();
        first_code.extend_from_slice(&sectors[90..510]);
        let continuation = &sectors[sector_size * 12..sector_size * 13];
        (
            format!("{:x}", Sha256::digest(first_code)),
            format!("{:x}", Sha256::digest(continuation)),
        )
    }

    #[test]
    fn matches_the_primary_and_backup_vbr_and_the_single_continuation() {
        let sectors = formatted_fat32(512);
        let (first, continuation) = fixture_fingerprints(&sectors, 512);
        let profile = BootCode {
            first: &first,
            continuation: &continuation,
        };
        verify_fixture(&sectors, 512, &profile).unwrap();
    }

    #[test]
    fn detects_bpb_changes_even_with_identical_boot_code() {
        let mut sectors = formatted_fat32(512);
        let (first, continuation) = fixture_fingerprints(&sectors, 512);
        let profile = BootCode {
            first: &first,
            continuation: &continuation,
        };
        let original = verify_fixture(&sectors, 512, &profile).unwrap();
        sectors[67] ^= 1;
        sectors[6 * 512 + 67] ^= 1;
        assert_ne!(original, verify_fixture(&sectors, 512, &profile).unwrap());
    }

    #[test]
    fn sealed_file_update_accepts_only_the_primary_volume_dirty_bit() {
        let mut sectors = formatted_fat32(512);
        let (first, continuation) = fixture_fingerprints(&sectors, 512);
        let profile = BootCode {
            first: &first,
            continuation: &continuation,
        };
        let original = verify_fixture(&sectors, 512, &profile).unwrap();
        sectors[FAT32_CURRENT_HEAD] = FAT32_VOLUME_DIRTY;
        assert!(verify_fixture(&sectors, 512, &profile).is_err());
        assert_eq!(
            verify_fixture_mounted(&sectors, 512, &profile, true).unwrap(),
            original
        );
        sectors[FAT32_CURRENT_HEAD] = 3;
        assert!(verify_fixture_mounted(&sectors, 512, &profile, true).is_err());
        sectors[FAT32_CURRENT_HEAD] = 0;
        sectors[6 * 512 + FAT32_CURRENT_HEAD] = FAT32_VOLUME_DIRTY;
        assert!(verify_fixture_mounted(&sectors, 512, &profile, true).is_err());
    }

    #[test]
    fn reports_unsupported_4kn_bootstrap_geometry() {
        let error = verify_fixture(&[], 4096, &WINDOWS_BOOTMGR).unwrap_err();
        assert!(error.to_string().contains("512 字节逻辑扇区"));
    }

    #[test]
    fn rejects_a_bootmgr_literal_without_recognized_code() {
        let sectors = formatted_fat32(512);
        let error = verify_fixture(&sectors, 512, &WINDOWS_BOOTMGR).unwrap_err();
        assert!(error.to_string().contains("BOOTMGR"));
    }

    #[test]
    fn rejects_backup_drift_and_corrupted_real_continuation() {
        let mut sectors = formatted_fat32(512);
        let (first, continuation) = fixture_fingerprints(&sectors, 512);
        let profile = BootCode {
            first: &first,
            continuation: &continuation,
        };
        sectors[512 * 6 + 90] = 1;
        let error = verify_fixture(&sectors, 512, &profile).unwrap_err();
        assert!(error.to_string().contains("主启动扇区与备份"));

        sectors[512 * 6 + 90] = 0;
        sectors[512 * 12] = 0;
        let error = verify_fixture(&sectors, 512, &profile).unwrap_err();
        assert!(error.to_string().contains("BOOTMGR"));
    }

    #[test]
    fn rejects_stale_bpb_offset_and_out_of_range_backups() {
        let mut sectors = formatted_fat32(512);
        sectors[28..32].copy_from_slice(&(PARTITION_START - 1).to_le_bytes());
        let error = verify_fixture(&sectors, 512, &WINDOWS_BOOTMGR).unwrap_err();
        assert!(error.to_string().contains("扇区参数"));

        sectors[28..32].copy_from_slice(&PARTITION_START.to_le_bytes());
        sectors[50..52].copy_from_slice(&0xffff_u16.to_le_bytes());
        let error = verify_fixture(&sectors, 512, &WINDOWS_BOOTMGR).unwrap_err();
        assert!(error.to_string().contains("扇区参数"));

        sectors[50..52].copy_from_slice(&10_u16.to_le_bytes());
        let error = verify_fixture(&sectors, 512, &WINDOWS_BOOTMGR).unwrap_err();
        assert!(error.to_string().contains("扇区参数"));
    }
}
