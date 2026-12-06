mod inventory;
mod metadata;
mod system;
mod usb;
mod usb_boot;

use crate::local::{LocalPaths, release_id_from_iso_name};
use anyhow::{Context, Result, ensure};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

use super::{Firmware, Inventory, Operation};

pub(super) fn probe(paths: &LocalPaths) -> Result<Inventory> {
    inventory::read(&Machine::new(paths)?)
}

pub(super) fn perform(
    paths: &LocalPaths,
    action: Operation,
    selected_id: Option<&str>,
    image: Option<&Path>,
    mut notify: impl FnMut(i32, &str),
) -> Result<()> {
    let _lock = OperationLock::acquire()?;
    let machine = Machine::new(paths)?;
    match action {
        Operation::SetBootWait(seconds) => system::set_boot_wait(&machine, seconds),
        Operation::UninstallSystem => system::uninstall(&machine, &mut notify),
        Operation::RestoreUsb => usb::restore(
            &machine,
            selected_id.context("请先选择 U 盘。")?,
            &mut notify,
        ),
        Operation::InstallSystem | Operation::UpdateSystem => {
            let image = image.context("还未下载 HotPE 镜像。")?;
            system::install(
                &machine,
                image,
                action == Operation::UpdateSystem,
                &mut notify,
            )
        }
        Operation::InstallUsb | Operation::UpdateUsb => {
            let id = selected_id.context("请先选择 U 盘。")?;
            let image = image.context("还未下载 HotPE 镜像。")?;
            usb::install(
                &machine,
                id,
                image,
                action == Operation::UpdateUsb,
                &mut notify,
            )
        }
    }
}

#[cfg(windows)]
struct OperationLock(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl OperationLock {
    fn acquire() -> Result<Self> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};

        let name: Vec<_> = r"Global\VirtualHotBar.HotPE.DiskOperation"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: The optional security attributes are null and name is terminated.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error()).context("无法建立磁盘任务锁。");
        }
        // SAFETY: CreateMutexW returned a live handle owned by this function.
        let owned = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) };
        // SAFETY: The handle is live for this call.
        match unsafe { WaitForSingleObject(handle, 0) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(owned)),
            WAIT_TIMEOUT => anyhow::bail!("已有磁盘或引导任务在运行。"),
            _ => Err(std::io::Error::last_os_error()).context("无法获取磁盘任务锁。"),
        }
    }
}

#[cfg(windows)]
impl Drop for OperationLock {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::ReleaseMutex;
        // SAFETY: The operation keeps the mutex on its acquiring thread.
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}

#[cfg(not(windows))]
struct OperationLock;

#[cfg(not(windows))]
impl OperationLock {
    fn acquire() -> Result<Self> {
        anyhow::bail!("Windows 磁盘任务不可用。")
    }
}

struct Machine<'a> {
    paths: &'a LocalPaths,
    system_dir: PathBuf,
    system_root: PathBuf,
}

impl<'a> Machine<'a> {
    #[cfg(windows)]
    fn new(paths: &'a LocalPaths) -> Result<Self> {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

        let mut buffer = [0_u16; 32768];
        // SAFETY: The buffer is writable and its reported capacity is exact.
        let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
        ensure!(
            length > 0 && (length as usize) < buffer.len(),
            "无法获取 Windows 系统目录。"
        );
        let system_dir = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length as usize]));
        let system_root = system_dir
            .ancestors()
            .last()
            .context("无法确定 Windows 系统盘。")?
            .to_path_buf();
        ensure!(system_root.has_root(), "Windows 系统盘路径无效。");
        Ok(Self {
            paths,
            system_dir,
            system_root,
        })
    }

    #[cfg(not(windows))]
    fn new(_paths: &'a LocalPaths) -> Result<Self> {
        anyhow::bail!("Windows 工具不可用。")
    }

    fn firmware(&self) -> Firmware {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::SystemInformation::GetFirmwareType;
            let mut kind = 0;
            // SAFETY: The API receives writable storage for a FIRMWARE_TYPE value.
            if unsafe { GetFirmwareType(&mut kind) } != 0 {
                match kind {
                    1 => return Firmware::Legacy,
                    2 => return Firmware::Uefi,
                    _ => {}
                }
            }
            if let Ok(output) = run(&mut self.bundle_tool("BootMode.exe")) {
                return bootmode_firmware(&decode_output(&output.stdout));
            }
        }
        Firmware::Unknown
    }

    fn system_tool(&self, name: &str) -> Command {
        command(self.system_dir.join(name))
    }

    fn bundle_tool(&self, name: &str) -> Command {
        let tool = self.paths.tools.join(name);
        let mut cmd = command(&tool);
        if let Some(dir) = tool.parent() {
            cmd.current_dir(dir);
        }
        cmd
    }

    fn scratch(&self, prefix: &str) -> Result<TempDir> {
        fs::create_dir_all(&self.paths.temp)?;
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(&self.paths.temp)
            .context("无法创建任务临时目录。")
    }
}

