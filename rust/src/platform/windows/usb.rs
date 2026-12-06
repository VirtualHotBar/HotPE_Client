#[cfg(windows)]
mod omnifs;
#[cfg(any(windows, test))]
mod omnifs_info;
#[cfg(windows)]
mod omnifs_writer;

use super::inventory::{
    RawDisk, RawPartition, resolve_windows_volume, selected_usb, selected_usb_with_inputs,
    valid_guid, verify_data_volume_extent,
};
#[cfg(all(test, windows))]
use super::metadata::DATA_DOS_ATTRIBUTES;
use super::metadata::DataEntryMetadata;
use super::{
    Machine, ReadonlyFileReplacement, copy_file, copy_tree, decode_output, ensure_not_link,
    existing_module, extract_image, file_matches, release_id, remove_obsolete_base_modules, run,
    set_hidden,
};
use crate::local::{migrate_hpm, read_pe_install, write_pe_install};
use anyhow::{Context, Result, bail, ensure};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const MIB: u64 = 1024 * 1024;
const EFI_SIZE_MIB: u64 = 1024;
const GPT_EFI: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const GPT_DATA: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
const DATA_ENTRIES: [&str; 5] = [
    "HotPE",
    "HotProgMods",
    "HotPEModule",
    "AUTORUN.INF",
    "HotPE.ico",
];

pub(super) fn install(
    machine: &Machine<'_>,
    id: &str,
    image: &Path,
    updating: bool,
    notify: &mut impl FnMut(i32, &str),
) -> Result<()> {
    let initial = selected_usb_with_inputs(machine, id, &[image])?;
    let release = release_id(image)?;
    let efi_capacity = if updating {
        require_existing(&initial)?.1.size
    } else {
        data_size(initial.size)?;
        EFI_SIZE_MIB * MIB
    };

    notify(0, "正在解压文件");
    let scratch = machine.scratch("hotpe-usb-")?;
    let extracted = scratch.path().join("image");
    fs::create_dir(&extracted)?;
    extract_image(machine, image, &extracted)?;
    ensure!(
        extracted.join("bootmgr").is_file() && extracted.join("Boot/BCD").is_file(),
        "镜像缺少 BIOS 启动文件。"
    );
    ensure!(
        has_removable_efi_loader(&extracted)?,
        "镜像缺少可移动介质的默认 UEFI 启动加载器。"
    );
    ensure!(
        boot_payload_size(&extracted)? <= efi_capacity.saturating_sub(8 * MIB),
        "镜像的启动文件无法装入目标 FAT32 EFI 分区。"
    );

    if updating {
        update(machine, id, &extracted, scratch, release, notify)?;
    } else {
        notify(1, "正在初始化U盘");
        let partition_plan = fresh_layout(initial.size)?;
        let diskpart_result = diskpart(machine, id, &partition_plan);
        let diskpart_completed = diskpart_result.is_ok();
        let (data, efi) = match diskpart_result.and_then(|_| fresh_partitions(machine, id)) {
            Ok(partitions) => partitions,
            Err(primary) => {
                recover_fresh_layout(diskpart_completed, selected_usb(machine, id), |current| {
                    notify(1, "正在清理旧版U盘引导");
                    let reset = fbplus_for_disk(machine, &current);
                    notify(1, "正在使用分区助手初始化U盘");
                    let setup = wait_for(machine, id, |disk| Ok(disk.clone()))
                        .and_then(|current| partassist_layout(machine, id, current))
                        .and_then(|()| fresh_partitions(machine, id));
                    if let Err(error) = reset {
                        setup.with_context(|| format!("旧版 U 盘引导清理失败：{error:#}。"))
                    } else {
                        setup
                    }
                })
                .with_context(|| {
                    format!("DiskPart 初始化失败：{primary:#}；无法确认或建立 HotPE 布局。")
                })?
            }
        };
        let data_root = data.root().context("数据分区没有盘符。")?;
        let efi_root = efi.root().context("EFI 分区没有临时盘符。")?;
        notify(1, "正在写入文件");
        check_roots(machine, id, &data_root, &efi_root)?;
        set_data_label(&data_root)?;
        if let Err(error) = write_efi(&extracted, &efi_root) {
            let target = FreshEfiCopy {
                machine,
                id,
                data_root: &data_root,
                efi_root: &efi_root,
                data: &data,
                efi: &efi,
            };
            recover_fresh_efi_copy(
                error,
                &extracted,
                &scratch.path().join("efi-fallback"),
                |payload| target.copy(payload),
            )?;
        }
        check_roots(machine, id, &data_root, &efi_root)?;
        write_data(machine, &extracted, &data_root, release, false)?;
        file_matches(
            &efi_root.join("HotPE/boot.wim"),
            &extracted.join("HotPE/boot.wim"),
        )?;
        ensure!(
            read_pe_install(&data_root)?.and_then(|data| data.release_id) == Some(release),
            "U 盘版本校验失败。"
        );

        install_legacy_boot(machine, id, &efi_root)?;
        seal_efi(
            machine,
            id,
            efi.number,
            EfiType::Mbr(0xef),
            efi.drive_letter(),
            None,
        )?;
        wait_for(machine, id, |disk| verify_fresh_media(disk, &data_root))?;
        notify(2, "正在清理退出");
    }

    Ok(())
}

pub(super) fn restore(
    machine: &Machine<'_>,
    id: &str,
    notify: &mut impl FnMut(i32, &str),
) -> Result<()> {
    let selected = selected_usb(machine, id)?;
    require_restorable_hotpe(&selected, |root| {
        ensure_not_link(&root.join("HotPE")).is_ok()
            && read_pe_install(root).is_ok_and(|install| install.is_some())
    })?;
    notify(-2, "正在删除U盘所有分区");
    let script = prepare_diskpart_script(
        machine,
        &selected,
        &[
            "clean".into(),
            "convert mbr".into(),
            "create partition primary".into(),
            "format quick fs=exfat".into(),
            "assign".into(),
        ],
    )?;
    match run_diskpart_script(machine, &script) {
        Ok(()) => wait_for(machine, id, verify_restored_media),
        Err(primary) => restore_using_legacy_tools(machine, id, notify)
            .and_then(|()| wait_for(machine, id, verify_restored_media))
            .with_context(|| {
                format!("DiskPart 还原失败：{primary:#}；无法通过旧版分区工具还原 U 盘。")
            }),
    }
}

fn restore_using_legacy_tools(
    machine: &Machine<'_>,
    id: &str,
    notify: &mut impl FnMut(i32, &str),
) -> Result<()> {
    // The primary attempt can have removed the marker. The confirmed physical ID still applies.
    fbplus_for_disk(machine, &selected_usb(machine, id)?)?;
    notify(-2, "正在初始化U盘");
    initialize_with_partassist(machine, id, &selected_usb(machine, id)?)?;

    notify(-2, "正在创建分区");
    let letter = available_restore_letter()?;
    partassist(machine, id, |number| {
        legacy_restore_data_args(number, letter)
    })?;
    let volume = wait_for(machine, id, |disk| legacy_restore_ntfs_volume(disk, letter))?;
    let current = selected_usb(machine, id)?;
    verify_legacy_format_mount(&current, letter, &volume, resolve_windows_volume)?;
    run(machine
        .bundle_tool("PECMD.EXE")
        .args(legacy_restore_format_args(letter)))?;
    Ok(())
}

fn fbplus_for_disk(machine: &Machine<'_>, disk: &RawDisk) -> Result<()> {
    run(machine
        .bundle_tool("fbplus.exe")
        .args(fbplus_raw_args(disk.number)))?;
    Ok(())
}

fn fbplus_raw_args(number: u32) -> [String; 6] {
    [
        format!("(hd{number})"),
        "format".into(),
        "--force".into(),
        "--raw".into(),
        "--fat32".into(),
        "--align".into(),
    ]
}

type PartAssistArguments = fn(u32) -> Vec<String>;

const LEGACY_MBR_COMMANDS: [PartAssistArguments; 3] = [
    |number| vec![format!("/hd:{number}"), "/del:all".into()],
    |number| vec![format!("/init:{number}")],
    |number| vec![format!("/rebuildmbr:{number}"), "/mbrtype:2".into()],
];

fn legacy_mbr_requires_init(disk: &RawDisk) -> Result<bool> {
    ensure!(disk.partitions.is_empty(), "U 盘上的旧分区尚未删除。");
    let raw = disk.style.eq_ignore_ascii_case("RAW");
    ensure!(
        raw || disk.style.eq_ignore_ascii_case("MBR"),
        "U 盘未保留可识别的 RAW 或 MBR 布局。"
    );
    Ok(raw)
}

fn require_empty_legacy_layout(disk: &RawDisk, allow_raw: bool) -> Result<RawDisk> {
    let needs_init = legacy_mbr_requires_init(disk)?;
    ensure!(allow_raw || !needs_init, "分区助手未建立空的 MBR 布局。");
    Ok(disk.clone())
}

fn initialize_with_partassist(machine: &Machine<'_>, id: &str, current: &RawDisk) -> Result<()> {
    prepare_legacy_mbr(
        current,
        |disk, args| partassist_for_disk(machine, disk, args),
        |allow_raw| {
            // The first snapshot can still show the pre-delete RAW placeholder.
            let mbr = wait_for(machine, id, |disk| require_empty_legacy_layout(disk, false));
            if allow_raw {
                mbr.or_else(|_| require_empty_legacy_layout(&selected_usb(machine, id)?, true))
            } else {
                mbr
            }
        },
    )
}

fn prepare_legacy_mbr(
    current: &RawDisk,
    mut run: impl FnMut(&RawDisk, PartAssistArguments) -> Result<()>,
    mut read_empty_layout: impl FnMut(bool) -> Result<RawDisk>,
) -> Result<()> {
    let [delete, initialize, rebuild] = LEGACY_MBR_COMMANDS;
    // PartAssist can require deletion even when Windows reports an empty RAW disk.
    run(current, delete)?;
    let empty = read_empty_layout(true)?;
    let mbr = if legacy_mbr_requires_init(&empty)? {
        run(&empty, initialize)?;
        read_empty_layout(false)?
    } else {
        empty
    };
    run(&mbr, rebuild)?;
    read_empty_layout(false)?;
    Ok(())
}

fn legacy_restore_data_args(number: u32, letter: char) -> Vec<String> {
    vec![
        format!("/hd:{number}"),
        "/cre".into(),
        "/size:auto".into(),
        "/pri".into(),
        "/align".into(),
        "/fs:NTFS".into(),
        format!("/letter:{letter}:"),
    ]
}

fn legacy_restore_format_args(letter: char) -> [String; 2] {
    ["DFMT".into(), format!("{letter}:,exFAT,")]
}

fn first_free_restore_letter(occupied: u32) -> Option<char> {
    b"FGHIJKLMNOPQRSTUVWXYZABCDE"
        .iter()
        .copied()
        .find(|&letter| occupied & (1 << (letter - b'A')) == 0)
        .map(char::from)
}

#[cfg(windows)]
fn available_restore_letter() -> Result<char> {
    use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

    // SAFETY: GetLogicalDrives takes no arguments and reads the current drive map.
    let occupied = unsafe { GetLogicalDrives() };
    if occupied == 0 {
        return Err(std::io::Error::last_os_error()).context("无法读取已占用的盘符。");
    }
    first_free_restore_letter(occupied).context("没有可分配给 U 盘的盘符。")
}

#[cfg(not(windows))]
fn available_restore_letter() -> Result<char> {
    bail!("Windows 盘符不可用。")
}

fn legacy_restore_ntfs_volume(disk: &RawDisk, letter: char) -> Result<PathBuf> {
    let [data] = disk.partitions.as_slice() else {
        bail!("分区助手未建立单个 NTFS 数据分区。");
    };
    ensure!(
        disk.style.eq_ignore_ascii_case("MBR")
            && data.number == 1
            && data.mbr_type == 0x07
            && !data.active
            && data.file_system.trim().eq_ignore_ascii_case("NTFS")
            && data.drive_letter() == Some(letter),
        "分区助手未建立预期盘符的普通 NTFS 数据分区。"
    );
    data.volume_guid_root()
        .context("无法验证新数据分区的卷标识。")
}

fn verify_legacy_format_mount(
    disk: &RawDisk,
    letter: char,
    expected_volume: &Path,
    resolve: impl FnOnce(&Path) -> Result<(PathBuf, PathBuf)>,
) -> Result<()> {
    ensure!(
        legacy_restore_ntfs_volume(disk, letter)? == expected_volume,
        "U 盘数据分区的卷标识已改变。"
    );
    verify_data_mount(letter, expected_volume, resolve)
}

fn verify_data_mount(
    letter: char,
    expected_volume: &Path,
    resolve: impl FnOnce(&Path) -> Result<(PathBuf, PathBuf)>,
) -> Result<()> {
    let (_, actual_volume) = resolve(Path::new(&format!("{letter}:\\")))?;
    ensure!(
        actual_volume
            .to_str()
            .zip(expected_volume.to_str())
            .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected)),
        "U 盘数据盘符已变更到其他卷。"
    );
    Ok(())
}

fn require_restorable_hotpe(
    disk: &RawDisk,
    mut has_hotpe: impl FnMut(&Path) -> bool,
) -> Result<()> {
    // Read the marker on the selected volume even if its drive letter changes.
    // Restore can still identify HotPE when its EFI layout is damaged or missing.
    ensure!(
        disk.partitions
            .iter()
            .filter_map(RawPartition::volume_guid_root)
            .any(|root| has_hotpe(&root)),
        "无法在所选 U 盘的已验证卷上识别 HotPE 安装。"
    );
    ensure_supported_mbr(disk.size)
}

fn existing_update_layout(disk: &RawDisk) -> Result<(RawPartition, RawPartition)> {
    let (data, efi) = if disk.style.eq_ignore_ascii_case("MBR") {
        let [first, second] = disk.partitions.as_slice() else {
            bail!("需要包含数据和 EFI 两个分区的 HotPE 布局。");
        };
        // The live Windows partition numbers can change when a sealed USB disk
        // is attached again. HotPE places its data extent before the EFI extent.
        let (data, efi) = if first.offset < second.offset {
            (first, second)
        } else {
            (second, first)
        };
        ensure!(
            data.number != 0
                && efi.number != 0
                && data.number != efi.number
                && data.mbr_type == 0x07
                && !data.active
                && data.offset > 0
                && data.size > 0
                && data
                    .offset
                    .checked_add(data.size)
                    .is_some_and(|end| end <= efi.offset)
                && (32 * MIB..=32 * 1024 * MIB).contains(&efi.size)
                && efi
                    .offset
                    .checked_add(efi.size)
                    .is_some_and(|end| end <= disk.size),
            "无法识别原 HotPE 数据分区和 EFI 分区的物理范围。"
        );
        (data.clone(), efi.clone())
    } else {
        dual_layout(disk)?
    };
    ensure!(
        data.is_exfat() || data.file_system.eq_ignore_ascii_case("NTFS"),
        "无法识别 HotPE 数据分区格式。"
    );
    efi_type(disk, &efi)?;
    Ok((data, efi))
}

