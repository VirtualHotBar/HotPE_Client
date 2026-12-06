use super::inventory::valid_guid;
use super::metadata::DataEntryMetadata;
use super::{
    Machine, copy_file, copy_tree, decode_output, ensure_not_link, existing_module, extract_image,
    file_matches, release_id, remove_obsolete_base_modules, run, set_hidden,
};
use crate::local::{Config, migrate_hpm, read_pe_install, write_pe_install};
use crate::platform::Firmware;
use anyhow::{Context, Result, bail, ensure};
use std::fs;
use std::path::{Path, PathBuf};

const LOADER: &str = "{4a00d3c0-3a86-2d40-b468-8bb065afa321}";
const RAMDISK: &str = "{3a5d9b25-3e56-7c1a-0162-d1bfe6b14acc}";
const BOOTMGR: &str = "{9dea862c-5cdd-4e70-acc1-f32b344d4795}";
const LABEL: &str = "HotPE工具箱";

const OWNED_DIRS: [&str; 3] = ["HotPE", "HotProgMods", "HotPEModule"];
type CommandArgs = Vec<String>;

pub(super) fn install(
    machine: &Machine<'_>,
    image: &Path,
    updating: bool,
    notify: &mut impl FnMut(i32, &str),
) -> Result<()> {
    let release = release_id(image)?;
    let root = &machine.system_root;
    for dir in OWNED_DIRS {
        ensure_not_link(&root.join(dir))?;
    }
    let prior = read_pe_install(root)?;
    ensure!(
        !updating || prior.is_some(),
        "未发现可更新的 HotPE 系统安装。"
    );
    ensure!(
        !root.join("HotPE").exists() || prior.is_some(),
        "系统盘上存在无法识别的 HotPE 目录。"
    );

    let drive = system_drive_name(root)?;
    let native_volume = native_volume_alias(&drive);
    let boot_wait = Config::load(&machine.paths.config)
        .unwrap_or_default()
        .settings
        .boot_wait_seconds;
    let before = bcd_listing(machine)?;
    let moves = install_bcd(
        &before,
        SystemVolume::new(&drive, native_volume.as_deref()),
        machine.firmware(),
        boot_wait,
        prior.is_some(),
    )?;
    notify(0, "正在解压HotPE源");
    let extracted = machine.scratch("hotpe-system-image-")?;
    extract_image(machine, image, extracted.path())?;

    notify(1, "正在复制HotPE文件");
    let scratch = tempfile::Builder::new()
        .prefix("HotPE-migration-")
        .tempdir_in(root)
        .context("无法在系统盘准备可恢复的 HotPE 文件，请检查管理员权限和可用空间。")?;
    let staged = scratch.path().join("new");
    let backup = scratch.path().join("previous");
    fs::create_dir(&staged)?;
    fs::create_dir(&backup)?;
    copy_tree(
        &extracted.path().join("HotPE"),
        &staged.join("HotPE"),
        |_| false,
    )?;
    copy_file(
        &extracted.path().join("Boot/boot.sdi"),
        &staged.join("HotPE/boot.sdi"),
    )?;
    if root.join("HotPE/wallpaper.jpg").is_file() {
        copy_file(
            &root.join("HotPE/wallpaper.jpg"),
            &staged.join("HotPE/wallpaper.jpg"),
        )?;
    }
    let staged_modules = staged.join("HotProgMods");
    fs::create_dir(&staged_modules)?;
    stage_existing_modules(root, &staged)?;
    migrate_hpm(&staged)?;
    let bundled_modules = extracted.path().join("HotProgMods");
    if bundled_modules.exists() {
        copy_tree(&bundled_modules, &staged_modules, |item| {
            existing_module(&staged_modules, item)
        })?;
    }
    if prior.is_some() {
        // After merging the image, match the legacy upgrade cleanup. The live
        // module directory is still intact until the replacement transaction.
        remove_obsolete_base_modules(&staged)?;
    }
    write_pe_install(&staged, "System", release)?;

    let mut changes = DirectoryChanges::new(root, &backup);
    let outcome = (|| {
        for dir in OWNED_DIRS {
            let next = staged.join(dir);
            changes.replace(dir, next.exists().then_some(next.as_path()))?;
        }
        file_matches(
            &root.join("HotPE/boot.wim"),
            &extracted.path().join("HotPE/boot.wim"),
        )?;
        file_matches(
            &root.join("HotPE/boot.sdi"),
            &extracted.path().join("Boot/boot.sdi"),
        )?;
        set_hidden(machine, &root.join("HotPE"), false)?;
        notify(2, "正在添加HotPE引导");
        transact_bcd(machine, &moves, |listing| {
            let native_volume = native_volume_alias(&drive);
            verify_install_bcd(
                listing,
                machine.firmware(),
                boot_wait,
                SystemVolume::new(&drive, native_volume.as_deref()),
            )
        })
    })();
    if let Err(error) = outcome {
        if let Err(rollback) = changes.rollback() {
            let retained = scratch.keep();
            bail!("{error:#}；还原 HotPE 文件失败：{rollback:#}，备份保留在 {retained:?}。");
        }
        return Err(error);
    }
    Ok(())
}

fn stage_existing_modules(root: &Path, staged: &Path) -> Result<()> {
    for name in ["HotProgMods", "HotPEModule"] {
        let source = root.join(name);
        if source.exists() {
            let mut metadata = Vec::new();
            DataEntryMetadata::capture(root, &source, &mut metadata)?;
            copy_tree(&source, &staged.join(name), |_| false)?;
            for entry in metadata {
                entry.restore(staged)?;
            }
        }
    }
    Ok(())
}