fn bootmode_firmware(output: &str) -> Firmware {
    match output.split_whitespace().next() {
        Some(mode) if mode.eq_ignore_ascii_case("UEFI") => Firmware::Uefi,
        Some(mode) if mode.eq_ignore_ascii_case("Legacy") => Firmware::Legacy,
        _ => Firmware::Unknown,
    }
}

fn command(path: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The application provides progress, so background tools need no console window.
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn run(cmd: &mut Command) -> Result<Output> {
    let label = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd.output().with_context(|| format!("无法启动 {label}"))?;
    ensure!(
        output.status.success(),
        "{label} 退出状态 {}\n{}\n{}",
        output.status,
        decode_output(&output.stdout).trim(),
        decode_output(&output.stderr).trim(),
    );
    Ok(output)
}

fn decode_output(bytes: &[u8]) -> String {
    if let Some(bytes) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return decode_utf16_output(bytes, u16::from_le_bytes);
    }
    if let Some(bytes) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return decode_utf16_output(bytes, u16::from_be_bytes);
    }
    if bytes.get(1) == Some(&0) {
        return decode_utf16_output(bytes, u16::from_le_bytes);
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    if let Ok(value) = std::str::from_utf8(bytes) {
        return value.to_owned();
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::GetOEMCP;

        // SAFETY: This API takes no pointers and returns the default OEM code page.
        let code_page = unsafe { GetOEMCP() };
        if let Some(decoded) = decode_windows_code_page(bytes, code_page) {
            return decoded;
        }
    }
    encoding_rs::GBK.decode(bytes).0.into_owned()
}

fn decode_utf16_output(bytes: &[u8], byte_order: fn([u8; 2]) -> u16) -> String {
    let (pairs, trailing) = bytes.as_chunks::<2>();
    let units: Vec<_> = pairs.iter().copied().map(byte_order).collect();
    let mut text = String::from_utf16_lossy(&units);
    if !trailing.is_empty() {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    text
}

#[cfg(windows)]
fn decode_windows_code_page(bytes: &[u8], code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};

    let length = i32::try_from(bytes.len()).ok()?;
    let mut wide = vec![0_u16; bytes.len()];
    // SAFETY: The input and output are disjoint, with explicit byte and UTF-16 element counts.
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            length,
            wide.as_mut_ptr(),
            length,
        )
    };
    (written > 0).then(|| String::from_utf16_lossy(&wide[..written as usize]))
}

fn validate_archive_listing(listing: &str) -> Result<()> {
    let mut saw_entries = false;
    let mut count = 0;
    for line in listing.lines() {
        if line.trim() == "----------" {
            saw_entries = true;
            continue;
        }
        if !saw_entries {
            continue;
        }
        if let Some(value) = line.strip_prefix("Path = ") {
            ensure!(safe_archive_path(value), "镜像包含无效的路径 {value:?}。");
            count += 1;
        }
        // 7-Zip lists an empty symbolic-link property on ordinary Rock Ridge entries.
        ensure!(
            line.strip_prefix("Symbolic Link = ")
                .is_none_or(str::is_empty)
                && !line.starts_with("Hard Link = "),
            "镜像包含链接条目。"
        );
    }
    ensure!(count > 0, "镜像没有可解压条目。");
    Ok(())
}