fn require_existing(disk: &RawDisk) -> Result<(RawPartition, RawPartition)> {
    let (data, efi) = existing_update_layout(disk)?;
    let root = data
        .volume_guid_root()
        .or_else(|| data.root())
        .context("HotPE 数据分区无法访问。")?;
    ensure_not_link(&root.join("HotPE"))?;
    ensure!(
        read_pe_install(&root)?.is_some(),
        "所选 U 盘上没有可以识别的 HotPE 安装。"
    );
    Ok((data, efi))
}

fn require_numbered_update_layout(
    disk: &RawDisk,
    data: &RawPartition,
    efi: &RawPartition,
) -> Result<()> {
    const UNVERIFIED: &str = "EFI 分区编号与现有写入布局不一致，无法安全更新。";
    // Recognizing the roles at new Windows ordinals does not establish the
    // numbered DiskPart targets used by the current update transaction.
    let (numbered_data, numbered_efi) = dual_layout(disk).context(UNVERIFIED)?;
    ensure!(&numbered_data == data && &numbered_efi == efi, UNVERIFIED);
    Ok(())
}

fn update(
    machine: &Machine<'_>,
    id: &str,
    extracted: &Path,
    scratch: tempfile::TempDir,
    release: u64,
    notify: &mut impl FnMut(i32, &str),
) -> Result<()> {
    let disk = selected_usb(machine, id)?;
    let (data, efi) = require_existing(&disk)?;
    let data_root = data.root().context("HotPE 数据分区没有盘符。")?;
    let data_volume = data.volume_guid_root();
    ensure!(
        data_volume.is_some() || data.volume_roots().all(|root| root == data_root),
        "HotPE 数据分区的卷标识不一致。"
    );
    let layout = efi_type(&disk, &efi)?;
    let target = EfiUpdateTarget::new(&efi, layout)?;
    let sealed_access = if layout == EfiType::Mbr(0xef) && efi.active {
        match sealed_update_access(&disk, &data, &efi, data_volume.as_deref(), false) {
            Ok(access) => Some(access),
            Err(error) => {
                require_numbered_update_layout(&disk, &data, &efi)
                    .with_context(|| format!("无法验证已封闭的 EFI 卷：{error:#}"))?;
                None
            }
        }
    } else {
        require_numbered_update_layout(&disk, &data, &efi)?;
        None
    };
    let sealed = sealed_access.is_some();
    let efi_before = scratch.path().join("efi-before");
    let data_before = scratch.path().join("data-before");
    let backup_root = data_volume.as_deref().unwrap_or(&data_root);
    let mut data_backup = DataBackup::new(backup_root, &data_before)?;
    notify(1, "正在清理EFI分区");
    let seal = || {
        if sealed {
            Ok(())
        } else {
            seal_efi(machine, id, efi.number, layout, None, Some(&target))
        }
    };
    let mut access = match sealed_access {
        Some(access) => access,
        None => match expose_efi(machine, id, &target, data_volume.as_deref()) {
            Ok(access) => access,
            Err(error) => {
                if let Err(rollback) = seal() {
                    let retained = scratch.keep();
                    bail!(
                        "{error:#}；恢复 EFI 分区标记失败：{rollback:#}。备份保留在 {retained:?}。"
                    );
                }
                return Err(error);
            }
        },
    };
    let readback = |access: &EfiUpdateAccess, disk: &RawDisk, formatted| {
        if let EfiUpdateAccess::SealedVolume { root, boot } = access {
            let (current_data, current_efi) = sealed_update_layout(disk, &data, &efi)?;
            let current = sealed_update_access(
                disk,
                &current_data,
                &current_efi,
                data_volume.as_deref(),
                true,
            )?;
            ensure!(
                matches!(&current, EfiUpdateAccess::SealedVolume { root: actual, boot: current_boot }
                    if actual == root && current_boot == boot),
                "已封闭 EFI 的启动扇区已变化。"
            );
            Ok(current)
        } else {
            access.readback(&target, disk, &data_root, data_volume.as_deref(), formatted)
        }
    };

    let mut efi_changed = false;
    let mut efi_rekey_pending = false;
    let mut data_changed = false;
    let outcome = (|| {
        readback(&access, &selected_usb(machine, id)?, false)?;
        // Hidden EFI mounts contain generated system directories that are
        // recreated by Windows. Capture all ordinary existing EFI files.
        copy_tree(access.root(), &efi_before, is_generated_volume_entry)?;
        ensure!(
            is_hotpe_efi(&efi_before)?,
            "EFI 分区不是可识别的 HotPE 启动分区。"
        );

        let current = selected_usb(machine, id)?;
        readback(&access, &current, false)?;
        if sealed {
            efi_changed = true;
            clear_efi(access.root())?;
        } else {
            let script = prepare_diskpart_script(
                machine,
                &current,
                &[
                    format!("select partition {}", efi.number),
                    "format quick fs=fat32 label=EFI".into(),
                ],
            )?;
            efi_changed = true;
            run_diskpart_script(machine, &script)?;
            // Windows can assign a different filesystem GUID on format. The
            // physical extent and GPT partition identifier must remain the same.
            efi_rekey_pending = true;
            access = wait_for(machine, id, |disk| readback(&access, disk, true))?;
            efi_rekey_pending = false;
        }

        notify(1, "正在更新EFI分区");
        readback(&access, &selected_usb(machine, id)?, false)?;
        write_efi(extracted, access.root())?;
        readback(&access, &selected_usb(machine, id)?, false)?;
        file_matches(
            &access.root().join("HotPE/boot.wim"),
            &extracted.join("HotPE/boot.wim"),
        )?;
        if !sealed && target.requires_letter() {
            // Formatting FAT32 regenerates the PBR. Restore BOOTMGR code on
            // the same partition that contains the loader and is marked active.
            install_legacy_pbr(machine, id, access.root(), &target)?;
        }
        notify(1, "正在更新数据分区");
        let current = selected_usb(machine, id)?;
        readback(&access, &current, false)?;
        let write_root: &Path = match &access {
            EfiUpdateAccess::Letter(_) => &data_root,
            EfiUpdateAccess::Volume(_) | EfiUpdateAccess::SealedVolume { .. } => {
                data_volume.as_deref().context("无法确认 HotPE 数据卷。")?
            }
        };
        data_changed = true;
        write_data(machine, extracted, write_root, release, true)?;
        readback(&access, &selected_usb(machine, id)?, false)?;
        ensure!(
            read_pe_install(write_root)?.and_then(|data| data.release_id) == Some(release),
            "U 盘版本校验失败。"
        );
        Ok(())
    })();

    if let Err(error) = outcome {
        let mut rollback_errors = Vec::new();
        if data_changed {
            let restore = selected_usb(machine, id)
                .and_then(|disk| {
                    if sealed {
                        let (current_data, _) = sealed_update_layout(&disk, &data, &efi)?;
                        let root = data_volume
                            .as_deref()
                            .context("无法确认原 HotPE 数据卷标识。")?;
                        return verify_data_volume_extent(disk.number, &current_data, root);
                    }
                    if data_volume.is_none() {
                        readback(&access, &disk, false)?;
                    }
                    check_data_rollback(
                        &disk,
                        data.number,
                        data_volume.as_deref(),
                        &data_root,
                        access.root(),
                    )
                })
                .and_then(|()| data_backup.restore());
            if let Err(restore) = restore {
                rollback_errors.push(format!("数据分区：{restore:#}"));
            }
        }
        if efi_changed {
            let restore: Result<()> = (|| {
                let rollback = wait_for(machine, id, |disk| {
                    readback(&access, disk, efi_rekey_pending)
                })?;
                clear_efi(rollback.root())?;
                readback(&rollback, &selected_usb(machine, id)?, false)?;
                copy_tree(&efi_before, rollback.root(), |_| false)?;
                readback(&rollback, &selected_usb(machine, id)?, false)?;
                if !sealed && target.requires_letter() {
                    install_legacy_pbr(machine, id, rollback.root(), &target)?;
                }
                Ok(())
            })();
            if let Err(restore) = restore {
                rollback_errors.push(format!("EFI 分区：{restore:#}"));
            }
        }
        if !rollback_errors.is_empty() {
            let recovery = scratch.keep();
            let seal = seal();
            bail!(
                "{error:#}；恢复 U 盘失败：{}。备份保留在 {recovery:?}。{}",
                rollback_errors.join("；"),
                describe_seal(seal)
            );
        }
        if let Err(seal) = seal() {
            let retained = scratch.keep();
            bail!("{error:#}；恢复 EFI 分区标记失败：{seal:#}。备份保留在 {retained:?}。");
        }
        return Err(error);
    }

    if let Err(error) = seal() {
        let retained = scratch.keep();
        bail!("文件已写入，无法恢复 EFI 分区标记：{error:#}。备份保留在 {retained:?}。");
    }
    notify(2, "正在清理退出");
    Ok(())
}

fn describe_seal(result: Result<()>) -> String {
    match result {
        Ok(()) => String::new(),
        Err(error) => format!("恢复 EFI 分区标记失败：{error:#}。"),
    }
}

struct DataBackup<'a> {
    root: &'a Path,
    saved: &'a Path,
    present: Vec<&'static str>,
    metadata: Vec<DataEntryMetadata>,
}

impl<'a> DataBackup<'a> {
    fn new(root: &'a Path, saved: &'a Path) -> Result<Self> {
        fs::create_dir(saved)?;
        let mut present = Vec::new();
        let mut metadata = Vec::new();
        for name in DATA_ENTRIES {
            let source = root.join(name);
            match fs::symlink_metadata(&source) {
                Ok(_) => {
                    DataEntryMetadata::capture(root, &source, &mut metadata)?;
                    copy_tree(&source, &saved.join(name), |_| false)?;
                    present.push(name);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Self {
            root,
            saved,
            present,
            metadata,
        })
    }

    fn restore(&mut self) -> Result<()> {
        for name in DATA_ENTRIES {
            let destination = self.root.join(name);
            remove_entry(&destination)?;
            if self.present.contains(&name) {
                copy_tree(&self.saved.join(name), &destination, |_| false)?;
            }
        }
        for entry in &self.metadata {
            entry.restore(self.root)?;
        }
        Ok(())
    }
}

fn clear_efi(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if !is_generated_volume_entry(&path) {
            remove_entry(&path)?;
        }
    }
    Ok(())
}

fn remove_entry(path: &Path) -> Result<()> {
    ensure_not_link(path)?;
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn is_generated_volume_entry(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("System Volume Information")
                || name.eq_ignore_ascii_case("$RECYCLE.BIN")
        })
}

fn has_matching_efi_loader(
    root: &Path,
    matches: impl Fn(&Path, &fs::Metadata) -> bool,
) -> Result<bool> {
    let directory = root.join("EFI/boot");
    if !directory.is_dir() {
        return Ok(false);
    }
    ensure_not_link(&root.join("EFI"))?;
    ensure_not_link(&directory)?;
    for file in fs::read_dir(directory)? {
        let file = file?;
        let path = file.path();
        let metadata = file.metadata()?;
        if metadata.is_file() && matches(&path, &metadata) {
            ensure_not_link(&path)?;
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_removable_efi_loader(root: &Path) -> Result<bool> {
    // UEFI uses the architecture-specific default when no boot file is specified.
    has_matching_efi_loader(root, |path, metadata| {
        metadata.len() > 0
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    ["BOOTX64.EFI", "BOOTIA32.EFI", "BOOTAA64.EFI"]
                        .iter()
                        .any(|default| name.eq_ignore_ascii_case(default))
                })
    })
}

fn is_hotpe_efi(root: &Path) -> Result<bool> {
    use std::io::Read;

    if !has_matching_efi_loader(root, |path, _| {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("efi"))
    })? {
        return Ok(false);
    }
    let wim = root.join("HotPE/boot.wim");
    ensure_not_link(&root.join("HotPE"))?;
    ensure_not_link(&wim)?;
    if fs::metadata(&wim).is_ok_and(|info| info.is_file() && info.len() > 0) {
        return Ok(true);
    }

    // A damaged HotPE WIM can be repaired if the old BCD still identifies it.
    // Do not format a generic EFI partition solely because it has BOOTX64.EFI.
    let bcd = root.join("Boot/BCD");
    ensure_not_link(&root.join("Boot"))?;
    ensure_not_link(&bcd)?;
    if !bcd.is_file() {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    fs::File::open(bcd)?
        .take(16 * MIB)
        .read_to_end(&mut bytes)?;
    Ok(bcd_references_hotpe(&bytes))
}

fn bcd_references_hotpe(bytes: &[u8]) -> bool {
    const WIM_PATH: &[u8] = br"\hotpe\boot.wim";
    bytes.windows(WIM_PATH.len() * 2).any(|candidate| {
        candidate
            .as_chunks::<2>()
            .0
            .iter()
            .zip(WIM_PATH)
            .all(|(utf16, ascii)| utf16[0].eq_ignore_ascii_case(ascii) && utf16[1] == 0)
    })
}

fn boot_payload_size(source: &Path) -> Result<u64> {
    fn size(path: &Path) -> Result<u64> {
        if !path.exists() {
            return Ok(0);
        }
        ensure_not_link(path)?;
        let info = fs::metadata(path)?;
        if info.is_file() {
            ensure!(
                info.len() <= u64::from(u32::MAX),
                "FAT32 不支持镜像中的大型文件 {path:?}。"
            );
            // Cluster rounding makes the preflight estimate conservative.
            return Ok(info.len().next_multiple_of(4096));
        }
        ensure!(info.is_dir(), "启动文件中存在未知条目 {path:?}。");
        let mut total = 4096_u64;
        for child in fs::read_dir(path)? {
            total = total
                .checked_add(size(&child?.path())?)
                .context("启动文件容量无效。")?;
        }
        Ok(total)
    }

    let mut total = size(&source.join("HotPE/boot.wim"))?;
    for name in [
        "EFI",
        "Boot",
        "bootmgr",
        "bootmgr.efi",
        "ntldr",
        "ventoy.dat",
    ] {
        total = total
            .checked_add(size(&source.join(name))?)
            .context("启动文件容量无效。")?;
    }
    if !source.join("ntldr").exists() {
        total = total
            .checked_add(size(&source.join("bootmgr"))?)
            .context("启动文件容量无效。")?;
    }
    Ok(total)
}

fn write_efi(source: &Path, volume: &Path) -> Result<()> {
    for name in [
        "EFI",
        "Boot",
        "bootmgr",
        "bootmgr.efi",
        "ntldr",
        "ventoy.dat",
    ] {
        let path = source.join(name);
        if path.exists() {
            copy_tree(&path, &volume.join(name), |_| false)?;
        }
    }
    if !volume.join("ntldr").exists() {
        copy_file(&source.join("bootmgr"), &volume.join("ntldr"))?;
    }
    let hotpe = volume.join("HotPE");
    ensure_not_link(&hotpe)?;
    fs::create_dir_all(&hotpe)?;
    copy_file(&source.join("HotPE/boot.wim"), &hotpe.join("boot.wim"))?;
    ensure!(
        has_removable_efi_loader(volume)?,
        "写入后的 EFI 分区缺少可移动介质的默认 UEFI 启动加载器。"
    );
    Ok(())
}

fn recover_fresh_efi_copy(
    native_error: anyhow::Error,
    source: &Path,
    payload: &Path,
    copy: impl FnOnce(&Path) -> Result<PathBuf>,
) -> Result<()> {
    let permission_denied = native_error.chain().any(|error| {
        error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
    });
    if !permission_denied && !native_error.is::<ReadonlyFileReplacement>() {
        return Err(native_error);
    }

    (|| {
        fs::create_dir(payload)?;
        write_efi(source, payload)?;
        let readback = copy(payload)?;
        verify_efi_payload(payload, &readback)
    })()
    .with_context(|| format!("原生 EFI 文件写入失败：{native_error:#}；备用写入失败。"))
}

struct FreshEfiCopy<'a> {
    machine: &'a Machine<'a>,
    id: &'a str,
    data_root: &'a Path,
    efi_root: &'a Path,
    #[cfg_attr(not(windows), allow(dead_code))]
    data: &'a RawPartition,
    efi: &'a RawPartition,
}