pub(super) fn uninstall(machine: &Machine<'_>, notify: &mut impl FnMut(i32, &str)) -> Result<()> {
    let root = &machine.system_root;
    for dir in OWNED_DIRS {
        ensure_not_link(&root.join(dir))?;
    }
    ensure!(
        read_pe_install(root)?.is_some(),
        "未发现可卸载的 HotPE 系统安装。"
    );
    let drive = system_drive_name(root)?;
    let native_volume = native_volume_alias(&drive);
    let before = bcd_listing(machine)?;
    let moves = remove_bcd(&before, SystemVolume::new(&drive, native_volume.as_deref()))?;
    let scratch = tempfile::Builder::new()
        .prefix("HotPE-removal-")
        .tempdir_in(root)?;
    let mut changes = DirectoryChanges::new(root, scratch.path());
    notify(-2, "正在卸载HotPE");
    let outcome = (|| {
        for dir in OWNED_DIRS {
            changes.replace(dir, None)?;
        }
        transact_bcd(machine, &moves, |listing| {
            ensure!(
                entry(listing, LOADER).is_none() && entry(listing, RAMDISK).is_none(),
                "仍存在 HotPE 启动项。"
            );
            Ok(())
        })
    })();
    if let Err(error) = outcome {
        if let Err(rollback) = changes.rollback() {
            let retained = scratch.keep();
            bail!("{error:#}；还原 HotPE 文件失败：{rollback:#}，备份保留在 {retained:?}。");
        }
        return Err(error);
    }
    Ok(())
}

pub(super) fn set_boot_wait(machine: &Machine<'_>, seconds: u16) -> Result<()> {
    let seconds = u32::from(seconds);
    require_boot_wait_range(seconds)?;
    let listing = bcd_listing(machine)?;
    ensure!(
        read_pe_install(&machine.system_root)?.is_some(),
        "未找到系统内的 HotPE 启动项。"
    );
    let drive = system_drive_name(&machine.system_root)?;
    let native_volume = native_volume_alias(&drive);
    let change = boot_wait_bcd_change(
        &listing,
        SystemVolume::new(&drive, native_volume.as_deref()),
        seconds,
    )?;
    transact_bcd(machine, &[change], |listing| {
        verify_timeout(listing, seconds)
    })
}

fn system_drive_name(root: &Path) -> Result<String> {
    let root = root.to_str().context("系统盘格式无效。")?;
    let bytes = root.as_bytes();
    ensure!(
        bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\',
        "系统盘格式无效。"
    );
    Ok(root[..2].to_ascii_uppercase())
}

#[cfg(windows)]
fn native_volume_alias(drive: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

    let drive: Vec<_> = drive.encode_utf16().chain([0]).collect();
    let mut targets = [0_u16; 1024];
    // SAFETY: Drive is null-terminated and the buffer capacity is given in UTF-16 units.
    let length =
        unsafe { QueryDosDeviceW(drive.as_ptr(), targets.as_mut_ptr(), targets.len() as u32) };
    let targets = targets.get(..length as usize)?;
    // The first target is the current mapping. Later targets are historical mappings.
    let end = targets.iter().position(|&unit| unit == 0)?;
    let native = String::from_utf16(&targets[..end]).ok()?;
    is_native_volume(&native).then_some(native)
}

#[cfg(not(windows))]
fn native_volume_alias(_drive: &str) -> Option<String> {
    None
}

#[derive(Clone, Copy)]
struct SystemVolume<'a> {
    drive: &'a str,
    native_alias: Option<&'a str>,
}

impl<'a> SystemVolume<'a> {
    const fn new(drive: &'a str, native_alias: Option<&'a str>) -> Self {
        Self {
            drive,
            native_alias,
        }
    }

    fn contains(self, value: &str) -> bool {
        value.eq_ignore_ascii_case(self.drive)
            || self
                .native_alias
                .is_some_and(|alias| value.eq_ignore_ascii_case(alias))
    }
}

fn loader_path(firmware: Firmware) -> Result<&'static str> {
    match firmware {
        Firmware::Uefi => Ok(r"\windows\system32\boot\winload.efi"),
        Firmware::Legacy => Ok(r"\windows\system32\boot\winload.exe"),
        Firmware::Unknown => bail!("无法确认系统启动模式。"),
    }
}

struct DirectoryChanges<'a> {
    root: &'a Path,
    backup: &'a Path,
    entries: Vec<FileChange>,
}

struct FileChange {
    destination: PathBuf,
    original: Option<PathBuf>,
    added: bool,
}

impl<'a> DirectoryChanges<'a> {
    fn new(root: &'a Path, backup: &'a Path) -> Self {
        Self {
            root,
            backup,
            entries: Vec::new(),
        }
    }

    fn replace(&mut self, name: &str, new: Option<&Path>) -> Result<()> {
        let destination = self.root.join(name);
        ensure_not_link(&destination)?;
        let original = if destination.exists() {
            let path = self.backup.join(name);
            fs::rename(&destination, &path).with_context(|| format!("无法备份 {destination:?}"))?;
            Some(path)
        } else {
            None
        };
        self.entries.push(FileChange {
            destination: destination.clone(),
            original,
            added: false,
        });
        if let Some(new) = new {
            fs::rename(new, &destination).with_context(|| format!("无法安装 {destination:?}"))?;
            if let Some(entry) = self.entries.last_mut() {
                entry.added = true;
            }
        }
        Ok(())
    }