fn safe_archive_path(value: &str) -> bool {
    !value.is_empty()
        && !value.split(['/', '\\']).any(|part| {
            let device = part.split('.').next().unwrap_or("").to_ascii_uppercase();
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with([' ', '.'])
                || part
                    .chars()
                    .any(|ch| ch.is_control() || "<>:\"|?*".contains(ch))
                || matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || (device.len() == 4
                    && (device.starts_with("COM") || device.starts_with("LPT"))
                    && matches!(device.as_bytes()[3], b'1'..=b'9'))
        })
}

fn extract_image(machine: &Machine<'_>, image: &Path, destination: &Path) -> Result<()> {
    ensure!(image.is_file(), "找不到 HotPE 镜像。");
    let image = image.canonicalize()?;
    let listing = run(machine
        .bundle_tool("7z/7z.exe")
        .args(["l", "-slt", "-sccUTF-8", "--"])
        .arg(&image))?;
    validate_archive_listing(&decode_output(&listing.stdout))?;
    let mut output = std::ffi::OsString::from("-o");
    output.push(destination);
    run(machine
        .bundle_tool("7z/7z.exe")
        .args(["x", "-y", "-sccUTF-8"])
        .arg(output)
        .arg("--")
        .arg(&image))?;
    let hotpe = destination.join("HotPE");
    ensure!(
        hotpe.join("confi.ini").is_file() && hotpe.join("boot.wim").is_file(),
        "镜像缺少 HotPE 启动文件。"
    );
    Ok(())
}

fn ensure_not_link(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(!metadata.is_symlink(), "不跟随链接 {path:?}。");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    metadata.file_attributes() & 0x400 == 0,
                    "不写入重解析点 {path:?}。"
                );
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug)]
struct ReadonlyFileReplacement;

impl std::fmt::Display for ReadonlyFileReplacement {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Windows 拒绝替换只读文件。")
    }
}

#[cfg(windows)]
fn readonly_replacement_collision(error: &std::io::Error, destination: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    };

    // FAT32 on WinPE can report ERROR_ALREADY_EXISTS for an attempted replacement.
    error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32)
        && fs::symlink_metadata(destination).is_ok_and(|metadata| {
            let attributes = metadata.file_attributes();
            metadata.is_file()
                && attributes & FILE_ATTRIBUTE_READONLY != 0
                && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
        })
}

fn copy_file(source: &Path, destination: &Path) -> Result<()> {
    use std::io::Write;
    ensure_not_link(source)?;
    ensure_not_link(destination)?;
    let parent = destination.parent().context("缺少目标文件目录。")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    let mut source_file = fs::File::open(source)?;
    let size = source_file.metadata()?.len();
    let copied = std::io::copy(&mut source_file, &mut staged)?;
    ensure!(copied == size, "文件复制不完整 {source:?}。");
    staged.flush()?;
    staged.as_file().sync_all()?;
    let persisted = staged.persist(destination);
    #[cfg(windows)]
    let persisted = persisted.map_err(|error| {
        if readonly_replacement_collision(&error.error, destination) {
            return anyhow::Error::new(error).context(ReadonlyFileReplacement);
        }
        anyhow::Error::new(error)
    });
    persisted.with_context(|| format!("无法保存 {destination:?}"))?;
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path, skip: impl Fn(&Path) -> bool) -> Result<()> {
    fn visit(
        source: &Path,
        destination: &Path,
        relative: &Path,
        skip: &dyn Fn(&Path) -> bool,
    ) -> Result<()> {
        if skip(relative) {
            return Ok(());
        }
        ensure_not_link(source)?;
        ensure_not_link(destination)?;
        let info = fs::metadata(source)?;
        if info.is_dir() {
            fs::create_dir_all(destination)?;
            for entry in fs::read_dir(source)? {
                let item = entry?;
                visit(
                    &item.path(),
                    &destination.join(item.file_name()),
                    &relative.join(item.file_name()),
                    skip,
                )?;
            }
        } else {
            ensure!(info.is_file(), "不支持的镜像条目 {source:?}。");
            copy_file(source, destination)?;
        }
        Ok(())
    }
    visit(source, destination, Path::new(""), &skip)
}