impl FreshEfiCopy<'_> {
    fn copy(&self, payload: &Path) -> Result<PathBuf> {
        let source = payload.to_str().context("分区助手不支持启动文件的路径。")?;
        let (disk, volume) = self.check(payload)?;
        fs::read_dir(&volume).context("无法读取所选 EFI 卷以校验写入结果。")?;
        let (mut command, temporary) = prepare_partassist(self.machine, &disk, |number| {
            vec![
                format!("/hd:{number}"),
                "/whide:1".into(),
                format!("/src:{source}"),
            ]
        })?;
        match run_partassist(&mut command, temporary.path()) {
            Ok(()) => Ok(self.check(payload)?.1),
            #[cfg(windows)]
            Err(error) => omnifs::recover(self, payload)
                .with_context(|| format!("分区助手备用写入失败：{error:#}")),
            #[cfg(not(windows))]
            Err(error) => Err(error),
        }
    }

    fn check(&self, payload: &Path) -> Result<(RawDisk, PathBuf)> {
        let disk = selected_usb_with_inputs(self.machine, self.id, &[payload])?;
        let volume = fresh_efi_readback_root(&disk, self.data_root, self.efi_root, self.efi)?;
        check_efi_mount(self.efi_root, &volume)?;
        Ok((disk, volume))
    }
}

fn fresh_efi_readback_root(
    disk: &RawDisk,
    data_root: &Path,
    efi_root: &Path,
    expected: &RawPartition,
) -> Result<PathBuf> {
    let (data, efi) = dual_layout(disk)?;
    require_filesystems(&data, &efi)?;
    let volume = expected
        .volume_guid_root()
        .context("无法确认原 EFI 分区的卷标识。")?;
    ensure!(
        disk.style.eq_ignore_ascii_case("MBR")
            && data_root != efi_root
            && data.mbr_type == 0x07
            && !data.active
            && data.root().as_deref() == Some(data_root)
            && data.volume_guid_root().as_deref() != Some(volume.as_path())
            && matches!(efi.mbr_type, 0x0b | 0x0c)
            && efi.mbr_type == expected.mbr_type
            && expected.offset > 0
            && efi.offset == expected.offset
            && efi.size == expected.size
            && efi.root().as_deref() == Some(efi_root)
            && efi.volume_guid_root().as_deref() == Some(volume.as_path()),
        "无法确认目标仍为所选 U 盘的活动 FAT32 EFI 分区。"
    );
    Ok(volume)
}

fn check_efi_mount(root: &Path, expected: &Path) -> Result<()> {
    let (_, actual) = resolve_windows_volume(root)?;
    ensure!(
        actual
            .to_str()
            .zip(expected.to_str())
            .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected)),
        "EFI 分区的盘符已重新分配。"
    );
    Ok(())
}

fn verify_efi_payload(source: &Path, written: &Path) -> Result<()> {
    ensure_not_link(written)?;
    if source.is_dir() {
        ensure!(written.is_dir(), "EFI 启动目录未写入 {written:?}。");
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            verify_efi_payload(&entry.path(), &written.join(entry.file_name()))?;
        }
    } else {
        ensure!(written.is_file(), "EFI 启动文件未写入 {written:?}。");
        file_matches(written, source)?;
    }
    Ok(())
}

fn write_data(
    machine: &Machine<'_>,
    source: &Path,
    volume: &Path,
    release: u64,
    updating: bool,
) -> Result<()> {
    copy_data_payload(source, volume, updating)?;
    write_pe_install(volume, "UDisk", release)?;
    set_hidden(machine, &volume.join("HotPE"), true)?;
    for file in ["AUTORUN.INF", "HotPE.ico"] {
        set_hidden(machine, &volume.join(file), false)?;
    }
    Ok(())
}

fn copy_data_payload(source: &Path, volume: &Path, updating: bool) -> Result<()> {
    let hotpe = volume.join("HotPE");
    copy_tree(&source.join("HotPE"), &hotpe, |path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("boot.wim"))
            || (updating
                && path.to_str().is_some_and(|name| {
                    (name.eq_ignore_ascii_case("wallpaper.jpg")
                        && hotpe.join("wallpaper.jpg").exists())
                        || (name.eq_ignore_ascii_case("confi.ini")
                            && hotpe.join("confi.ini").exists())
                }))
    })?;
    for file in ["AUTORUN.INF", "HotPE.ico"] {
        if source.join(file).exists() {
            copy_file(&source.join(file), &volume.join(file))?;
        }
    }
    let modules = volume.join("HotProgMods");
    ensure_not_link(&modules)?;
    fs::create_dir_all(&modules)?;
    if updating {
        migrate_hpm(volume)?;
    }
    if source.join("HotProgMods").is_dir() {
        copy_tree(&source.join("HotProgMods"), &modules, |path| {
            updating && existing_module(&modules, path)
        })?;
    }
    if updating {
        remove_obsolete_base_modules(volume)?;
    }
    Ok(())
}

fn legacy_boot_partitions(
    disk: &RawDisk,
    boot_root: &Path,
    expected: Option<&EfiUpdateTarget<'_>>,
) -> Result<(RawPartition, RawPartition)> {
    let (data, efi) = match expected {
        Some(expected) => expected.partitions(disk)?,
        None => dual_layout(disk)?,
    };
    ensure!(
        disk.style.eq_ignore_ascii_case("MBR")
            && efi.active
            && efi.is_fat32()
            && efi.root().as_deref() == Some(boot_root),
        "目标不是包含 BOOTMGR 的活动 FAT32 分区。"
    );
    Ok((data, efi))
}

fn install_legacy_boot(machine: &Machine<'_>, id: &str, boot_root: &Path) -> Result<()> {
    let disk = selected_usb(machine, id)?;
    let (data, efi) = legacy_boot_partitions(&disk, boot_root, None)?;
    let target = EfiUpdateTarget::new(&efi, efi_type(&disk, &efi)?)?;
    let volume = efi.volume_guid_root().context("无法确认 EFI 卷标识。")?;
    check_efi_mount(boot_root, &volume)?;
    run(machine.bundle_tool("BOOTICE.exe").args([
        &format!("/DEVICE={}", disk.number),
        "/mbr",
        "/type=usbhdd+",
        "/install",
        "/quiet",
    ]))?;
    wait_for(machine, id, |disk| {
        let (current_data, _) = legacy_boot_partitions(disk, boot_root, Some(&target))?;
        ensure!(
            current_data.offset == data.offset
                && current_data.size == data.size
                && current_data.root() == data.root()
                && current_data.is_exfat(),
            "写入 USB-HDD+ 引导时数据分区已变化。"
        );
        Ok(())
    })?;
    install_legacy_pbr(machine, id, boot_root, &target)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PbrWriter {
    Bootsect,
    Bootice,
}

impl PbrWriter {
    fn arguments(self, letter: char) -> Vec<String> {
        match self {
            Self::Bootsect => vec!["/nt60".into(), format!("{letter}:")],
            Self::Bootice => vec![
                format!("/DEVICE={letter}:"),
                "/pbr".into(),
                "/type=bootmgr".into(),
                "/install".into(),
                "/quiet".into(),
            ],
        }
    }
}

fn legacy_pbr_writer(system_dir: &Path) -> Result<PbrWriter> {
    let path = system_dir.join("bootsect.exe");
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(PbrWriter::Bootice),
        Err(error) => Err(error).context("无法检查 Windows Bootsect 工具。"),
        Ok(metadata) => {
            ensure!(metadata.is_file(), "Windows Bootsect 路径不是普通文件。");
            for entry in path.ancestors() {
                ensure_not_link(entry)?;
            }
            Ok(PbrWriter::Bootsect)
        }
    }
}

fn install_legacy_pbr(
    machine: &Machine<'_>,
    id: &str,
    boot_root: &Path,
    expected: &EfiUpdateTarget<'_>,
) -> Result<()> {
    let disk = selected_usb(machine, id)?;
    let (_, efi) = legacy_boot_partitions(&disk, boot_root, Some(expected))?;
    let letter = efi.drive_letter().context("EFI 分区没有临时盘符。")?;
    let volume = efi.volume_guid_root().context("无法确认 EFI 卷标识。")?;
    check_efi_mount(boot_root, &volume)?;
    ensure_not_link(&boot_root.join("bootmgr"))?;
    ensure!(
        boot_root.join("bootmgr").is_file(),
        "目标分区没有 BOOTMGR 文件。"
    );
    let writer = legacy_pbr_writer(&machine.system_dir)?;
    let mut tool = match writer {
        PbrWriter::Bootsect => machine.system_tool("bootsect.exe"),
        PbrWriter::Bootice => machine.bundle_tool("BOOTICE.exe"),
    };
    run(tool.args(writer.arguments(letter)))?;
    let current = selected_usb(machine, id)?;
    let (_, efi) = legacy_boot_partitions(&current, boot_root, Some(expected))?;
    ensure!(
        efi.drive_letter() == Some(letter) && efi.volume_guid_root().as_deref() == Some(&volume),
        "写入启动分区时 USB 访问路径已改变。"
    );
    super::usb_boot::verify_pbr(current.number, &efi, boot_root)
}

fn check_roots(machine: &Machine<'_>, id: &str, data_root: &Path, efi_root: &Path) -> Result<()> {
    let disk = selected_usb(machine, id)?;
    check_disk_roots(&disk, data_root, efi_root)
}

fn check_disk_roots(disk: &RawDisk, data_root: &Path, efi_root: &Path) -> Result<()> {
    let (data, efi) = dual_layout(disk)?;
    ensure!(
        data.root().as_deref() == Some(data_root)
            && efi.volume_roots().any(|root| root == efi_root),
        "U 盘分区访问路径已变化，请刷新后重试。"
    );
    Ok(())
}

fn check_data_volume(disk: &RawDisk, number: u32, expected: &Path) -> Result<()> {
    let mut matching = disk.partitions.iter().filter(|part| part.number == number);
    let partition = matching.next().context("找不到原 HotPE 数据分区。")?;
    ensure!(
        matching.next().is_none() && partition.volume_guid_root().as_deref() == Some(expected),
        "HotPE 数据卷标识已变化。"
    );
    Ok(())
}

fn check_data_rollback(
    disk: &RawDisk,
    number: u32,
    volume: Option<&Path>,
    data_root: &Path,
    efi_root: &Path,
) -> Result<()> {
    if let Some(volume) = volume {
        // The backup targets a specific volume even when the EFI mount or data letter is gone.
        check_data_volume(disk, number, volume)
    } else {
        check_disk_roots(disk, data_root, efi_root)
    }
}

fn dual_layout(disk: &RawDisk) -> Result<(RawPartition, RawPartition)> {
    ensure!(
        disk.partitions.len() == 2,
        "需要包含数据和 EFI 两个分区的 HotPE 布局。"
    );
    let efi = disk
        .partitions
        .iter()
        .find(|part| part.number == 2)
        .context("找不到第二个 EFI 分区。")?;
    let data = disk
        .partitions
        .iter()
        .find(|part| part.number == 1)
        .or_else(|| {
            disk.partitions.iter().find(|data| {
                // USB-HDD+ can move the first data extent to MBR table slot 4.
                disk.style.eq_ignore_ascii_case("MBR")
                    && data.number == 4
                    && data.mbr_type == 0x07
                    && !data.active
                    && (data.is_exfat() || data.file_system.eq_ignore_ascii_case("NTFS"))
                    && data.offset > 0
                    && data.size > 0
                    && data
                        .offset
                        .checked_add(data.size)
                        .is_some_and(|end| end <= efi.offset)
                    && efi.active
                    && (efi.mbr_type == 0xef
                        || (matches!(efi.mbr_type, 0x0b | 0x0c) && efi.is_fat32()))
            })
        })
        .context("找不到 HotPE 数据分区。")?;
    ensure!(
        efi.size >= 32 * MIB && efi.size <= 32 * 1024 * MIB,
        "EFI 分区大小无效。"
    );
    Ok((data.clone(), efi.clone()))
}

fn require_filesystems(data: &RawPartition, efi: &RawPartition) -> Result<()> {
    ensure!(
        data.is_exfat() && data.root().is_some(),
        "创建 HotPE exFAT 数据分区失败。"
    );
    ensure!(
        efi.is_fat32() && efi.active && efi.root().is_some(),
        "创建 HotPE FAT32 EFI 分区失败。"
    );
    Ok(())
}

fn verify_fresh_media(disk: &RawDisk, data_root: &Path) -> Result<()> {
    let (data, efi) = dual_layout(disk)?;
    ensure!(
        disk.style.eq_ignore_ascii_case("MBR")
            && data.mbr_type == 0x07
            && data.is_exfat()
            && !data.active
            && data.root().as_deref() == Some(data_root),
        "未能验证制作完成后的 exFAT 数据分区。"
    );
    // Windows may hide the filesystem after changing the partition type.
    // The FAT32 filesystem was already verified before sealing it.
    ensure!(
        efi.mbr_type == 0xef && efi.active && efi.drive_letter().is_none(),
        "制作完成后的 EFI 分区标记、激活状态或盘符无效。"
    );
    Ok(())
}