    fn rollback(&mut self) -> Result<()> {
        for item in self.entries.iter().rev() {
            if item.added {
                fs::remove_dir_all(&item.destination)?;
            }
            if let Some(original) = &item.original {
                fs::rename(original, &item.destination)?;
            }
        }
        Ok(())
    }
}

struct BcdCommand {
    args: CommandArgs,
    undo: Vec<CommandArgs>,
}

fn args(parts: &[&str]) -> CommandArgs {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn bcd_listing(machine: &Machine<'_>) -> Result<String> {
    let output = run(machine
        .system_tool("bcdedit.exe")
        .args(["/enum", "all", "/v"]))
    .context("无法读取 Windows 启动配置，请检查管理员权限。")?;
    Ok(decode_output(&output.stdout))
}

fn entry<'a>(listing: &'a str, id: &str) -> Option<&'a str> {
    // BCDEdit localizes the identifier label, but the identifier is the first
    // field after the separator in each entry.
    let mut from = 0;
    for chunk in listing.split_inclusive('\n') {
        from += chunk.len();
        let header = chunk.trim();
        if header.len() < 3 || !header.bytes().all(|byte| byte == b'-') {
            continue;
        }
        let remaining = &listing[from..];
        let mut lines = remaining.lines();
        let Some(first) = lines.next() else { continue };
        if first
            .split_whitespace()
            .nth(1)
            .is_some_and(|word| word.eq_ignore_ascii_case(id))
        {
            let end = remaining
                .split_inclusive('\n')
                .take_while(|line| !line.trim().is_empty())
                .map(str::len)
                .sum::<usize>();
            return Some(&remaining[..end]);
        }
    }
    None
}

fn field<'a>(entry: &'a str, label: &str) -> Option<&'a str> {
    entry.lines().find_map(|line| {
        let (key, value) = line.trim().split_once(char::is_whitespace)?;
        key.eq_ignore_ascii_case(label).then_some(value.trim())
    })
}

fn boot_manager(listing: &str) -> Result<&str> {
    entry(listing, BOOTMGR).context("无法定位 Windows 启动管理器。")
}

fn require_boot_wait_range(seconds: u32) -> Result<()> {
    ensure!(
        (3..=600).contains(&seconds),
        "启动等待时间必须在 3 到 600 秒之间。"
    );
    Ok(())
}

fn timeout_change(manager: &str, seconds: u32) -> Result<BcdCommand> {
    require_boot_wait_range(seconds)?;
    let undo = if let Some(previous) = field(manager, "timeout") {
        args(&["/timeout", previous])
    } else {
        args(&["/deletevalue", BOOTMGR, "timeout"])
    };
    Ok(BcdCommand {
        args: args(&["/timeout", &seconds.to_string()]),
        undo: vec![undo],
    })
}

fn boot_wait_bcd_change(
    listing: &str,
    volume: SystemVolume<'_>,
    seconds: u32,
) -> Result<BcdCommand> {
    let (loader, _) = existing_bcd_entries(listing, volume, true)?;
    ensure!(loader.is_some(), "未找到系统内的 HotPE 启动项。");
    timeout_change(boot_manager(listing)?, seconds)
}

fn verify_timeout(listing: &str, seconds: u32) -> Result<()> {
    let timeout = field(boot_manager(listing)?, "timeout");
    ensure!(
        timeout.and_then(|value| value.parse::<u32>().ok()) == Some(seconds),
        "启动等待时间校验失败，预期 {seconds} 秒，实际为 {}。",
        timeout.unwrap_or("未设置")
    );
    Ok(())
}

fn owns_loader(entry: &str, volume: SystemVolume<'_>) -> bool {
    field(entry, "device").is_some_and(|value| is_system_wim(value, volume))
        && field(entry, "osdevice").is_none_or(|value| is_system_wim(value, volume))
}

fn is_system_wim(value: &str, volume: SystemVolume<'_>) -> bool {
    hotpe_wim_volume(value).is_some_and(|target| volume.contains(target))
}

fn hotpe_wim_volume(value: &str) -> Option<&str> {
    let (kind, value) = value.split_once('=')?;
    let (volume, target) = value.strip_prefix('[')?.split_once(']')?;
    let (path, options) = target.split_once(',')?;
    (kind.eq_ignore_ascii_case("ramdisk")
        && path.eq_ignore_ascii_case(r"\HotPE\boot.wim")
        && options.eq_ignore_ascii_case(RAMDISK))
    .then_some(volume)
}

#[cfg(windows)]
fn is_native_volume(volume: &str) -> bool {
    const HARD_DISK_VOLUME: &str = r"\Device\HarddiskVolume";
    volume
        .split_at_checked(HARD_DISK_VOLUME.len())
        .is_some_and(|(prefix, number)| {
            prefix.eq_ignore_ascii_case(HARD_DISK_VOLUME)
                && !number.is_empty()
                && number.bytes().all(|digit| digit.is_ascii_digit())
        })
}

fn has_hotpe_sdi_path(entry: &str) -> bool {
    field(entry, "ramdisksdipath")
        .is_some_and(|value| value.eq_ignore_ascii_case(r"\HotPE\boot.SDI"))
}