fn remove_obsolete_base_modules(root: &Path) -> Result<()> {
    let directory = root.join("HotProgMods");
    ensure_not_link(&directory)?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_ascii_lowercase) else {
            continue;
        };
        if name.starts_with("hotpe基础包_")
            && name.ends_with(".hpm")
            && entry.file_type()?.is_file()
        {
            ensure_not_link(&entry.path())?;
            fs::remove_file(entry.path())
                .with_context(|| format!("无法移除旧版 HotPE 基础包 {name}"))?;
        }
    }
    Ok(())
}

fn existing_module(destination: &Path, relative: &Path) -> bool {
    let file = destination.join(relative);
    if file.is_file() {
        return true;
    }
    let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower_name = name.to_ascii_lowercase();
    let alternate = if lower_name.ends_with(".hpm.off") {
        name[..name.len() - 4].to_owned()
    } else if lower_name.ends_with(".hpm") {
        format!("{name}.off")
    } else {
        return false;
    };
    file.with_file_name(alternate).is_file()
}

fn file_matches(path: &Path, reference: &Path) -> Result<()> {
    use std::io::Read;
    ensure_not_link(path)?;
    ensure_not_link(reference)?;
    let mut actual = fs::File::open(path)?;
    let mut wanted = fs::File::open(reference)?;
    let mut actual_buffer = [0_u8; 65536];
    let mut wanted_buffer = [0_u8; 65536];
    ensure!(
        actual.metadata()?.len() == wanted.metadata()?.len(),
        "写入文件大小不匹配 {path:?}。"
    );
    loop {
        let read = wanted.read(&mut wanted_buffer)?;
        if read == 0 {
            break;
        }
        actual.read_exact(&mut actual_buffer[..read])?;
        ensure!(
            actual_buffer[..read] == wanted_buffer[..read],
            "写入文件校验失败 {path:?}。"
        );
    }
    Ok(())
}

fn set_hidden(machine: &Machine<'_>, path: &Path, recursive: bool) -> Result<()> {
    if path.exists() {
        ensure_not_link(path)?;
        let mut cmd = machine.system_tool("attrib.exe");
        cmd.args(["+S", "+H"]).arg(path);
        if recursive {
            cmd.args(["/S", "/D"]);
        }
        run(&mut cmd)?;
        if recursive && path.is_dir() {
            run(machine
                .system_tool("attrib.exe")
                .args(["+S", "+H"])
                .arg(path.join("*"))
                .args(["/S", "/D"]))?;
        }
    }
    Ok(())
}