fn verify_restored_media(disk: &RawDisk) -> Result<()> {
    ensure!(
        disk.style.eq_ignore_ascii_case("MBR")
            && matches!(disk.partitions.as_slice(), [data]
                if data.number == 1
                    && data.mbr_type == 0x07
                    && !data.active
                    && data.is_exfat()
                    && data.drive_letter().is_some()),
        "未能验证还原后的 U 盘布局。"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EfiType {
    Mbr(u8),
    Gpt { esp: bool },
}

fn efi_type(disk: &RawDisk, partition: &RawPartition) -> Result<EfiType> {
    if disk.style.eq_ignore_ascii_case("MBR")
        && (partition.mbr_type == 0xef
            || (partition.is_fat32() && matches!(partition.mbr_type, 0x0b | 0x0c)))
    {
        return Ok(EfiType::Mbr(partition.mbr_type));
    }
    let guid = partition.gpt_type.trim_matches(['{', '}']);
    if disk.style.eq_ignore_ascii_case("GPT")
        && valid_guid(guid)
        && (guid.eq_ignore_ascii_case(GPT_EFI)
            || (guid.eq_ignore_ascii_case(GPT_DATA) && partition.is_fat32()))
    {
        return Ok(EfiType::Gpt {
            esp: guid.eq_ignore_ascii_case(GPT_EFI),
        });
    }
    bail!("无法安全识别 U 盘 EFI 分区类型。")
}

impl EfiType {
    fn visible(self) -> Self {
        match self {
            Self::Mbr(0xef) => Self::Mbr(0x0c),
            Self::Gpt { esp: true } => Self::Gpt { esp: false },
            already_visible => already_visible,
        }
    }

    fn diskpart_id(self) -> String {
        match self {
            Self::Mbr(id) => format!("{id:02x}"),
            Self::Gpt { esp } => if esp { GPT_EFI } else { GPT_DATA }.to_owned(),
        }
    }

    fn matches(self, partition: &RawPartition) -> bool {
        match self {
            Self::Mbr(id) => partition.mbr_type == id,
            Self::Gpt { .. } => partition
                .gpt_type
                .trim_matches(['{', '}'])
                .eq_ignore_ascii_case(&self.diskpart_id()),
        }
    }
}

struct EfiUpdateTarget<'a> {
    original: &'a RawPartition,
    kind: EfiType,
}

impl<'a> EfiUpdateTarget<'a> {
    fn new(original: &'a RawPartition, kind: EfiType) -> Result<Self> {
        ensure!(original.offset > 0, "无法确认 EFI 分区的起始偏移。");
        if matches!(kind, EfiType::Gpt { .. }) {
            ensure!(
                gpt_partition_guid(original).is_some(),
                "无法确认 EFI 分区的 GPT 标识。"
            );
        }
        Ok(Self { original, kind })
    }

    fn requires_letter(&self) -> bool {
        matches!(self.kind, EfiType::Mbr(_)) && self.original.active
    }

    fn partitions(&self, disk: &RawDisk) -> Result<(RawPartition, RawPartition)> {
        let (data, efi) = dual_layout(disk)?;
        let expected_style = match self.kind {
            EfiType::Mbr(_) => "MBR",
            EfiType::Gpt { .. } => "GPT",
        };
        ensure!(
            disk.style.eq_ignore_ascii_case(expected_style)
                && efi.number == self.original.number
                && efi.offset == self.original.offset
                && efi.size == self.original.size
                && efi.active == self.original.active,
            "EFI 分区位置、大小或引导状态已变化。"
        );
        if matches!(self.kind, EfiType::Gpt { .. }) {
            ensure!(
                gpt_partition_guid(&efi)
                    .zip(gpt_partition_guid(self.original))
                    .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected)),
                "EFI 分区的 GPT 标识已变化。"
            );
        }
        Ok((data, efi))
    }

    fn unlettered_access(
        &self,
        disk: &RawDisk,
        data_volume: Option<&Path>,
    ) -> Result<EfiUpdateAccess> {
        ensure!(
            self.original.drive_letter().is_none() && !self.requires_letter(),
            "此 EFI 更新需要已验证的盘符。"
        );
        let (data, efi) = self.partitions(disk)?;
        ensure!(
            self.kind.visible().matches(&efi) && efi.is_fat32() && efi.drive_letter().is_none(),
            "无法确认无盘符 EFI 分区的临时布局。"
        );
        let volume = update_efi_volume(&data, &efi, data_volume)?;
        if let Some(original) = self.original.volume_guid_root() {
            ensure!(volume == original, "EFI 卷标识已变化。");
        }
        Ok(EfiUpdateAccess::Volume(volume))
    }
}

fn gpt_partition_guid(partition: &RawPartition) -> Option<&str> {
    let guid = partition.partition_guid.as_str();
    let guid = guid
        .strip_prefix('{')
        .and_then(|guid| guid.strip_suffix('}'))
        .unwrap_or(guid);
    (valid_guid(guid) && guid != "00000000-0000-0000-0000-000000000000").then_some(guid)
}

enum EfiUpdateAccess {
    Letter(PathBuf),
    Volume(PathBuf),
    SealedVolume { root: PathBuf, boot: [u8; 32] },
}

impl EfiUpdateAccess {
    fn root(&self) -> &Path {
        match self {
            Self::Letter(root) | Self::Volume(root) | Self::SealedVolume { root, .. } => root,
        }
    }

    fn readback(
        &self,
        target: &EfiUpdateTarget<'_>,
        disk: &RawDisk,
        data_root: &Path,
        data_volume: Option<&Path>,
        rekeyed_by_format: bool,
    ) -> Result<Self> {
        let (data, efi) = target.partitions(disk)?;
        ensure!(
            target.kind.visible().matches(&efi) && efi.is_fat32(),
            "EFI 分区不是可访问的 FAT32。"
        );
        match self {
            Self::Letter(root) => {
                ensure!(
                    data.root().as_deref() == Some(data_root)
                        && efi.root().as_deref() == Some(root),
                    "U 盘分区访问路径已变化，请刷新后重试。"
                );
                if let Some(volume) = data_volume {
                    check_data_volume(disk, data.number, volume)?;
                }
                Ok(Self::Letter(root.clone()))
            }
            Self::Volume(root) => {
                let actual = update_efi_volume(&data, &efi, data_volume)?;
                ensure!(rekeyed_by_format || actual == *root, "EFI 卷标识已变化。");
                Ok(Self::Volume(actual))
            }
            Self::SealedVolume { .. } => bail!("已封闭的 EFI 卷需要按物理范围核验。"),
        }
    }
}

fn sealed_update_layout(
    disk: &RawDisk,
    original_data: &RawPartition,
    original_efi: &RawPartition,
) -> Result<(RawPartition, RawPartition)> {
    let (data, efi) = existing_update_layout(disk)?;
    ensure!(
        disk.style.eq_ignore_ascii_case("MBR")
            && data.offset == original_data.offset
            && data.size == original_data.size
            && efi.offset == original_efi.offset
            && efi.size == original_efi.size
            && efi.drive_letter() == original_efi.drive_letter()
            && efi.active
            && efi.mbr_type == 0xef,
        "已封闭 EFI 的物理范围、挂载状态或分区标记已变化。"
    );
    Ok((data, efi))
}

fn sealed_update_access(
    disk: &RawDisk,
    data: &RawPartition,
    efi: &RawPartition,
    data_volume: Option<&Path>,
    allow_mounted_dirty_bit: bool,
) -> Result<EfiUpdateAccess> {
    let root = update_efi_volume(data, efi, data_volume)?;
    let data_volume = data_volume.context("无法确认原 HotPE 数据卷标识。")?;
    verify_data_volume_extent(disk.number, data, data_volume)?;
    let boot =
        super::usb_boot::verified_volume_pbr(disk.number, efi, &root, allow_mounted_dirty_bit)?;
    Ok(EfiUpdateAccess::SealedVolume { root, boot })
}

fn update_efi_volume(
    data: &RawPartition,
    efi: &RawPartition,
    data_volume: Option<&Path>,
) -> Result<PathBuf> {
    let data_volume = data_volume.context("无法确认原 HotPE 数据卷标识。")?;
    let efi_volume = efi.volume_guid_root().context("无法确认 EFI 卷标识。")?;
    ensure!(
        data.volume_guid_root().as_deref() == Some(data_volume) && efi_volume != data_volume,
        "无法分别确认 HotPE 数据卷和 EFI 卷。"
    );
    Ok(efi_volume)
}

fn expose_efi(
    machine: &Machine<'_>,
    id: &str,
    target: &EfiUpdateTarget<'_>,
    data_volume: Option<&Path>,
) -> Result<EfiUpdateAccess> {
    let number = target.original.number;
    let mount_type = target.kind.visible();
    let disk = selected_usb(machine, id)?;
    let (_, efi) = target.partitions(&disk)?;
    ensure!(target.kind.matches(&efi), "EFI 分区标记已变化。");
    if mount_type != target.kind {
        diskpart_for_disk(
            machine,
            &disk,
            &[
                format!("select partition {number}"),
                format!("set id={} override", mount_type.diskpart_id()),
            ],
        )?;
    }
    let (current, mounted) = wait_for(machine, id, |disk| {
        let (_, efi) = target.partitions(disk)?;
        ensure!(mount_type.matches(&efi), "未能验证 EFI 分区的临时标记。");
        Ok((disk.clone(), efi))
    })?;
    let prior_letter = target.original.drive_letter();
    let assign_error = if mounted.drive_letter().is_none() {
        let assign = prior_letter.map_or_else(
            || "assign".to_owned(),
            |letter| format!("assign letter={letter}"),
        );
        diskpart_for_disk(
            machine,
            &current,
            &[format!("select partition {number}"), assign],
        )
        .err()
    } else {
        None
    };
    let letter = wait_for(machine, id, |disk| {
        let (_, efi) = target.partitions(disk)?;
        ensure!(
            mount_type.matches(&efi) && efi.is_fat32(),
            "EFI 分区不是可访问的 FAT32。"
        );
        if let Some(previous) = prior_letter {
            ensure!(efi.drive_letter() == Some(previous), "原 EFI 盘符已变化。");
        }
        efi.root().context("无法挂载 EFI 分区。")
    });
    match letter {
        Ok(root) => Ok(EfiUpdateAccess::Letter(root)),
        Err(error) => wait_for(machine, id, |disk| {
            target.unlettered_access(disk, data_volume)
        })
        .with_context(|| match assign_error {
            Some(assign) => format!("无法取得 EFI 盘符：{assign:#}；{error:#}"),
            None => format!("无法取得 EFI 盘符：{error:#}"),
        }),
    }
}

fn seal_efi(
    machine: &Machine<'_>,
    id: &str,
    number: u32,
    kind: EfiType,
    remove_letter: Option<char>,
    update: Option<&EfiUpdateTarget<'_>>,
) -> Result<()> {
    let partition = |disk: &RawDisk| -> Result<RawPartition> {
        let (_, partition) = match update {
            Some(update) => update.partitions(disk)?,
            None => dual_layout(disk)?,
        };
        ensure!(partition.number == number, "EFI 分区已变化。");
        Ok(partition)
    };
    let disk = selected_usb(machine, id)?;
    let current = partition(&disk)?;
    let update_had_no_letter =
        update.is_some_and(|target| target.original.drive_letter().is_none());
    if let Some(target) = update {
        ensure!(
            kind.matches(&current) || target.kind.visible().matches(&current),
            "EFI 分区标记已变化。"
        );
    }
    let remove_letter = if update_had_no_letter {
        current.drive_letter()
    } else {
        remove_letter
    };
    let mut commands = vec![format!("select partition {number}")];
    if let Some(letter) = remove_letter
        && current.drive_letter() == Some(letter)
    {
        commands.push(format!("remove letter={letter}"));
    }
    if !kind.matches(&current) {
        commands.push(format!("set id={} override", kind.diskpart_id()));
    }
    if commands.len() > 1 {
        diskpart_for_disk(machine, &disk, &commands)?;
    }
    wait_for(machine, id, |disk| {
        let actual = partition(disk)?;
        ensure!(kind.matches(&actual), "EFI 分区标记校验失败。");
        ensure!(
            (!update_had_no_letter && remove_letter.is_none()) || actual.drive_letter().is_none(),
            "EFI 分区临时盘符仍存在。"
        );
        Ok(())
    })
}

fn ensure_supported_mbr(bytes: u64) -> Result<()> {
    ensure!(
        (32 * MIB..=2 * 1024 * 1024 * MIB).contains(&bytes),
        "U 盘容量不适用现有 MBR 格式。"
    );
    Ok(())
}

fn data_size(bytes: u64) -> Result<u64> {
    ensure_supported_mbr(bytes)?;
    (bytes / MIB)
        .checked_sub(EFI_SIZE_MIB + 3)
        .filter(|size| *size >= 32)
        .context("U 盘容量不足，无法创建数据和 EFI 分区。")
}

fn fresh_layout(bytes: u64) -> Result<Vec<String>> {
    let data = data_size(bytes)?;
    Ok(vec![
        "clean".into(),
        "convert mbr".into(),
        format!("create partition primary size={data} align=1024"),
        "format quick fs=exfat".into(),
        "assign".into(),
        format!("create partition primary size={EFI_SIZE_MIB} align=1024"),
        "format quick fs=fat32 label=EFI".into(),
        "assign".into(),
        "active".into(),
    ])
}

fn fresh_partitions(machine: &Machine<'_>, id: &str) -> Result<(RawPartition, RawPartition)> {
    wait_for(machine, id, read_fresh_layout)
}

fn read_fresh_layout(disk: &RawDisk) -> Result<(RawPartition, RawPartition)> {
    let (data, efi) = dual_layout(disk)?;
    require_filesystems(&data, &efi)?;
    Ok((data, efi))
}

fn recover_fresh_layout(
    diskpart_completed: bool,
    current: Result<RawDisk>,
    repartition: impl FnOnce(RawDisk) -> Result<(RawPartition, RawPartition)>,
) -> Result<(RawPartition, RawPartition)> {
    // Re-enumeration can finish just after the primary readback times out.
    let disk = current?;
    if diskpart_completed && let Ok(layout) = read_fresh_layout(&disk) {
        return Ok(layout);
    }
    repartition(disk)
}