fn sdi_on_system_volume(entry: &str, volume: SystemVolume<'_>) -> bool {
    field(entry, "ramdisksdidevice")
        .and_then(|value| value.split_once('='))
        .is_some_and(|(kind, target)| {
            kind.eq_ignore_ascii_case("partition") && volume.contains(target)
        })
}

fn existing_bcd_entries<'a>(
    listing: &'a str,
    volume: SystemVolume<'_>,
    known_install: bool,
) -> Result<(Option<&'a str>, Option<&'a str>)> {
    let loader = entry(listing, LOADER);
    let device = entry(listing, RAMDISK);
    ensure!(
        !loader.is_some_and(|item| !known_install || !owns_loader(item, volume)),
        "保留的 HotPE 启动标识被其他启动项占用。"
    );
    ensure!(
        !device.is_some_and(|item| !known_install
            || !has_hotpe_sdi_path(item)
            || !sdi_on_system_volume(item, volume)),
        "保留的 HotPE 内存盘标识被其他启动项占用。"
    );
    Ok((loader, device))
}

fn object_list<'a>(entry: &'a str, label: &str) -> impl Iterator<Item = &'a str> {
    let mut lines = entry.lines().map(str::trim);
    let first = lines.find_map(|line| {
        let (key, value) = line.split_once(char::is_whitespace)?;
        key.eq_ignore_ascii_case(label).then_some(value.trim())
    });
    first.into_iter().chain(lines).take_while(|id| {
        id.strip_prefix('{')
            .and_then(|value| value.strip_suffix('}'))
            .is_some_and(valid_guid)
    })
}

fn in_boot_order(entry: &str) -> bool {
    object_list(entry, "displayorder").any(|id| id.eq_ignore_ascii_case(LOADER))
}

fn verify_install_bcd(
    listing: &str,
    firmware: Firmware,
    boot_wait: u32,
    volume: SystemVolume<'_>,
) -> Result<()> {
    let loader = entry(listing, LOADER).context("未找到新写入的 HotPE 启动项。")?;
    let ramdisk = entry(listing, RAMDISK).context("未找到新写入的 HotPE 内存盘。")?;
    let expected = loader_path(firmware)?;
    ensure!(
        field(loader, "path").is_some_and(|path| path.eq_ignore_ascii_case(expected)),
        "启动加载器校验失败。"
    );
    ensure!(has_hotpe_sdi_path(ramdisk), "HotPE 启动项校验失败。");
    ensure!(
        ["device", "osdevice"]
            .into_iter()
            .all(|key| field(loader, key).is_some_and(|value| is_system_wim(value, volume))),
        "HotPE 系统映像位置校验失败。"
    );
    ensure!(
        sdi_on_system_volume(ramdisk, volume),
        "HotPE 内存盘 SDI 所在分区校验失败。"
    );
    ensure!(
        in_boot_order(boot_manager(listing)?),
        "启动菜单中没有 HotPE。"
    );
    verify_timeout(listing, boot_wait)
}

fn set_change(id: &str, key: &str, value: &str, previous: Option<&str>) -> BcdCommand {
    let undo = match previous {
        Some(previous) => args(&["/set", id, key, previous]),
        None => args(&["/deletevalue", id, key]),
    };
    BcdCommand {
        args: args(&["/set", id, key, value]),
        undo: vec![undo],
    }
}

fn install_bcd(
    listing: &str,
    volume: SystemVolume<'_>,
    firmware: Firmware,
    boot_wait: u32,
    known_install: bool,
) -> Result<Vec<BcdCommand>> {
    let (loader, device) = existing_bcd_entries(listing, volume, known_install)?;
    let manager = boot_manager(listing)?;
    let drive = volume.drive;
    let wim = format!(r"ramdisk=[{drive}]\HotPE\boot.WIM,{RAMDISK}");
    let partition = format!("partition={drive}");
    let launch = loader_path(firmware)?;
    let mut commands = Vec::new();
    if loader.is_none() {
        commands.push(BcdCommand {
            args: args(&["/create", LOADER, "/d", LABEL, "/application", "osloader"]),
            undo: vec![args(&["/delete", LOADER, "/f"])],
        });
    }
    if device.is_none() {
        commands.push(BcdCommand {
            args: args(&["/create", RAMDISK, "/d", LABEL, "/device"]),
            undo: vec![args(&["/delete", RAMDISK, "/f"])],
        });
    }
    for (key, value) in [
        ("ramdisksdidevice", partition.as_str()),
        ("ramdisksdipath", r"\HotPE\boot.SDI"),
    ] {
        commands.push(set_change(
            RAMDISK,
            key,
            value,
            device.and_then(|item| field(item, key)),
        ));
    }
    for (key, value) in [
        ("device", wim.as_str()),
        ("path", launch),
        ("description", LABEL),
        ("osdevice", wim.as_str()),
        ("systemroot", r"\windows"),
        ("detecthal", "Yes"),
        ("winpe", "Yes"),
    ] {
        commands.push(set_change(
            LOADER,
            key,
            value,
            loader.and_then(|item| field(item, key)),
        ));
    }
    if !in_boot_order(manager) {
        commands.push(BcdCommand {
            args: args(&["/displayorder", LOADER, "/addlast"]),
            undo: vec![args(&["/displayorder", LOADER, "/remove"])],
        });
    }
    commands.push(timeout_change(manager, boot_wait)?);
    Ok(commands)
}