fn release_id(image: &Path) -> Result<u64> {
    let name = image
        .file_name()
        .and_then(|name| name.to_str())
        .context("无法读取镜像文件名。")?;
    // Match the cache and the old client: a renamed valid image installs with
    // version 0, which remains eligible for upgrade when a newer ISO is found.
    Ok(release_id_from_iso_name(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn only_a_readonly_regular_file_supports_recovery_from_exists_on_replace() -> Result<()> {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};

        let scratch = tempfile::tempdir()?;
        let file = scratch.path().join("loader.efi");
        let exists = std::io::Error::from_raw_os_error(ERROR_ALREADY_EXISTS as i32);
        assert!(!readonly_replacement_collision(&exists, &file));
        fs::write(&file, b"previous loader")?;
        assert!(!readonly_replacement_collision(&exists, &file));
        let writable = fs::metadata(&file)?.permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&file, read_only)?;
        assert!(readonly_replacement_collision(&exists, &file));
        let other = std::io::Error::from_raw_os_error(ERROR_FILE_EXISTS as i32);
        assert!(!readonly_replacement_collision(&other, &file));
        assert!(!readonly_replacement_collision(&exists, scratch.path()));
        fs::set_permissions(file, writable)?;
        Ok(())
    }

    #[test]
    fn archive_listing_accepts_empty_iso_symbolic_link_properties() {
        let listing = concat!(
            "Listing archive: C:\\isos\\HotPE.260101.iso\r\n\r\n",
            "--\r\nPath = C:\\isos\\HotPE.260101.iso\r\nType = Iso\r\n\r\n",
            "----------\r\n",
            "Path = Boot\r\nFolder = +\r\nSize = \r\nMode = \r\nSymbolic Link = \r\n\r\n",
            "Path = Boot\\boot.sdi\r\nFolder = -\r\nSize = 58\r\nSymbolic Link = \r\n\r\n",
            "Path = HotPE\\boot.wim\r\nFolder = -\r\nSize = 57\r\nSymbolic Link = \r\n\r\n",
        );
        assert!(validate_archive_listing(listing).is_ok());
    }

    #[test]
    fn archive_listing_rejects_windows_escape_and_links() {
        let ok = "Listing archive: C:\\data.iso\r\n----------\r\nPath = EFI\\BOOT\\BOOTX64.EFI\r\n";
        assert!(validate_archive_listing(ok).is_ok());
        for bad in [
            "..\\outside",
            "C:\\outside",
            "\\outside",
            "HotPE\\CON.txt",
            "a:stream",
            "a/./b",
        ] {
            assert!(validate_archive_listing(&format!("----------\nPath = {bad}\n")).is_err());
        }
        for link in [
            "Symbolic Link = target",
            "Symbolic Link =  ",
            "Hard Link = target",
        ] {
            assert!(
                validate_archive_listing(&format!("----------\nPath = link\n{link}\n")).is_err()
            );
        }
    }

    #[test]
    fn installed_modules_keep_their_enabled_state_during_upgrade() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("App.HPM.off"), b"inactive").unwrap();
        fs::write(root.path().join("Other.HPM"), b"active").unwrap();
        assert!(existing_module(root.path(), Path::new("App.HPM")));
        assert!(existing_module(root.path(), Path::new("Other.HPM.off")));
        assert!(!existing_module(root.path(), Path::new("New.HPM")));
    }

    #[test]
    fn accepts_only_documented_legacy_firmware_fallback_values() {
        assert_eq!(
            bootmode_firmware("UEFI | SecureBoot: Enabled\r\n"),
            Firmware::Uefi
        );
        assert_eq!(bootmode_firmware("Legacy\r\n"), Firmware::Legacy);
        assert_eq!(bootmode_firmware("无法查询: Legacy"), Firmware::Unknown);
    }

    #[test]
    fn parses_legacy_iso_versions() {
        assert_eq!(
            release_id(Path::new("HotPE.x64.251209.iso")).unwrap(),
            251209
        );
        assert_eq!(
            release_id(Path::new("HotPE.x64.240630.iso")).unwrap(),
            240630
        );
        assert_eq!(release_id(Path::new("重命名.iso")).unwrap(), 0);
    }

    #[test]
    fn decodes_unicode_and_legacy_chinese_tool_output() {
        let text = "启动管理器 · système";
        let utf16_be = [0xfe, 0xff]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect::<Vec<_>>();
        assert_eq!(decode_output(&utf16_be), text);
        assert_eq!(decode_output(&[0xef, 0xbb, 0xbf, b'A']), "A");
        assert_eq!(decode_output(&[0xff, 0xfe, b'A', 0]), "A");
        assert_eq!(decode_output(&[b'A', 0, b'B', 0]), "AB");
        assert_eq!(decode_output(&[0xfe, 0xff, 0, b'A', 0]), "A�");
        let gbk = encoding_rs::GBK.encode("完成").0;
        #[cfg(not(windows))]
        assert_eq!(decode_output(&gbk), "完成");
        #[cfg(windows)]
        assert_eq!(decode_windows_code_page(&gbk, 936).as_deref(), Some("完成"));
    }

    #[cfg(windows)]
    #[test]
    fn decodes_windows_tool_bytes_under_the_requested_code_page() {
        assert_eq!(decode_windows_code_page(&[0x82], 437).as_deref(), Some("é"));
        assert_eq!(decode_windows_code_page(&[0x80], 866).as_deref(), Some("А"));
        assert_eq!(
            decode_windows_code_page(&[0x80], 1252).as_deref(),
            Some("€")
        );
        assert!(decode_windows_code_page(&[0x81], 936).is_none());
    }
}