fn partassist_layout(machine: &Machine<'_>, id: &str, current: RawDisk) -> Result<()> {
    let data_size = data_size(current.size)?;
    ensure!(
        current.style.eq_ignore_ascii_case("RAW") || current.style.eq_ignore_ascii_case("MBR"),
        "分区助手回退只适用于 RAW 或 MBR 磁盘。"
    );
    initialize_with_partassist(machine, id, &current)?;
    partassist(machine, id, |number| {
        vec![
            format!("/hd:{number}"),
            "/cre".into(),
            format!("/size:{data_size}"),
            "/pri".into(),
            "/align".into(),
            "/fs:NTFS".into(),
            "/letter:auto".into(),
        ]
    })?;
    partassist(machine, id, |number| {
        vec![
            format!("/hd:{number}"),
            "/cre".into(),
            format!("/size:{EFI_SIZE_MIB}"),
            "/pri".into(),
            "/act".into(),
            "/align".into(),
            "/fs:fat32".into(),
            "/label:EFI".into(),
            "/letter:auto".into(),
        ]
    })?;
    let (data, volume) = wait_for(machine, id, legacy_fresh_ntfs_target)?;
    let data_letter = verify_legacy_fresh_format_mount(
        &selected_usb(machine, id)?,
        &data,
        &volume,
        resolve_windows_volume,
    )?;
    run(machine
        .bundle_tool("PECMD.EXE")
        .args(["DFMT", &format!("{data_letter}:,exFAT,HotPE工具箱")]))?;
    normalize_partassist_efi(machine, id)
}

fn normalize_partassist_efi(machine: &Machine<'_>, id: &str) -> Result<()> {
    let (data, efi) = fresh_partitions(machine, id)?;
    let target = EfiUpdateTarget::new(&efi, EfiType::Mbr(efi.mbr_type))?;
    let root = efi.root().context("EFI 分区没有临时盘符。")?;
    let (letter, volume) =
        partassist_efi_format_target(&selected_usb(machine, id)?, &data, &target)?;
    ensure!(
        efi.volume_guid_root().as_deref() == Some(volume.as_path()),
        "格式化前 EFI 卷标识已改变。"
    );
    check_efi_mount(&root, &volume)?;

    // PartAssist may leave NTLDR code in the backup VBR. Use the Windows
    // formatter before copying files so Bootsect can update both VBRs.
    run(machine
        .system_tool("format.com")
        .arg(format!("{letter}:"))
        .args(["/FS:FAT32", "/Q", "/V:EFI"])
        .stdin(std::process::Stdio::null()))
    .context("无法用 Windows 格式化新建的 EFI 分区。")?;
    wait_for(machine, id, |disk| {
        let (_, volume) = partassist_efi_format_target(disk, &data, &target)?;
        check_efi_mount(&root, &volume)
    })
}

fn partassist_efi_format_target(
    disk: &RawDisk,
    original_data: &RawPartition,
    target: &EfiUpdateTarget<'_>,
) -> Result<(char, PathBuf)> {
    let (data, efi) = target.partitions(disk)?;
    require_filesystems(&data, &efi)?;
    let letter = efi.drive_letter().context("EFI 分区没有临时盘符。")?;
    ensure!(
        matches!(efi.mbr_type, 0x0b | 0x0c)
            && target.original.drive_letter() == Some(letter)
            && data.mbr_type == 0x07
            && !data.active
            && data.number == original_data.number
            && data.offset == original_data.offset
            && data.size == original_data.size
            && data.offset > 0
            && data
                .offset
                .checked_add(data.size)
                .is_some_and(|end| end <= efi.offset)
            && data.drive_letter() != Some(letter),
        "无法确认格式化目标仍是新建的活动 FAT32 EFI 分区。"
    );
    let data_volume = original_data.volume_guid_root();
    let volume = update_efi_volume(&data, &efi, data_volume.as_deref())?;
    Ok((letter, volume))
}

fn legacy_fresh_ntfs_target(disk: &RawDisk) -> Result<(RawPartition, PathBuf)> {
    let (data, efi) = dual_layout(disk)?;
    ensure!(
        disk.style.eq_ignore_ascii_case("MBR")
            && data.number == 1
            && data.mbr_type == 0x07
            && !data.active
            && data.file_system.trim().eq_ignore_ascii_case("NTFS")
            && data.offset > 0
            && data.size > 0
            && data
                .offset
                .checked_add(data.size)
                .is_some_and(|end| end <= efi.offset)
            && matches!(efi.mbr_type, 0x0b | 0x0c)
            && efi.is_fat32()
            && efi.active
            && data.drive_letter().is_some()
            && efi.root().is_some()
            && data.root() != efi.root(),
        "分区助手未建立可区分的 NTFS 数据分区和活动 FAT32 EFI 分区。"
    );
    let volume = data
        .volume_guid_root()
        .context("无法验证新数据分区的卷标识。")?;
    ensure!(
        efi.volume_guid_root()
            .is_some_and(|efi_volume| efi_volume != volume),
        "无法独立识别数据分区和 EFI 分区的卷标识。"
    );
    Ok((data, volume))
}

fn verify_legacy_fresh_format_mount(
    disk: &RawDisk,
    expected: &RawPartition,
    expected_volume: &Path,
    resolve: impl FnOnce(&Path) -> Result<(PathBuf, PathBuf)>,
) -> Result<char> {
    let (current, volume) = legacy_fresh_ntfs_target(disk)?;
    let letter = current.drive_letter().context("分区助手未分配数据盘符。")?;
    ensure!(
        Some(letter) == expected.drive_letter()
            && current.offset == expected.offset
            && current.size == expected.size
            && volume == expected_volume,
        "格式化前 U 盘数据分区的范围或卷标识已改变。"
    );
    verify_data_mount(letter, expected_volume, resolve)?;
    Ok(letter)
}

fn partassist(
    machine: &Machine<'_>,
    id: &str,
    args: impl FnOnce(u32) -> Vec<String>,
) -> Result<()> {
    partassist_for_disk(machine, &selected_usb(machine, id)?, args)
}

fn partassist_for_disk(
    machine: &Machine<'_>,
    disk: &RawDisk,
    args: impl FnOnce(u32) -> Vec<String>,
) -> Result<()> {
    let (mut command, temporary) = prepare_partassist(machine, disk, args)?;
    run_partassist(&mut command, temporary.path())
}

fn prepare_partassist(
    machine: &Machine<'_>,
    disk: &RawDisk,
    args: impl FnOnce(u32) -> Vec<String>,
) -> Result<(std::process::Command, tempfile::TempDir)> {
    let scratch = machine.scratch("hotpe-partassist-")?;
    let log = scratch.path().join("result.log");
    let mut destination = std::ffi::OsString::from("/out:");
    destination.push(&log);
    let mut command = machine.bundle_tool("PACMDforUSB/PartAssist.exe");
    command.args(args(disk.number)).arg(destination);
    Ok((command, scratch))
}

fn run_partassist(command: &mut std::process::Command, result_dir: &Path) -> Result<()> {
    run(command)?;
    let bytes = fs::read(result_dir.join("result.log")).context("分区助手未写入结果日志。")?;
    let log = encoding_rs::GBK.decode(&bytes).0;
    ensure!(
        log.contains("完成") && !log.contains("未完成") && !diskpart_reported_failure(&log),
        "分区助手报告失败：{}",
        log.trim()
    );
    Ok(())
}

fn diskpart(machine: &Machine<'_>, id: &str, commands: &[String]) -> Result<()> {
    diskpart_for_disk(machine, &selected_usb(machine, id)?, commands)
}

fn diskpart_for_disk(machine: &Machine<'_>, disk: &RawDisk, commands: &[String]) -> Result<()> {
    run_diskpart_script(machine, &prepare_diskpart_script(machine, disk, commands)?)
}

fn prepare_diskpart_script(
    machine: &Machine<'_>,
    disk: &RawDisk,
    commands: &[String],
) -> Result<tempfile::TempDir> {
    let temporary = machine.scratch("hotpe-diskpart-")?;
    let contents = format!(
        "select disk {}\r\n{}\r\nexit\r\n",
        disk.number,
        commands.join("\r\n")
    );
    fs::write(temporary.path().join("commands.txt"), contents)?;
    Ok(temporary)
}

fn run_diskpart_script(machine: &Machine<'_>, prepared: &tempfile::TempDir) -> Result<()> {
    let script = prepared.path().join("commands.txt");
    let output = run(machine.system_tool("diskpart.exe").arg("/s").arg(&script))?;
    let text = decode_output(&output.stdout);
    ensure!(
        !diskpart_reported_failure(&text),
        "DiskPart 报告失败：{}",
        text.trim()
    );
    Ok(())
}

fn diskpart_reported_failure(output: &str) -> bool {
    let text = output.to_ascii_lowercase();
    ["错误", "失败", "无法", "error", "failed", "unable"]
        .iter()
        .any(|word| text.contains(word))
}

fn wait_for<T>(
    machine: &Machine<'_>,
    id: &str,
    validate: impl FnMut(&RawDisk) -> Result<T>,
) -> Result<T> {
    wait_for_usb(
        id,
        |id| selected_usb(machine, id),
        validate,
        || thread::sleep(Duration::from_millis(250)),
    )
}

fn wait_for_usb<T>(
    id: &str,
    mut probe: impl FnMut(&str) -> Result<RawDisk>,
    mut validate: impl FnMut(&RawDisk) -> Result<T>,
    mut pause: impl FnMut(),
) -> Result<T> {
    let mut retries = 7;
    loop {
        // Windows can briefly lose the disk or its identity while refreshing
        // storage metadata. Revalidate the same selection on each observation.
        match probe(id).and_then(|disk| validate(&disk)) {
            Ok(value) => return Ok(value),
            Err(error) if retries == 0 => return Err(error),
            Err(_) => {
                retries -= 1;
                pause();
            }
        }
    }
}

#[cfg(windows)]
fn set_data_label(root: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::SetVolumeLabelW;
    let root: Vec<_> = root
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let label: Vec<_> = "HotPE工具箱"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: Both pointers reference terminated immutable UTF-16 buffers.
    if unsafe { SetVolumeLabelW(root.as_ptr(), label.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error()).context("无法设置 HotPE 数据分区卷标。");
    }
    Ok(())
}