fn remove_bcd(listing: &str, volume: SystemVolume<'_>) -> Result<Vec<BcdCommand>> {
    let (loader, device) = existing_bcd_entries(listing, volume, true)?;
    let mut commands = Vec::new();
    if let Some(loader) = loader {
        let mut undo = vec![args(&[
            "/create",
            LOADER,
            "/d",
            LABEL,
            "/application",
            "osloader",
        ])];
        for key in [
            "device",
            "path",
            "description",
            "osdevice",
            "systemroot",
            "detecthal",
            "winpe",
            "locale",
            "inherit",
        ] {
            if let Some(value) = field(loader, key) {
                undo.push(args(&["/set", LOADER, key, value]));
            }
        }
        if let Some(manager) = entry(listing, BOOTMGR) {
            for (label, option) in [
                ("displayorder", "/displayorder"),
                ("bootsequence", "/bootsequence"),
                ("toolsdisplayorder", "/toolsdisplayorder"),
            ] {
                let order: Vec<_> = object_list(manager, label).collect();
                if order.iter().any(|id| id.eq_ignore_ascii_case(LOADER)) {
                    let mut restore_list = args(&[option]);
                    restore_list.extend(order.into_iter().map(str::to_owned));
                    undo.push(restore_list);
                }
            }
            if field(manager, "default").is_some_and(|id| id.eq_ignore_ascii_case(LOADER)) {
                undo.push(args(&["/default", LOADER]));
            }
        }
        commands.push(BcdCommand {
            args: args(&["/delete", LOADER, "/f"]),
            undo,
        });
    }
    if let Some(device) = device {
        let description = field(device, "description").unwrap_or(LABEL);
        let mut undo = vec![args(&["/create", RAMDISK, "/d", description, "/device"])];
        for key in ["ramdisksdidevice", "ramdisksdipath"] {
            if let Some(value) = field(device, key) {
                undo.push(args(&["/set", RAMDISK, key, value]));
            }
        }
        commands.push(BcdCommand {
            args: args(&["/delete", RAMDISK, "/f"]),
            undo,
        });
    }
    Ok(commands)
}

fn transact_bcd(
    machine: &Machine<'_>,
    steps: &[BcdCommand],
    validate: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    apply_bcd(
        steps,
        |args| run(machine.system_tool("bcdedit.exe").args(args)).map(|_| ()),
        || validate(&bcd_listing(machine)?),
    )
}