#[cfg(not(windows))]
fn set_data_label(_root: &Path) -> Result<()> {
    bail!("Windows 数据分区不可用。")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA_GUID_ROOT: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
    const EFI_GUID_ROOT: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\";
    const FORMATTED_EFI_GUID_ROOT: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ad}\";

    #[test]
    fn data_payload_excludes_wims_by_basename_at_every_depth() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("image");
        let volume = directory.path().join("data");
        fs::create_dir_all(source.join("HotPE/nested")).unwrap();
        for name in [
            "HotPE/boot.wim",
            "HotPE/nested/BoOt.WiM",
            "HotPE/nested/boot.wim.txt",
        ] {
            fs::write(source.join(name), b"payload").unwrap();
        }

        copy_data_payload(&source, &volume, false).unwrap();

        assert!(!volume.join("HotPE/boot.wim").exists());
        assert!(!volume.join("HotPE/nested/BoOt.WiM").exists());
        assert_eq!(
            fs::read(volume.join("HotPE/nested/boot.wim.txt")).unwrap(),
            b"payload"
        );
        assert!(volume.join("HotProgMods").is_dir());
    }

    #[test]
    fn data_payload_preserves_names_and_empty_directories() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("image");
        let volume = directory.path().join("data");
        let nested = "HotPE/Nested shared folder 8B35E1";
        let empty = "HotPE/Empty";
        fs::create_dir_all(source.join(nested)).unwrap();
        fs::create_dir_all(source.join(empty)).unwrap();
        let payload = [
            (
                "Long merge leaf with spaces 8B35E1 version 01.bin",
                b"first".as_slice(),
            ),
            (
                "Long merge leaf with spaces 8B35E1 version 02.bin",
                b"second".as_slice(),
            ),
            ("CN-中文保留字节-8B35E1.txt", b"unicode".as_slice()),
        ];
        for (name, contents) in payload {
            fs::write(source.join(nested).join(name), contents).unwrap();
        }
        let destination = volume.join(nested);
        fs::create_dir_all(&destination).unwrap();
        fs::write(destination.join(payload[0].0), b"old contents").unwrap();
        fs::write(destination.join("keep.txt"), b"original sibling").unwrap();

        copy_data_payload(&source, &volume, false).unwrap();

        for (name, contents) in payload {
            assert_eq!(fs::read(destination.join(name)).unwrap(), contents);
        }
        assert_eq!(
            fs::read(destination.join("keep.txt")).unwrap(),
            b"original sibling"
        );
        assert_eq!(
            fs::read_dir(destination).unwrap().count(),
            payload.len() + 1
        );
        assert_eq!(fs::read_dir(volume.join(empty)).unwrap().count(), 0);
    }

    fn guid_update_disk(efi_volume: &str, data_volume: &str) -> RawDisk {
        serde_json::from_value(serde_json::json!({
            "style": "GPT", "partitions": [
                {"number": 1, "letter": "E", "fileSystem": "exFAT", "volumePath": data_volume},
                {"number": 2, "gptType": GPT_DATA, "fileSystem": "FAT32", "volumePath": efi_volume,
                 "partitionGuid": "{01234567-89ab-cdef-0123-456789ABCDEF}",
                 "offset": 8 * 1024 * MIB, "size": EFI_SIZE_MIB * MIB},
            ]
        }))
        .unwrap()
    }

    #[test]
    fn unlettered_efi_update_allows_volume_rekey_only_after_format() {
        let mut original = guid_update_disk(EFI_GUID_ROOT, DATA_GUID_ROOT);
        original.partitions[1].gpt_type = GPT_EFI.into();
        let target =
            EfiUpdateTarget::new(&original.partitions[1], EfiType::Gpt { esp: true }).unwrap();
        let data_volume = Some(Path::new(DATA_GUID_ROOT));
        let data_root = Path::new(r"E:\");
        let exposed = guid_update_disk(EFI_GUID_ROOT, DATA_GUID_ROOT);
        let access = target.unlettered_access(&exposed, data_volume).unwrap();
        assert!(
            matches!(&access, EfiUpdateAccess::Volume(root) if root == Path::new(EFI_GUID_ROOT))
        );

        let formatted = guid_update_disk(FORMATTED_EFI_GUID_ROOT, DATA_GUID_ROOT);
        assert!(target.unlettered_access(&formatted, data_volume).is_err());
        assert!(
            access
                .readback(&target, &formatted, data_root, data_volume, false)
                .is_err()
        );
        let updated = access
            .readback(&target, &formatted, data_root, data_volume, true)
            .unwrap();
        assert_eq!(updated.root(), Path::new(FORMATTED_EFI_GUID_ROOT));
        assert!(
            updated
                .readback(&target, &formatted, data_root, data_volume, false)
                .is_ok()
        );
        assert!(
            updated
                .readback(&target, &exposed, data_root, data_volume, false)
                .is_err()
        );
    }

    #[test]
    fn unlettered_efi_update_rejects_replaced_partition_or_indistinct_volumes() {
        let original = guid_update_disk(EFI_GUID_ROOT, DATA_GUID_ROOT);
        let data_volume = Some(Path::new(DATA_GUID_ROOT));
        let data_root = Path::new(r"E:\");
        let target =
            EfiUpdateTarget::new(&original.partitions[1], EfiType::Gpt { esp: false }).unwrap();
        let access = target.unlettered_access(&original, data_volume).unwrap();
        let mut moved = guid_update_disk(FORMATTED_EFI_GUID_ROOT, DATA_GUID_ROOT);
        moved.partitions[1].offset += MIB;
        let mut resized = guid_update_disk(FORMATTED_EFI_GUID_ROOT, DATA_GUID_ROOT);
        resized.partitions[1].size += MIB;
        let mut replaced = guid_update_disk(FORMATTED_EFI_GUID_ROOT, DATA_GUID_ROOT);
        replaced.partitions[1].partition_guid = "01234567-89ab-cdef-0123-000000000000".into();

        for invalid in [
            moved,
            resized,
            replaced,
            guid_update_disk(DATA_GUID_ROOT, DATA_GUID_ROOT),
            guid_update_disk(FORMATTED_EFI_GUID_ROOT, EFI_GUID_ROOT),
            guid_update_disk("", DATA_GUID_ROOT),
        ] {
            assert!(
                access
                    .readback(&target, &invalid, data_root, data_volume, true)
                    .is_err()
            );
        }
        assert!(target.unlettered_access(&original, None).is_err());
    }

    #[test]
    fn unlettered_efi_update_is_uefi_only_and_needs_partition_identity() {
        let mut disk = guid_update_disk(EFI_GUID_ROOT, DATA_GUID_ROOT);
        disk.partitions[1].partition_guid.clear();
        assert!(EfiUpdateTarget::new(&disk.partitions[1], EfiType::Gpt { esp: false }).is_err());
        disk.style = "MBR".into();
        disk.partitions[1].mbr_type = 0x0c;
        let data_volume = Some(Path::new(DATA_GUID_ROOT));
        for active in [false, true] {
            disk.partitions[1].active = active;
            let target = EfiUpdateTarget::new(&disk.partitions[1], EfiType::Mbr(0x0c)).unwrap();
            assert_eq!(
                target.unlettered_access(&disk, data_volume).is_err(),
                active
            );
        }
        disk.partitions[1].offset = 0;
        assert!(EfiUpdateTarget::new(&disk.partitions[1], EfiType::Mbr(0x0c)).is_err());
    }

    #[test]
    fn fresh_efi_fallback_stages_and_checks_the_complete_boot_payload() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("extracted ISO");
        let efi = scratch.path().join("readback EFI");
        let payload = scratch.path().join("fallback EFI");
        let entries: [(&str, &[u8]); 6] = [
            ("Boot/BCD", b"bcd"),
            ("EFI/boot/bootx64.efi", b"loader"),
            ("HotPE/boot.wim", b"wim"),
            ("bootmgr", b"BIOS"),
            ("bootmgr.efi", b"UEFI"),
            ("ventoy.dat", b"ventoy"),
        ];
        for (name, content) in entries {
            let file = source.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        fs::write(source.join("HotPE/confi.ini"), b"data-only setting").unwrap();

        let denied = || std::io::Error::from(std::io::ErrorKind::PermissionDenied).into();
        recover_fresh_efi_copy(denied(), &source, &payload, |staged| {
            assert_eq!(staged, payload);
            for (name, content) in entries {
                assert_eq!(fs::read(staged.join(name))?, content);
            }
            assert_eq!(fs::read(staged.join("ntldr"))?, b"BIOS");
            assert!(!staged.join("HotPE/confi.ini").exists());
            copy_tree(staged, &efi, |_| false)?;
            Ok(efi.clone())
        })
        .unwrap();

        let partial = scratch.path().join("partial fallback");
        let error = recover_fresh_efi_copy(denied(), &source, &partial, |staged| {
            copy_tree(staged, &efi, |_| false)?;
            fs::write(efi.join("Boot/BCD"), b"bad")?;
            Ok(efi.clone())
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("BCD"));

        let collision = || std::io::Error::from(std::io::ErrorKind::AlreadyExists);
        let read_only = scratch.path().join("read-only replacement fallback");
        let error = anyhow::Error::new(collision())
            .context(ReadonlyFileReplacement)
            .context("failed to save the staged file");
        recover_fresh_efi_copy(error, &source, &read_only, |staged| {
            copy_tree(staged, &efi, |_| false)?;
            Ok(efi.clone())
        })
        .unwrap();

        let generic_collision = scratch.path().join("unverified collision");
        let error = recover_fresh_efi_copy(collision().into(), &source, &generic_collision, |_| {
            panic!("an unverified collision must not trigger a vendor write")
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert!(!generic_collision.exists());

        let refused = scratch.path().join("refused fallback");
        let error = recover_fresh_efi_copy(
            anyhow::anyhow!("unsafe destination"),
            &source,
            &refused,
            |_| panic!("refused native validation must not trigger a vendor write"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "unsafe destination");
        assert!(!refused.exists());
    }

    #[test]
    fn fresh_efi_fallback_rejects_a_changed_partition_or_volume() {
        const VOLUME: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        const OTHER: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\";
        let disk = |letter, volume, filesystem, active, size, data_volume| {
            serde_json::from_value::<RawDisk>(serde_json::json!({
                "style": "MBR", "partitions": [
                    {"number": 1, "letter": "E", "mbrType": 7, "fileSystem": "exFAT", "volumePath": data_volume},
                    {"number": 2, "letter": letter, "mbrType": 12, "fileSystem": filesystem,
                     "active": active, "offset": 2048 * MIB, "size": size, "volumePath": volume},
                ]
            }))
            .unwrap()
        };
        let selected = disk("F", VOLUME, "FAT32", true, EFI_SIZE_MIB * MIB, OTHER);
        let expected = &selected.partitions[1];
        let target = |disk: &RawDisk| {
            fresh_efi_readback_root(disk, Path::new(r"E:\"), Path::new(r"F:\"), expected)
        };
        assert_eq!(target(&selected).unwrap(), Path::new(VOLUME));

        for changed in [
            disk("G", VOLUME, "FAT32", true, EFI_SIZE_MIB * MIB, OTHER),
            disk("F", OTHER, "FAT32", true, EFI_SIZE_MIB * MIB, VOLUME),
            disk("F", VOLUME, "NTFS", true, EFI_SIZE_MIB * MIB, OTHER),
            disk("F", VOLUME, "FAT32", false, EFI_SIZE_MIB * MIB, OTHER),
            disk("F", VOLUME, "FAT32", true, (EFI_SIZE_MIB - 1) * MIB, OTHER),
            disk("F", VOLUME, "FAT32", true, EFI_SIZE_MIB * MIB, VOLUME),
            disk("F", "", "FAT32", true, EFI_SIZE_MIB * MIB, OTHER),
        ] {
            assert!(target(&changed).is_err());
        }
        let mut changed = selected.clone();
        changed.partitions[1].offset += MIB;
        assert!(target(&changed).is_err());
        changed.partitions[1].offset = 0;
        assert!(
            fresh_efi_readback_root(
                &changed,
                Path::new(r"E:\"),
                Path::new(r"F:\"),
                &changed.partitions[1],
            )
            .is_err()
        );
    }

    #[test]
    fn partassist_efi_format_requires_the_same_data_and_efi_extents() {
        let layout = |letter, volume| {
            serde_json::from_value::<RawDisk>(serde_json::json!({
                "style": "MBR", "partitions": [
                    {"number": 1, "letter": "F", "mbrType": 7, "fileSystem": "exFAT",
                     "offset": MIB, "size": 510 * MIB, "volumePath": DATA_GUID_ROOT},
                    {"number": 2, "letter": letter, "mbrType": 11, "fileSystem": "FAT32", "active": true,
                     "offset": 511 * MIB, "size": 1023 * MIB, "volumePath": volume},
                ]
            }))
            .unwrap()
        };
        let disk = layout("H", EFI_GUID_ROOT);
        let target = EfiUpdateTarget::new(&disk.partitions[1], EfiType::Mbr(0x0b)).unwrap();
        let check =
            |current: &RawDisk| partassist_efi_format_target(current, &disk.partitions[0], &target);
        assert_eq!(check(&disk).unwrap(), ('H', PathBuf::from(EFI_GUID_ROOT)));

        let mut formatted = disk.clone();
        formatted.partitions[1].mbr_type = 0x0c;
        assert_eq!(
            check(&formatted).unwrap(),
            ('H', PathBuf::from(EFI_GUID_ROOT))
        );
        assert!(check(&layout("I", EFI_GUID_ROOT)).is_err());
        let new_volume = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ad}\";
        assert_eq!(
            check(&layout("H", new_volume)).unwrap(),
            ('H', PathBuf::from(new_volume))
        );
        let mut moved = formatted.clone();
        moved.partitions[1].offset += MIB;
        assert!(check(&moved).is_err());
        let mut changed_data = formatted.clone();
        changed_data.partitions[0].size -= MIB;
        assert!(check(&changed_data).is_err());
        assert!(check(&layout("H", DATA_GUID_ROOT)).is_err());
    }

    #[test]
    fn pbr_targets_the_active_fat32_volume_instead_of_data_partition() {
        let mut disk: RawDisk = serde_json::from_str(
            r#"{"style":"MBR","partitions":[
                {"number":1,"letter":"E","fileSystem":"exFAT","size":8589934592},
                {"number":2,"letter":"F","fileSystem":"FAT32","size":1073741824,"active":true}
            ]}"#,
        )
        .unwrap();
        let (_, efi) = legacy_boot_partitions(&disk, Path::new(r"F:\"), None).unwrap();
        assert_eq!(efi.drive_letter(), Some('F'));
        assert!(legacy_boot_partitions(&disk, Path::new(r"E:\"), None).is_err());
        disk.partitions[1].active = false;
        assert!(legacy_boot_partitions(&disk, Path::new(r"F:\"), None).is_err());
        disk.partitions[1].active = true;
        disk.style = "GPT".into();
        assert!(legacy_boot_partitions(&disk, Path::new(r"F:\"), None).is_err());
    }

    #[test]
    fn pbr_writer_prefers_ordinary_system_bootsect_and_only_targets_the_efi_letter() {
        let scratch = tempfile::tempdir().unwrap();
        let system_dir = scratch.path().join("System32");
        fs::create_dir(&system_dir).unwrap();
        let tool = system_dir.join("bootsect.exe");
        let fallback = legacy_pbr_writer(&system_dir).unwrap();
        assert_eq!(fallback, PbrWriter::Bootice);
        assert_eq!(
            fallback.arguments('F'),
            ["/DEVICE=F:", "/pbr", "/type=bootmgr", "/install", "/quiet"]
        );

        fs::create_dir(&tool).unwrap();
        assert!(legacy_pbr_writer(&system_dir).is_err());
        fs::remove_dir(&tool).unwrap();
        fs::write(&tool, b"inert Bootsect fixture").unwrap();
        let native = legacy_pbr_writer(&system_dir).unwrap();
        assert_eq!(native, PbrWriter::Bootsect);
        assert_eq!(native.arguments('F'), ["/nt60", "F:"]);
    }

    #[test]
    fn accepts_usb_hdd_mbr_slot_reordering_with_the_same_partition_extents() {
        let mut before: RawDisk = serde_json::from_str(r#"{"style":"MBR","partitions":[
            {"number":1,"letter":"E","fileSystem":"exFAT","mbrType":7,"offset":1048576,"size":8589934592},
            {"number":2,"letter":"F","fileSystem":"FAT32","mbrType":12,"offset":8590983168,"size":1073741824,"active":true}
        ]}"#).unwrap();
        let after = |disk: &RawDisk| {
            let mut changed = disk.clone();
            changed.partitions[0].number = 4;
            changed.partitions.swap(0, 1);
            changed
        };
        let root = Path::new(r"F:\");
        let (data, original) = legacy_boot_partitions(&before, root, None).unwrap();
        let expected = EfiUpdateTarget::new(&original, EfiType::Mbr(0x0c)).unwrap();
        let mut reordered = after(&before);
        let (new_data, new_efi) =
            legacy_boot_partitions(&reordered, root, Some(&expected)).unwrap();
        assert_eq!(
            (new_data.number, new_data.offset, new_data.size),
            (4, data.offset, data.size)
        );
        assert_eq!(
            (new_efi.number, new_efi.offset, new_efi.size),
            (2, original.offset, original.size)
        );

        let (_, efi) = dual_layout(&reordered).unwrap();
        reordered.partitions[0].mbr_type = 0xef;
        reordered.partitions[0].file_system.clear();
        assert_eq!(efi.number, 2);
        assert_eq!(dual_layout(&reordered).unwrap().0.number, 4);
        reordered.partitions[1].size += 1;
        assert!(dual_layout(&reordered).is_err());

        before.partitions[1].offset += MIB;
        assert!(legacy_boot_partitions(&after(&before), root, Some(&expected)).is_err());
    }

    fn existing_mbr_disk(data_number: u32, efi_number: u32) -> RawDisk {
        existing_mbr_disk_with_mount(data_number, efi_number, "G")
    }

    fn existing_mbr_disk_with_mount(
        data_number: u32,
        efi_number: u32,
        efi_letter: &str,
    ) -> RawDisk {
        serde_json::from_value(serde_json::json!({
            "number": 3, "style": "MBR", "size": 1_610_612_736_u64,
            "partitions": [
                {"number": data_number, "offset": 32_256, "size": 534_742_016_u64,
                 "mbrType": 7, "fileSystem": "exFAT", "letter": "F", "volumePath": DATA_GUID_ROOT},
                {"number": efi_number, "offset": 535_822_336, "size": 1_072_692_736_u64,
                 "mbrType": 239, "fileSystem": "FAT32", "active": true, "letter": efi_letter,
                 "volumePath": EFI_GUID_ROOT}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn sealed_update_requires_the_same_extents_type_and_mount_without_depending_on_ordinals() {
        let original = existing_mbr_disk_with_mount(4, 2, "");
        let (data, efi) = existing_update_layout(&original).unwrap();
        let cold = existing_mbr_disk_with_mount(2, 1, "");
        let (current_data, current_efi) = sealed_update_layout(&cold, &data, &efi).unwrap();
        assert_eq!((current_data.number, current_efi.number), (2, 1));
        assert!(current_efi.drive_letter().is_none());
        assert!(sealed_update_layout(&existing_mbr_disk(2, 1), &data, &efi).is_err());

        let invalid_layouts: [fn(&mut RawDisk); 5] = [
            |disk| disk.partitions[0].offset += 512,
            |disk| disk.partitions[0].size -= 512,
            |disk| disk.partitions[1].size -= 512,
            |disk| disk.partitions[1].mbr_type = 0x0c,
            |disk| disk.partitions[1].active = false,
        ];
        for invalidate in invalid_layouts {
            let mut invalid = cold.clone();
            invalidate(&mut invalid);
            assert!(sealed_update_layout(&invalid, &data, &efi).is_err());
        }
    }

    #[test]
    fn existing_mbr_roles_are_stable_when_windows_reorders_the_partition_numbers() {
        for (data_number, efi_number) in [(1, 2), (4, 2), (2, 1)] {
            let mut disk = existing_mbr_disk(data_number, efi_number);
            for _ in 0..2 {
                let (data, efi) = existing_update_layout(&disk).unwrap();
                assert_eq!((data.number, data.offset), (data_number, 32_256));
                assert_eq!((efi.number, efi.offset), (efi_number, 535_822_336));
                assert_eq!(
                    data.volume_guid_root().as_deref(),
                    Some(Path::new(DATA_GUID_ROOT))
                );
                assert_eq!(
                    efi.volume_guid_root().as_deref(),
                    Some(Path::new(EFI_GUID_ROOT))
                );
                assert_eq!(
                    require_numbered_update_layout(&disk, &data, &efi).is_ok(),
                    efi_number == 2,
                );
                disk.partitions.reverse();
            }
        }
    }

    #[test]
    fn existing_mbr_roles_require_distinct_supported_extents() {
        let disk = existing_mbr_disk(2, 1);
        let invalid_layouts: [fn(&mut RawDisk); 8] = [
            |disk| disk.partitions[0].number = 0,
            |disk| disk.partitions[0].number = disk.partitions[1].number,
            |disk| disk.partitions[0].active = true,
            |disk| disk.partitions[0].file_system = "FAT32".into(),
            |disk| disk.partitions[1].offset = disk.partitions[0].offset + 512,
            |disk| disk.partitions[1].size = disk.size,
            |disk| disk.partitions[1].mbr_type = 0x07,
            |disk| disk.partitions.push(RawPartition::default()),
        ];
        for invalidate in invalid_layouts {
            let mut invalid = disk.clone();
            invalidate(&mut invalid);
            assert!(existing_update_layout(&invalid).is_err());
        }
    }

    #[test]
    fn existing_update_layout_accepts_sealed_mbr_without_reported_filesystem_and_preserves_gpt() {
        let mut sealed_mbr = existing_mbr_disk(2, 1);
        sealed_mbr.partitions[1].file_system.clear();
        sealed_mbr.partitions[1].active = false;
        let (_, efi) = existing_update_layout(&sealed_mbr).unwrap();
        assert_eq!(efi.mbr_type, 0xef);
        assert!(!efi.active);

        let gpt = guid_update_disk(EFI_GUID_ROOT, DATA_GUID_ROOT);
        let (data, efi) = existing_update_layout(&gpt).unwrap();
        assert_eq!((data.clone(), efi.clone()), dual_layout(&gpt).unwrap());
        assert!(require_numbered_update_layout(&gpt, &data, &efi).is_ok());
    }

    #[test]
    fn restore_accepts_recognized_hotpe_without_a_bootable_efi_layout() {
        const VOLUME: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        const OTHER: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\";
        let disk = |volume_path, access_paths| {
            serde_json::from_value::<RawDisk>(serde_json::json!({
                "style": "MBR", "size": 8_589_934_592_u64, "partitions": [{
                    "number": 1, "letter": "E", "fileSystem": "exFAT", "volumePath": volume_path,
                    "accessPaths": access_paths
                }]
            }))
            .unwrap()
        };
        for selected in [disk(VOLUME, vec![r"E:\"]), disk("", vec![r"E:\", VOLUME])] {
            assert!(dual_layout(&selected).is_err());
            assert!(require_restorable_hotpe(&selected, |root| root == Path::new(VOLUME)).is_ok());
            assert!(require_restorable_hotpe(&selected, |root| root == Path::new(r"E:\")).is_err());
        }
        for selected in [disk("", vec![r"E:\"]), disk(VOLUME, vec![r"E:\", OTHER])] {
            assert!(
                require_restorable_hotpe(&selected, |_| panic!("unverified volume opened"))
                    .is_err()
            );
        }
    }

    #[test]
    fn restore_readback_verifies_the_ordinary_exfat_data_partition() {
        const SNAPSHOT: &str = r#"{"style":"MBR","partitions":[
            {"number":1,"letter":"E","fileSystem":"exFAT","mbrType":7,"active":false}
        ]}"#;
        let restored: RawDisk = serde_json::from_str(SNAPSHOT).unwrap();
        assert!(verify_restored_media(&restored).is_ok());
        for (from, to) in [
            (r#""number":1"#, r#""number":2"#),
            (r#""letter":"E""#, r#""letter":"""#),
            (r#""fileSystem":"exFAT""#, r#""fileSystem":"FAT32""#),
            (r#""mbrType":7"#, r#""mbrType":239"#),
            (r#""active":false"#, r#""active":true"#),
        ] {
            let invalid: RawDisk = serde_json::from_str(&SNAPSHOT.replace(from, to)).unwrap();
            assert!(verify_restored_media(&invalid).is_err(), "{to}");
        }
        let mut unexpected_efi = restored.clone();
        unexpected_efi.partitions.push(RawPartition::default());
        assert!(verify_restored_media(&unexpected_efi).is_err());
    }

    #[test]
    fn legacy_restore_uses_the_baseline_tool_arguments_and_letter_order() {
        assert_eq!(
            fbplus_raw_args(2),
            ["(hd2)", "format", "--force", "--raw", "--fat32", "--align"]
        );
        assert_eq!(
            LEGACY_MBR_COMMANDS.map(|args| args(2)),
            [
                vec!["/hd:2", "/del:all"],
                vec!["/init:2"],
                vec!["/rebuildmbr:2", "/mbrtype:2"]
            ]
        );
        assert_eq!(
            legacy_restore_data_args(2, 'F'),
            [
                "/hd:2",
                "/cre",
                "/size:auto",
                "/pri",
                "/align",
                "/fs:NTFS",
                "/letter:F:"
            ]
        );
        assert_eq!(legacy_restore_format_args('F'), ["DFMT", "F:,exFAT,"]);
        assert_eq!(first_free_restore_letter(0), Some('F'));
        assert_eq!(first_free_restore_letter((1 << 5) | (1 << 6)), Some('H'));
        assert_eq!(first_free_restore_letter((1 << 26) - (1 << 5)), Some('A'));
        assert_eq!(first_free_restore_letter((1 << 26) - 1), None);
    }

    #[test]
    fn legacy_mbr_only_initializes_a_confirmed_empty_raw_disk() {
        let mut disk: RawDisk = serde_json::from_str(r#"{"style":"RAW"}"#).unwrap();
        assert!(legacy_mbr_requires_init(&disk).unwrap());
        disk.style = "MBR".into();
        assert!(!legacy_mbr_requires_init(&disk).unwrap());
        disk.partitions.push(RawPartition::default());
        assert!(legacy_mbr_requires_init(&disk).is_err());
        disk.partitions.clear();
        disk.style = "GPT".into();
        assert!(legacy_mbr_requires_init(&disk).is_err());
    }

    #[test]
    fn legacy_partassist_deletes_before_initialization_and_checks_each_empty_layout() {
        let disk = |style, number| {
            serde_json::from_value::<RawDisk>(serde_json::json!({
                "number": number, "style": style, "size": 1536 * MIB,
            }))
            .unwrap()
        };
        let raw = disk("RAW", 3);
        let mbr = disk("MBR", 3);
        let reenumerated = disk("MBR", 4);
        let mut occupied = mbr.clone();
        occupied.partitions.push(RawPartition::default());
        let delete = "/hd:3 /del:all";
        let initialize = "/init:3";
        let rebuild = "/rebuildmbr:3 /mbrtype:2";
        for (snapshots, expected, success) in [
            (vec![&mbr, &mbr], vec![delete, rebuild], true),
            (
                vec![&raw, &reenumerated, &reenumerated],
                vec![delete, initialize, "/rebuildmbr:4 /mbrtype:2"],
                true,
            ),
            (vec![&occupied], vec![delete], false),
            (vec![&raw, &raw], vec![delete, initialize], false),
            (vec![&mbr, &occupied], vec![delete, rebuild], false),
            (vec![], vec![delete], false),
        ] {
            let mut snapshots = snapshots.into_iter();
            let mut commands = Vec::new();
            let result = prepare_legacy_mbr(
                &raw,
                |disk, args| {
                    commands.push(args(disk.number).join(" "));
                    Ok(())
                },
                |allow_raw| {
                    require_empty_legacy_layout(
                        snapshots.next().context("Selected disk disappeared.")?,
                        allow_raw,
                    )
                },
            );
            assert_eq!(result.is_ok(), success, "{result:?}");
            assert_eq!(commands, expected);
            assert!(snapshots.next().is_none());
        }
    }

    #[test]
    fn legacy_restore_revalidates_ntfs_guid_before_formatting_by_letter() {
        const VOLUME: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        const OTHER: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\";
        let root = Path::new(r"F:\");
        let disk = |guid| {
            serde_json::from_value::<RawDisk>(serde_json::json!({
                "number": 2, "style": "MBR", "partitions": [{
                    "number": 1, "letter": "F", "fileSystem": "NTFS", "mbrType": 7,
                    "volumePath": guid
                }]
            }))
            .unwrap()
        };
        let current = disk(VOLUME);
        let expected = legacy_restore_ntfs_volume(&current, 'F').unwrap();
        assert_eq!(expected, Path::new(VOLUME));
        assert!(
            verify_legacy_format_mount(&current, 'F', &expected, |path| {
                assert_eq!(path, root);
                Ok((root.to_owned(), PathBuf::from(VOLUME.to_ascii_uppercase())))
            })
            .is_ok()
        );
        assert!(
            verify_legacy_format_mount(&current, 'F', &expected, |_| {
                Ok((root.to_owned(), PathBuf::from(OTHER)))
            })
            .is_err()
        );
        for invalid in [disk(OTHER), disk("")] {
            assert!(
                verify_legacy_format_mount(&invalid, 'F', &expected, |_| {
                    panic!("unverified volume reached a letter lookup")
                })
                .is_err()
            );
        }
        assert!(legacy_restore_ntfs_volume(&current, 'G').is_err());
        let mut replaced_fs = current;
        replaced_fs.partitions[0].file_system = "exFAT".into();
        assert!(legacy_restore_ntfs_volume(&replaced_fs, 'F').is_err());
        assert!(verify_restored_media(&replaced_fs).is_ok());
    }

    #[test]
    fn legacy_fresh_format_revalidates_the_data_extent_and_live_volume() {
        const DATA: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        const EFI: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ac}\";
        let disk = |data_guid, efi_guid, data_size| {
            serde_json::from_value::<RawDisk>(serde_json::json!({
                "number": 2, "style": "MBR", "partitions": [
                    {"number": 1, "letter": "F", "fileSystem": "NTFS", "mbrType": 7,
                     "volumePath": data_guid, "offset": MIB, "size": data_size},
                    {"number": 2, "letter": "G", "fileSystem": "FAT32", "mbrType": 12,
                     "volumePath": efi_guid, "offset": 201 * MIB, "size": 1024 * MIB,
                     "active": true}
                ]
            }))
            .unwrap()
        };
        let current = disk(DATA, EFI, 200 * MIB);
        let (expected, volume) = legacy_fresh_ntfs_target(&current).unwrap();
        let root = Path::new(r"F:\");
        assert_eq!(
            verify_legacy_fresh_format_mount(&current, &expected, &volume, |path| {
                assert_eq!(path, root);
                Ok((root.to_owned(), PathBuf::from(DATA.to_ascii_uppercase())))
            })
            .unwrap(),
            'F'
        );
        assert!(
            verify_legacy_fresh_format_mount(&current, &expected, &volume, |_| {
                Ok((root.to_owned(), PathBuf::from(EFI)))
            })
            .is_err()
        );
        for invalid in [
            disk(EFI, DATA, 200 * MIB),
            disk(DATA, DATA, 200 * MIB),
            disk("", EFI, 200 * MIB),
            disk(DATA, EFI, 199 * MIB),
            disk(DATA, EFI, 201 * MIB),
        ] {
            assert!(
                verify_legacy_fresh_format_mount(&invalid, &expected, &volume, |_| {
                    panic!("changed data partition reached a drive-letter lookup")
                })
                .is_err()
            );
        }
    }

    #[test]
    fn ordinary_efi_type_is_not_rewritten_for_temporary_access() {
        assert_eq!(EfiType::Mbr(0x0b).visible(), EfiType::Mbr(0x0b));
        assert_eq!(EfiType::Mbr(0x0c).visible(), EfiType::Mbr(0x0c));
        assert_eq!(EfiType::Mbr(0xef).visible(), EfiType::Mbr(0x0c));
        assert_eq!(
            EfiType::Gpt { esp: true }.visible(),
            EfiType::Gpt { esp: false }
        );
        assert_eq!(
            EfiType::Gpt { esp: false }.visible(),
            EfiType::Gpt { esp: false }
        );
    }

    #[test]
    fn generic_efi_is_not_reformatted_but_damaged_hotpe_can_be_repaired() {
        let volume = tempfile::tempdir().unwrap();
        let root = volume.path();
        fs::create_dir_all(root.join("EFI/boot")).unwrap();
        fs::write(root.join("EFI/boot/bootx64.efi"), b"loader").unwrap();
        fs::create_dir(root.join("Boot")).unwrap();
        fs::write(root.join("Boot/BCD"), b"generic BCD").unwrap();
        assert!(!is_hotpe_efi(root).unwrap());

        let configured = r"\HotPE\Boot.WIM"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        fs::write(root.join("Boot/BCD"), configured).unwrap();
        assert!(is_hotpe_efi(root).unwrap());
    }

    #[test]
    fn removable_efi_payload_needs_a_nonempty_default_boot_file() {
        let volume = tempfile::tempdir().unwrap();
        let root = volume.path();
        let efi = root.join("EFI/boot");
        fs::create_dir_all(&efi).unwrap();
        fs::write(efi.join("utility.efi"), b"utility").unwrap();
        assert!(!has_removable_efi_loader(root).unwrap());

        fs::create_dir(efi.join("BOOTIA32.EFI")).unwrap();
        fs::write(efi.join("bootx64.efi"), []).unwrap();
        assert!(!has_removable_efi_loader(root).unwrap());
        fs::remove_dir(efi.join("BOOTIA32.EFI")).unwrap();
        fs::remove_file(efi.join("bootx64.efi")).unwrap();

        for name in ["BootX64.Efi", "bootia32.efi", "BOOTAA64.EFI"] {
            let loader = efi.join(name);
            fs::write(&loader, b"loader fixture").unwrap();
            assert!(has_removable_efi_loader(root).unwrap(), "{name}");
            fs::remove_file(loader).unwrap();
        }

        // An existing installation with a custom EFI entry can still be repaired.
        fs::create_dir(root.join("HotPE")).unwrap();
        fs::write(root.join("HotPE/boot.wim"), b"wim fixture").unwrap();
        assert!(is_hotpe_efi(root).unwrap());
        assert!(!has_removable_efi_loader(root).unwrap());
    }

    #[test]
    fn plans_existing_dual_usb_format_and_keeps_efi_space() {
        let disk = 16 * 1024 * MIB;
        let script = fresh_layout(disk).unwrap();
        assert!(script.contains(&"convert mbr".to_owned()));
        assert!(script.contains(&"format quick fs=exfat".to_owned()));
        assert!(script.contains(&"format quick fs=fat32 label=EFI".to_owned()));
        assert!(script.contains(&"create partition primary size=1024 align=1024".to_owned()));
        assert!(fresh_layout(256 * MIB).is_err());
        assert!(fresh_layout(3 * 1024 * 1024 * MIB).is_err());
    }

    #[test]
    fn retries_fresh_layout_before_allowing_partassist_to_repartition() {
        let selected_id = "disk-2/fixture";
        let mut probes = 0;
        let primary = wait_for_usb(
            selected_id,
            |id| {
                assert_eq!(id, selected_id);
                probes += 1;
                bail!("Storage has not re-enumerated the selected disk")
            },
            read_fresh_layout,
            || {},
        );
        assert!(primary.is_err());
        assert_eq!(probes, 8);

        let ready: RawDisk = serde_json::from_str(
            r#"{"number":2,"style":"MBR","partitions":[
                {"number":1,"letter":"E","fileSystem":"exFAT","mbrType":7},
                {"number":2,"letter":"F","fileSystem":"FAT32","mbrType":12,
                 "active":true,"size":1073741824}
            ]}"#,
        )
        .unwrap();
        let (data, efi) =
            recover_fresh_layout(true, Ok(ready.clone()), |_| panic!("layout is ready")).unwrap();
        assert_eq!(
            (data.drive_letter(), efi.drive_letter()),
            (Some('E'), Some('F'))
        );

        let unavailable = recover_fresh_layout(
            true,
            Err(anyhow::anyhow!("target still unavailable")),
            |_| panic!("disk has not been revalidated"),
        );
        assert_eq!(
            unavailable.unwrap_err().to_string(),
            "target still unavailable"
        );

        let mut incomplete = ready.clone();
        incomplete.partitions.pop();
        let (data, efi) = recover_fresh_layout(true, Ok(incomplete), |current| {
            assert_eq!(current.number, ready.number);
            assert_eq!(current.partitions.len(), 1);
            read_fresh_layout(&ready)
        })
        .unwrap();
        assert_eq!(
            (data.drive_letter(), efi.drive_letter()),
            (Some('E'), Some('F'))
        );

        let mut repartitioned = false;
        recover_fresh_layout(false, Ok(ready), |existing| {
            // A failed DiskPart command did not prove that this older layout was recreated.
            repartitioned = true;
            read_fresh_layout(&existing)
        })
        .unwrap();
        assert!(repartitioned);
    }

    #[test]
    fn verifies_the_sealed_layout_and_rejects_a_lost_efi_active_flag() {
        const FINAL_SNAPSHOT: &str = r#"{"style":"MBR","partitions":[
                {"number":1,"letter":"E","fileSystem":"exFAT","mbrType":7,"size":8589934592},
                {"number":2,"mbrType":239,"size":1073741824,"active":true}
            ]}"#;
        let mut disk: RawDisk = serde_json::from_str(FINAL_SNAPSHOT).unwrap();
        let data_root = Path::new(r"E:\");
        assert!(verify_fresh_media(&disk, data_root).is_ok());
        assert!(verify_fresh_media(&disk, Path::new(r"G:\")).is_err());

        let mounted_efi: RawDisk = serde_json::from_str(
            &FINAL_SNAPSHOT.replace(r#""number":2,"#, r#""number":2,"letter":"F","#),
        )
        .unwrap();
        assert!(verify_fresh_media(&mounted_efi, data_root).is_err());

        disk.partitions[1].active = false;
        assert!(verify_fresh_media(&disk, data_root).is_err());
        disk.partitions[1].active = true;
        disk.partitions[1].mbr_type = 0x0c;
        assert!(verify_fresh_media(&disk, data_root).is_err());
        disk.partitions[1].mbr_type = 0xef;

        disk.partitions[0].active = true;
        assert!(verify_fresh_media(&disk, data_root).is_err());
        disk.partitions[0].active = false;
        disk.partitions[0].mbr_type = 0x0c;
        assert!(verify_fresh_media(&disk, data_root).is_err());
    }

    #[test]
    fn checks_failure_even_when_diskpart_exits_successfully() {
        assert!(diskpart_reported_failure(
            "DiskPart has encountered an error"
        ));
        assert!(diskpart_reported_failure("虚拟磁盘服务错误"));
        assert!(!diskpart_reported_failure(
            "DiskPart successfully formatted the volume."
        ));
    }

    #[test]
    fn usb_layout_wait_retries_inventory_without_accepting_an_unverified_disk() {
        let id = "disk-5/initial-hardware";
        let mut probes = 0;
        let mut validations = 0;
        let mut pauses = 0;
        let result = wait_for_usb(
            id,
            |selected| {
                assert_eq!(selected, id);
                probes += 1;
                match probes {
                    1 => bail!("temporarily unavailable"),
                    2 => Ok(RawDisk::default()),
                    _ => {
                        let mut disk = RawDisk::default();
                        disk.number = 5;
                        Ok(disk)
                    }
                }
            },
            |disk| {
                validations += 1;
                ensure!(disk.number == 5, "layout has not settled");
                Ok(disk.number)
            },
            || pauses += 1,
        );
        assert_eq!(result.unwrap(), 5);
        assert_eq!((probes, validations, pauses), (3, 2, 2));

        let mut rejected_probes = 0;
        let mut rejection_pauses = 0;
        let result = wait_for_usb::<()>(
            id,
            |selected| {
                assert_eq!(selected, id);
                rejected_probes += 1;
                bail!("unverified USB identity")
            },
            |_| panic!("unverified disk reached layout validation"),
            || rejection_pauses += 1,
        );
        assert_eq!(result.unwrap_err().to_string(), "unverified USB identity");
        assert_eq!((rejected_probes, rejection_pauses), (8, 7));
    }

    #[test]
    fn legacy_base_cleanup_is_scoped_and_restored_on_failed_upgrade() {
        let volume = tempfile::tempdir().unwrap();
        let root = volume.path();
        let modules = root.join("HotProgMods");
        let backup = root.join("previous");
        fs::create_dir(&modules).unwrap();
        fs::write(modules.join("HotPE基础包_旧版.HPM"), b"old base").unwrap();
        fs::write(modules.join("HotPE基础包_禁用.HPM.off"), b"disabled").unwrap();
        fs::write(modules.join("我的基础包_自定义.HPM"), b"user module").unwrap();
        let mut saved = DataBackup::new(root, &backup).unwrap();
        // If an upgraded image also ships a matching active base module, the
        // legacy cleanup still removes it, because cleanup follows merging.
        fs::write(modules.join("HotPE基础包_随镜像.hpm"), b"new base").unwrap();
        remove_obsolete_base_modules(root).unwrap();
        assert!(!modules.join("HotPE基础包_旧版.HPM").exists());
        assert!(!modules.join("HotPE基础包_随镜像.hpm").exists());
        assert!(modules.join("HotPE基础包_禁用.HPM.off").is_file());
        assert!(modules.join("我的基础包_自定义.HPM").is_file());

        saved.restore().unwrap();
        assert_eq!(
            fs::read(modules.join("HotPE基础包_旧版.HPM")).unwrap(),
            b"old base"
        );
        assert!(!modules.join("HotPE基础包_随镜像.hpm").exists());
    }

    #[test]
    fn rollback_only_touches_hotpe_data_entries() {
        let root = tempfile::tempdir().unwrap();
        let backup = root.path().join("previous");
        fs::create_dir(root.path().join("HotPE")).unwrap();
        fs::write(root.path().join("HotPE/config"), "old").unwrap();
        fs::write(root.path().join("user.txt"), "user data").unwrap();
        let mut data = DataBackup::new(root.path(), &backup).unwrap();
        fs::write(root.path().join("HotPE/config"), "new").unwrap();
        fs::write(root.path().join("AUTORUN.INF"), "new").unwrap();
        data.restore().unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("HotPE/config")).unwrap(),
            "old"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("user.txt")).unwrap(),
            "user data"
        );
        assert!(!root.path().join("AUTORUN.INF").exists());
    }

    #[test]
    fn data_rollback_keeps_file_and_directory_metadata() {
        use std::time::UNIX_EPOCH;

        let volume = tempfile::tempdir().unwrap();
        let root = volume.path().join("data");
        let directory = root.join("HotPE");
        let file = directory.join("confi.ini");
        fs::create_dir_all(&directory).unwrap();
        fs::write(&file, b"original config").unwrap();
        #[cfg(windows)]
        let readonly = {
            let path = directory.join("readonly.ini");
            fs::write(&path, b"readonly config").unwrap();
            path
        };

        let stamp = |path: &Path, seconds| {
            #[cfg(windows)]
            let handle = {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::{
                    FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
                };
                fs::OpenOptions::new()
                    .access_mode(FILE_WRITE_ATTRIBUTES)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                    .open(path)
                    .unwrap()
            };
            #[cfg(not(windows))]
            let handle = fs::File::open(path).unwrap();
            handle
                .set_times(
                    fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)),
                )
                .unwrap();
        };
        stamp(&file, 1_620_000_000);
        stamp(&directory, 1_630_000_000);
        #[cfg(windows)]
        let set_attributes = {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY,
                FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
            };
            let set = |path: &Path, attributes| {
                let wide = path
                    .as_os_str()
                    .encode_wide()
                    .chain([0])
                    .collect::<Vec<_>>();
                assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) }, 0);
            };
            set(&file, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE);
            set(&readonly, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE);
            set(&directory, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
            set
        };

        let old_file = fs::metadata(&file).unwrap().modified().unwrap();
        let old_directory = fs::metadata(&directory).unwrap().modified().unwrap();
        let saved = volume.path().join("data-before");
        let mut backup = DataBackup::new(&root, &saved).unwrap();
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
            set_attributes(&file, FILE_ATTRIBUTE_NORMAL);
            set_attributes(&readonly, FILE_ATTRIBUTE_NORMAL);
            fs::write(&readonly, b"partial update").unwrap();
        }
        fs::write(&file, b"partial update").unwrap();
        fs::write(directory.join("added.txt"), b"partial update").unwrap();

        backup.restore().unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"original config");
        assert!(!directory.join("added.txt").exists());
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), old_file);
        assert_eq!(
            fs::metadata(&directory).unwrap().modified().unwrap(),
            old_directory
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
                FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
            };
            assert_eq!(fs::read(&readonly).unwrap(), b"readonly config");
            for (path, expected) in [
                (&file, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE),
                (&readonly, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE),
                (&directory, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM),
            ] {
                let actual = fs::metadata(path).unwrap().file_attributes() & DATA_DOS_ATTRIBUTES;
                set_attributes(path, FILE_ATTRIBUTE_NORMAL);
                assert_eq!(actual, expected);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn data_backup_refuses_a_link_inside_the_hotpe_directory() {
        use std::os::unix::fs::symlink;

        let volume = tempfile::tempdir().unwrap();
        let root = volume.path().join("data");
        let directory = root.join("HotPE");
        let outside = volume.path().join("unrelated");
        let saved = volume.path().join("data-before");
        fs::create_dir_all(&directory).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("user.txt"), b"untouched data").unwrap();
        symlink(&outside, directory.join("linked-folder")).unwrap();

        assert!(DataBackup::new(&root, &saved).is_err());
        assert!(!saved.join("HotPE").exists());
        assert_eq!(
            fs::read(outside.join("user.txt")).unwrap(),
            b"untouched data"
        );
    }

    #[test]
    fn restores_the_verified_usb_data_volume_without_an_efi_mount() {
        const VOLUME: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        let disk: RawDisk = serde_json::from_value(serde_json::json!({
            "partitions": [{ "number": 1, "letter": "G", "volumePath": VOLUME }],
        }))
        .unwrap();
        let data_alias = Path::new(r"E:\");
        let efi_alias = Path::new(r"F:\");
        assert!(check_disk_roots(&disk, data_alias, efi_alias).is_err());

        let volume = tempfile::tempdir().unwrap();
        let data = volume.path().join("verified-data");
        let backup = volume.path().join("backup");
        fs::create_dir_all(data.join("HotPE")).unwrap();
        fs::write(data.join("HotPE/confi.ini"), b"original version").unwrap();
        fs::write(data.join("user.txt"), b"user-owned data").unwrap();
        let mut saved = DataBackup::new(&data, &backup).unwrap();
        fs::write(data.join("HotPE/confi.ini"), b"partially updated version").unwrap();

        check_data_rollback(&disk, 1, Some(Path::new(VOLUME)), data_alias, efi_alias)
            .and_then(|()| saved.restore())
            .unwrap();
        assert_eq!(
            fs::read(data.join("HotPE/confi.ini")).unwrap(),
            b"original version"
        );
        assert_eq!(fs::read(data.join("user.txt")).unwrap(), b"user-owned data");
    }

    #[test]
    fn data_rollback_rejects_a_reused_letter_and_keeps_legacy_paired_checks() {
        const CAPTURED: &str = r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\";
        const DIFFERENT: &str = r"\\?\Volume{aaaaabbb-aaaa-bbbb-cccc-0123456789ab}\";
        let data_alias = Path::new(r"E:\");
        let efi_alias = Path::new(r"F:\");
        let disk = |volume| -> RawDisk {
            serde_json::from_value(serde_json::json!({ "partitions": [
                { "number": 1, "letter": "E", "volumePath": volume },
                { "number": 2, "letter": "F", "size": 1024 * MIB },
            ]}))
            .unwrap()
        };
        for volume in [DIFFERENT, ""] {
            let current = disk(volume);
            assert!(check_disk_roots(&current, data_alias, efi_alias).is_ok());
            assert!(
                check_data_rollback(
                    &current,
                    1,
                    Some(Path::new(CAPTURED)),
                    data_alias,
                    efi_alias
                )
                .is_err()
            );
        }

        let mut without_guid = disk("");
        assert!(check_data_rollback(&without_guid, 1, None, data_alias, efi_alias).is_ok());
        without_guid.partitions.pop();
        assert!(check_data_rollback(&without_guid, 1, None, data_alias, efi_alias).is_err());
    }
}