fn apply_bcd(
    steps: &[BcdCommand],
    mut execute: impl FnMut(&[String]) -> Result<()>,
    validate: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut applied = Vec::new();
    let result = (|| {
        for step in steps {
            execute(&step.args)?;
            applied.push(step);
        }
        validate()
    })();
    if let Err(error) = result {
        let mut rollback_errors = Vec::new();
        for step in applied.into_iter().rev() {
            for undo in &step.undo {
                if let Err(rollback) = execute(undo) {
                    rollback_errors.push(rollback.to_string());
                }
            }
        }
        ensure!(
            rollback_errors.is_empty(),
            "{error:#}；还原 HotPE 启动项失败：{}",
            rollback_errors.join("；")
        );
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANAGER: &str = "Windows 启动管理器\r\n--------------------\r\n标识符                  {9dea862c-5cdd-4e70-acc1-f32b344d4795}\r\ndefault                 {abaaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}\r\ndisplayorder            {bbbbaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}\r\ntimeout                 9\r\n\r\n";
    const SYSTEM_VOLUME: SystemVolume<'static> = SystemVolume::new("C:", None);

    #[test]
    fn system_update_keeps_the_metadata_of_a_custom_module() {
        use std::time::{Duration, UNIX_EPOCH};

        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("live");
        let staged = scratch.path().join("staged");
        let backup = scratch.path().join("previous");
        let module = root.join("HotProgMods/Example_User_1_Custom.HPM.off");
        fs::create_dir_all(module.parent().unwrap()).unwrap();
        fs::create_dir(&staged).unwrap();
        fs::create_dir(&backup).unwrap();
        fs::write(&module, b"custom module").unwrap();
        let time = UNIX_EPOCH + Duration::from_secs(1_650_000_000);
        #[cfg(windows)]
        let attributes = {
            use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
                FILE_WRITE_ATTRIBUTES, SetFileAttributesW,
            };
            fs::OpenOptions::new()
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .open(&module)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(time))
                .unwrap();
            let path = module
                .as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>();
            let attributes = FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
            assert_ne!(unsafe { SetFileAttributesW(path.as_ptr(), attributes) }, 0);
            attributes
        };
        #[cfg(not(windows))]
        fs::File::open(&module)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
        let old = fs::metadata(&module).unwrap();

        stage_existing_modules(&root, &staged).unwrap();
        DirectoryChanges::new(&root, &backup)
            .replace("HotProgMods", Some(&staged.join("HotProgMods")))
            .unwrap();

        assert_eq!(fs::read(&module).unwrap(), b"custom module");
        let current = fs::metadata(&module).unwrap();
        assert_eq!(current.modified().unwrap(), old.modified().unwrap());
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_eq!(old.file_attributes() & attributes, attributes);
            assert_eq!(current.file_attributes(), old.file_attributes());
        }
    }

    #[test]
    fn builds_different_loaders_and_never_changes_default_boot() {
        for (firmware, ending) in [(Firmware::Uefi, ".efi"), (Firmware::Legacy, ".exe")] {
            let changes = install_bcd(MANAGER, SYSTEM_VOLUME, firmware, 3, false).unwrap();
            assert!(
                changes
                    .iter()
                    .any(|change| change.args.get(2).is_some_and(|arg| arg == "path")
                        && change.args[3].ends_with(ending))
            );
            assert!(
                changes
                    .iter()
                    .all(|change| !change.args.iter().any(|arg| arg == "/default"))
            );
            assert!(
                changes
                    .iter()
                    .any(|change| change.undo.iter().any(|undo| undo == &["/timeout", "9"]))
            );
        }
    }

    #[test]
    fn refuses_to_take_over_existing_guid() {
        let prior = format!(
            "{MANAGER}启动加载器\r\n----------------------\r\nidentifier {LOADER}\r\ndevice partition=C:\r\n\r\n"
        );
        assert!(install_bcd(&prior, SYSTEM_VOLUME, Firmware::Legacy, 3, true).is_err());
        assert!(remove_bcd(&prior, SYSTEM_VOLUME).is_err());
    }

    #[test]
    fn reserved_loader_requires_the_exact_wim_and_ramdisk_options() {
        let volume = SystemVolume::new("C:", Some(r"\Device\HarddiskVolume12"));
        let listing = |device: &str| {
            format!(
                "{MANAGER}Windows Boot Loader\r\n-------------------\r\nidentifier {LOADER}\r\ndevice {device}\r\n\r\n"
            )
        };
        for device in [
            format!(r"ramdisk=[C:]\HotPE\boot.WIM,{RAMDISK}"),
            format!(r"ramdisk=[\DEVICE\HarddiskVolume12]\HotPE\boot.WIM,{RAMDISK}"),
        ] {
            let before = listing(&device);
            assert!(install_bcd(&before, volume, Firmware::Legacy, 3, true).is_ok());
            assert!(remove_bcd(&before, volume).is_ok());
            assert!(boot_wait_bcd_change(&before, volume, 9).is_ok());
        }
        for device in [
            format!(r"ramdisk=[C:]\other\HotPE\boot.wim,{RAMDISK}"),
            format!(r"ramdisk=[C:]\HotPE\boot.wim.bak,{RAMDISK}"),
            format!(r"ramdisk=[C:]\HotPE\boot.wim,prefix{RAMDISK}"),
            format!(r"ramdisk=[C:]\HotPE\boot.wim,{RAMDISK}-suffix"),
            format!(r"ramdisk=[C:]\HotPE\boot.wim,{LOADER},{RAMDISK}"),
            format!(r"file=[C:]\HotPE\boot.wim,{RAMDISK}"),
            format!(r"ramdisk=[C:\nested]\HotPE\boot.wim,{RAMDISK}"),
            format!(r"ramdisk=[\Device\HarddiskVolumeX]\HotPE\boot.wim,{RAMDISK}"),
            format!(r"ramdisk=[]\HotPE\boot.wim,{RAMDISK}"),
        ] {
            let before = listing(&device);
            assert!(
                install_bcd(&before, volume, Firmware::Legacy, 3, true).is_err(),
                "{device}"
            );
            assert!(remove_bcd(&before, volume).is_err(), "{device}");
        }
    }

    #[test]
    fn existing_boot_objects_must_match_the_system_volume_before_each_operation() {
        const NATIVE: &str = r"\Device\HarddiskVolume12";
        const FOREIGN: &str = r"\Device\HarddiskVolume123";
        let verified = SystemVolume::new("C:", Some(NATIVE));
        for (device, osdevice, sdi, volume, valid) in [
            ("C:", "c:", Some("C:"), SYSTEM_VOLUME, true),
            (NATIVE, "c:", Some(NATIVE), verified, true),
            ("c:", NATIVE, Some("C:"), verified, true),
            ("D:", "C:", Some("C:"), verified, false),
            ("C:", "D:", Some("C:"), verified, false),
            ("C:", "C:", Some("D:"), verified, false),
            (FOREIGN, "C:", Some("C:"), verified, false),
            ("C:", FOREIGN, Some("C:"), verified, false),
            ("C:", "C:", Some(FOREIGN), verified, false),
            (NATIVE, "C:", Some("C:"), SYSTEM_VOLUME, false),
            ("C:", "C:", Some(NATIVE), SYSTEM_VOLUME, false),
            ("boot", "C:", Some("C:"), verified, false),
            ("C:", "locate", Some("C:"), verified, false),
            ("C:", "C:", Some("boot"), verified, false),
            ("C:", "C:", None, verified, false),
        ] {
            let sdi_field = sdi.map_or_else(String::new, |target| {
                format!("ramdisksdidevice partition={target}\r\n")
            });
            let listing = format!(
                "{MANAGER}Windows Boot Loader\r\n-------------------\r\nidentifier {LOADER}\r\n\
                 device ramdisk=[{device}]\\HotPE\\boot.WIM,{RAMDISK}\r\n\
                 osdevice ramdisk=[{osdevice}]\\HotPE\\boot.WIM,{RAMDISK}\r\n\r\n\
                 Device options\r\n--------------\r\nidentifier {RAMDISK}\r\n\
                 {sdi_field}ramdisksdipath \\HotPE\\boot.SDI\r\n\r\n"
            );
            assert_eq!(
                install_bcd(&listing, volume, Firmware::Uefi, 9, true).is_ok(),
                valid,
                "install: {device}, {osdevice}, {sdi:?}"
            );
            assert_eq!(
                remove_bcd(&listing, volume).is_ok(),
                valid,
                "remove: {device}, {osdevice}, {sdi:?}"
            );
            assert_eq!(
                boot_wait_bcd_change(&listing, volume, 9).is_ok(),
                valid,
                "settings: {device}, {osdevice}, {sdi:?}"
            );
        }
    }

    #[test]
    fn install_rollback_removes_a_timeout_that_was_not_set_before() {
        let implicit_timeout = MANAGER.replace("timeout                 9\r\n", "");
        let changes =
            install_bcd(&implicit_timeout, SYSTEM_VOLUME, Firmware::Uefi, 12, false).unwrap();
        let change = changes.last().unwrap();
        assert_eq!(change.args, args(&["/timeout", "12"]));
        assert_eq!(change.undo, [args(&["/deletevalue", BOOTMGR, "timeout"])]);
    }

    #[test]
    fn install_readback_rolls_back_when_os_device_does_not_match() {
        let firmware = Firmware::Uefi;
        let plan = install_bcd(MANAGER, SYSTEM_VOLUME, firmware, 9, false).unwrap();
        let expected_rollback: Vec<_> = plan.iter().rev().flat_map(|step| &step.undo).collect();
        let boot_order = MANAGER.replace("{bbbbaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}", LOADER);
        let hotpe_wim = format!(r"ramdisk=[C:]\HotPE\boot.WIM,{RAMDISK}");
        for (os_device, matches) in [
            (Some(hotpe_wim.clone()), true),
            (Some(hotpe_wim.to_ascii_lowercase()), true),
            (None, false),
            (
                Some(format!(r"ramdisk=[D:]\HotPE\boot.WIM,{RAMDISK}")),
                false,
            ),
            (
                Some(format!(r"ramdisk=[C:]\OldPE\boot.WIM,{RAMDISK}")),
                false,
            ),
        ] {
            let os_device_field = os_device
                .as_deref()
                .map_or_else(String::new, |value| format!("osdevice {value}\r\n"));
            let listing = format!(
                "{boot_order}Windows Boot Loader\r\n-------------------\r\nidentifier {LOADER}\r\n\
                 device {hotpe_wim}\r\npath \\windows\\system32\\boot\\winload.efi\r\n{os_device_field}\r\n\
                 Device options\r\n--------------\r\nidentifier {RAMDISK}\r\n\
                 ramdisksdidevice partition=C:\r\nramdisksdipath \\HotPE\\boot.SDI\r\n\r\n"
            );
            let mut executed = Vec::new();
            let result = apply_bcd(
                &plan,
                |command| {
                    executed.push(command.to_vec());
                    Ok(())
                },
                || verify_install_bcd(&listing, firmware, 9, SYSTEM_VOLUME),
            );
            let rollback: Vec<_> = executed[plan.len()..].iter().collect();
            if matches {
                assert!(result.is_ok(), "{os_device:?}: {result:?}");
                assert!(rollback.is_empty());
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "HotPE 系统映像位置校验失败。"
                );
                assert_eq!(rollback, expected_rollback);
            }
        }
    }

    #[test]
    fn install_readback_requires_the_system_volume_for_wim_and_sdi() {
        const NATIVE: &str = r"\Device\HarddiskVolume4";
        const FOREIGN: &str = r"\Device\HarddiskVolume5";
        const WIM_ERROR: &str = "HotPE 系统映像位置校验失败。";
        const SDI_ERROR: &str = "HotPE 内存盘 SDI 所在分区校验失败。";
        let boot_order = MANAGER.replace("{bbbbaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}", LOADER);
        for (device, os_device, sdi_volume, native, expected_error) in [
            ("C:", "c:", Some("C:"), None, None),
            (NATIVE, NATIVE, Some(NATIVE), Some(NATIVE), None),
            ("C:", NATIVE, Some(NATIVE), Some(NATIVE), None),
            (NATIVE, "C:", Some("c:"), Some(NATIVE), None),
            ("D:", "D:", Some("C:"), Some(NATIVE), Some(WIM_ERROR)),
            (FOREIGN, FOREIGN, Some("C:"), Some(NATIVE), Some(WIM_ERROR)),
            (NATIVE, NATIVE, Some(NATIVE), None, Some(WIM_ERROR)),
            ("boot", "boot", Some("C:"), Some(NATIVE), Some(WIM_ERROR)),
            ("locate", "C:", Some("C:"), Some(NATIVE), Some(WIM_ERROR)),
            ("C:", "C:", None, Some(NATIVE), Some(SDI_ERROR)),
            ("C:", "C:", Some("D:"), Some(NATIVE), Some(SDI_ERROR)),
            ("C:", "C:", Some(FOREIGN), Some(NATIVE), Some(SDI_ERROR)),
            ("C:", "C:", Some(NATIVE), None, Some(SDI_ERROR)),
        ] {
            let sdi = sdi_volume.map_or_else(String::new, |volume| {
                format!("ramdisksdidevice partition={volume}\r\n")
            });
            let listing = format!(
                "{boot_order}Windows Boot Loader\r\n-------------------\r\nidentifier {LOADER}\r\n\
                 device ramdisk=[{device}]\\HotPE\\boot.WIM,{RAMDISK}\r\n\
                 osdevice ramdisk=[{os_device}]\\HotPE\\boot.WIM,{RAMDISK}\r\n\
                 path \\windows\\system32\\boot\\winload.efi\r\n\r\n\
                 Device options\r\n--------------\r\nidentifier {RAMDISK}\r\n\
                 {sdi}ramdisksdipath \\HotPE\\boot.SDI\r\n\r\n"
            );
            let actual =
                verify_install_bcd(&listing, Firmware::Uefi, 9, SystemVolume::new("C:", native))
                    .err()
                    .map(|error| error.to_string());
            assert_eq!(
                actual.as_deref(),
                expected_error,
                "{device}, {os_device}, {sdi}"
            );
        }
    }

    #[test]
    fn timeout_write_with_stale_readback_rolls_back_instead_of_reporting_success() {
        let change = timeout_change(boot_manager(MANAGER).unwrap(), 12).unwrap();
        let mut executed = Vec::new();
        let result = apply_bcd(
            &[change],
            |args| {
                executed.push(args.to_vec());
                Ok(())
            },
            || verify_timeout(MANAGER, 12),
        );
        let error = result.unwrap_err().to_string();
        assert!(error.contains("预期 12 秒，实际为 9"));
        assert_eq!(
            executed,
            [args(&["/timeout", "12"]), args(&["/timeout", "9"])]
        );
        assert!(
            verify_timeout(
                &MANAGER.replace("timeout                 9", "timeout 12"),
                12
            )
            .is_ok()
        );
    }

    #[test]
    fn failed_uninstall_restores_custom_boot_manager_lists_and_ramdisk_description() {
        const FIRST: &str = "{aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}";
        const LAST: &str = "{bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb}";
        const DESCRIPTION: &str = "自定义 HotPE 内存盘";
        let before = format!(
            "Windows Boot Manager\r\n--------------------\r\nidentifier {BOOTMGR}\r\n\
             default {LOADER}\r\ndisplayorder {FIRST}\r\n    {LOADER}\r\n    {LAST}\r\n\
             bootsequence {LAST}\r\n    {LOADER}\r\n    {FIRST}\r\n\
             toolsdisplayorder {LOADER}\r\n    {LAST}\r\n\
             timeout 9\r\n\r\nWindows Boot Loader\r\n-------------------\r\nidentifier {LOADER}\r\n\
             device ramdisk=[C:]\\HotPE\\boot.WIM,{RAMDISK}\r\n\r\n\
             Device options\r\n--------------\r\nidentifier {RAMDISK}\r\n\
             description {DESCRIPTION}\r\n\
             ramdisksdidevice partition=C:\r\nramdisksdipath \\HotPE\\boot.SDI\r\n\r\n"
        );
        let initial_lists = [
            ("/displayorder", args(&[FIRST, LOADER, LAST])),
            ("/bootsequence", args(&[LAST, LOADER, FIRST])),
            ("/toolsdisplayorder", args(&[LOADER, LAST])),
        ];
        let changes = remove_bcd(&before, SYSTEM_VOLUME).unwrap();
        for fail_deletion in [true, false] {
            let mut lists = initial_lists.clone();
            let mut default = LOADER.to_owned();
            let mut description = Some(DESCRIPTION.to_owned());
            let result = apply_bcd(
                &changes,
                |args| {
                    match args[0].as_str() {
                        "/delete" if args[1] == LOADER => {
                            for (_, list) in &mut lists {
                                list.retain(|item| item != LOADER);
                            }
                            default = FIRST.to_owned();
                        }
                        "/delete" if args[1] == RAMDISK => {
                            ensure!(!fail_deletion, "simulated deletion failure");
                            description = None;
                        }
                        "/create" if args[1] == RAMDISK => description = Some(args[3].clone()),
                        "/default" => default.clone_from(&args[1]),
                        command => {
                            if let Some((_, list)) =
                                lists.iter_mut().find(|(key, _)| *key == command)
                            {
                                *list = args[1..].to_vec();
                            }
                        }
                    }
                    Ok(())
                },
                || {
                    assert!(!fail_deletion);
                    bail!("simulated validation failure")
                },
            );
            let expected_error = if fail_deletion {
                "simulated deletion failure"
            } else {
                "simulated validation failure"
            };
            assert_eq!(result.unwrap_err().to_string(), expected_error);
            assert_eq!(lists, initial_lists);
            assert_eq!(default, LOADER);
            assert_eq!(description.as_deref(), Some(DESCRIPTION));
        }

        let unrelated = before
            .replace(&format!("default {LOADER}"), &format!("default {FIRST}"))
            .replace(
                &format!("toolsdisplayorder {LOADER}"),
                &format!("toolsdisplayorder {FIRST}"),
            );
        let changes = remove_bcd(&unrelated, SYSTEM_VOLUME).unwrap();
        assert!(
            changes[0]
                .undo
                .iter()
                .all(|command| !matches!(command[0].as_str(), "/default" | "/toolsdisplayorder"))
        );
    }

    #[test]
    fn file_transaction_can_restore_previous_directory() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("live");
        let backup = scratch.path().join("backup");
        let stage = scratch.path().join("stage");
        fs::create_dir_all(root.join("HotPE")).unwrap();
        fs::create_dir(&backup).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::write(root.join("HotPE/version"), "old").unwrap();
        fs::write(stage.join("version"), "new").unwrap();
        let mut directory = DirectoryChanges::new(&root, &backup);
        directory.replace("HotPE", Some(&stage)).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("HotPE/version")).unwrap(),
            "new"
        );
        directory.rollback().unwrap();
        assert_eq!(
            fs::read_to_string(root.join("HotPE/version")).unwrap(),
            "old"
        );
    }
}
