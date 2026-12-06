use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};

use super::download::DownloadReservation;
use crate::local::validate_basename;

const PROGRAM: &str = if cfg!(windows) {
    "HotPE_Client.exe"
} else {
    "HotPE_Client"
};
const ARCHIVE_PROGRAM: &str = "HotPE_Client.exe";
const ARCHIVE_ROOT: &str = "HotPE_Client";
const ARCHIVE_SIGNATURE: [u8; 6] = [0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c];
const ARCHIVE_HEADER_SIZE: usize = 32;
const UPDATE_DIRECTORY: &str = "resources/temp/native-updates";
const UPDATE_MARK: &str = "update.mark";

#[derive(Debug)]
pub struct PreparedUpdate {
    pub stage: PathBuf,
    pub updater: PathBuf,
}

impl PreparedUpdate {
    pub fn launch(&self, root: &Path, old_pid: u32) -> Result<()> {
        ensure!(cfg!(windows), "客户端自更新需要 Windows");
        let root = fs::canonicalize(root)?;
        ensure!(
            fs::canonicalize(&self.stage)?.starts_with(root.join(UPDATE_DIRECTORY)),
            "更新暂存目录不属于此客户端"
        );
        quiet_command(&self.updater)
            .arg("--apply-update")
            .arg(&root)
            .arg(&self.stage)
            .arg(old_pid.to_string())
            .current_dir(&root)
            .spawn()
            .context("无法启动更新程序")?;
        Ok(())
    }
}

pub fn prepare_update(root: &Path, seven_zip: &Path, archive: &Path) -> Result<PreparedUpdate> {
    ensure!(cfg!(windows), "客户端自更新需要 Windows");
    let root = fs::canonicalize(root).context("无法定位客户端文件夹")?;
    ensure_plain_update_node(
        &fs::symlink_metadata(archive).context("无法读取下载的客户端更新包")?,
    )?;
    let archive = fs::canonicalize(archive).context("无法读取下载的客户端更新包")?;
    let binary = fs::canonicalize(seven_zip).context("找不到 7-Zip")?;
    let stage_store = root.join(UPDATE_DIRECTORY);
    fs::create_dir_all(&stage_store)?;
    let stage_store = fs::canonicalize(stage_store)?;
    ensure!(stage_store.starts_with(&root), "更新暂存目录位于客户端之外");
    prepare_archive(&root, &stage_store, &binary, &archive)
}

fn prepare_archive(
    root: &Path,
    stage_store: &Path,
    seven_zip: &Path,
    archive: &Path,
) -> Result<PreparedUpdate> {
    let temporary = tempfile::Builder::new()
        .prefix("stage-")
        .tempdir_in(stage_store)?;
    // Listing and extraction must operate on the same bytes even if a cache entry changes.
    let archive_snapshot = temporary.path().join("package.7z");
    ensure_plain_update_node(&fs::symlink_metadata(archive)?)?;
    fs::copy(archive, &archive_snapshot).context("无法暂存客户端更新包")?;
    if let Err(error) = prepare_snapshot(root, temporary.path(), seven_zip, &archive_snapshot) {
        if error.downcast_ref::<RejectedUpdateArchive>().is_none()
            || !is_native_cache_archive(root, archive)
        {
            return Err(error);
        }
        return Err(
            match quarantine_rejected_archive(archive, &archive_snapshot) {
                Ok(Some(rejected)) => error.context(format!(
                    "已保留被拒绝的客户端更新包：{}",
                    rejected.display()
                )),
                Ok(None) => error,
                Err(recovery) => {
                    error.context(format!("无法移动被拒绝的客户端更新包：{recovery:#}"))
                }
            },
        );
    }
    fs::remove_file(&archive_snapshot)?;
    let stage = temporary.keep();
    Ok(PreparedUpdate {
        updater: stage.join("HotPE_Updater.exe"),
        stage,
    })
}

#[derive(Debug)]
struct RejectedUpdateArchive(&'static str);

impl std::fmt::Display for RejectedUpdateArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

fn prepare_snapshot(root: &Path, stage: &Path, seven_zip: &Path, snapshot: &Path) -> Result<()> {
    let mut header = [0_u8; ARCHIVE_HEADER_SIZE];
    let mut package = File::open(snapshot)?;
    let package_size = package.metadata()?.len();
    ensure!(
        package_size >= ARCHIVE_HEADER_SIZE as u64,
        RejectedUpdateArchive("客户端更新包的 7z 文件头不完整")
    );
    package.read_exact(&mut header)?;
    ensure!(
        header[..ARCHIVE_SIGNATURE.len()] == ARCHIVE_SIGNATURE,
        RejectedUpdateArchive("客户端更新包不是 7z 格式")
    );
    let next_header_offset = u64::from_le_bytes(header[12..20].try_into()?);
    let next_header_size = u64::from_le_bytes(header[20..28].try_into()?);
    ensure!(
        next_header_offset
            .checked_add(next_header_size)
            .is_some_and(|end| end <= package_size - ARCHIVE_HEADER_SIZE as u64),
        RejectedUpdateArchive("客户端更新包的 7z 目录不完整")
    );
    drop(package);
    let listing = quiet_command(seven_zip)
        .args(["l", "-slt", "-ba", "-sccUTF-8", "--"])
        .arg(snapshot)
        .output()
        .context("无法读取客户端更新包目录")?;
    ensure!(
        listing.status.success(),
        "无法列出客户端更新包：{}",
        String::from_utf8_lossy(&listing.stderr).trim()
    );
    let list = String::from_utf8(listing.stdout).context("更新包文件名不是有效的 UTF-8")?;
    validate_archive_listing(&list).context(RejectedUpdateArchive("客户端更新包的文件记录无效"))?;

    let extraction = stage.join("payload");
    fs::create_dir(&extraction)?;
    let mut output_directory = std::ffi::OsString::from("-o");
    output_directory.push(&extraction);
    let result = quiet_command(seven_zip)
        .args(["x", "-y", "-sccUTF-8"])
        .arg(output_directory)
        .arg("--")
        .arg(snapshot)
        .output()
        .context("无法解压客户端更新包")?;
    ensure!(
        result.status.success(),
        "更新包解压失败：{}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    inspect_payload_tree(&extraction)?;
    let payload = payload_root(&extraction)?;
    let source = root.join(PROGRAM);
    let source_machine = executable_machine(&source).context("当前客户端可执行文件无效")?;
    let new_machine = executable_machine(&payload.join(ARCHIVE_PROGRAM)).map_err(|error| {
        if error
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() != io::ErrorKind::UnexpectedEof)
        {
            error.context("无法读取更新包中的客户端可执行文件")
        } else {
            error.context(RejectedUpdateArchive("更新包中的客户端可执行文件无效"))
        }
    })?;
    ensure!(
        new_machine == source_machine,
        RejectedUpdateArchive("更新包的处理器架构与当前客户端不匹配")
    );
    fs::copy(&source, stage.join("HotPE_Updater.exe")).context("无法暂存更新程序")?;
    Ok(())
}

pub(super) fn is_native_cache_archive(root: &Path, archive: &Path) -> bool {
    let Some(version) = archive.parent() else {
        return false;
    };
    let cache = crate::local::LocalPaths::new(root.to_owned())
        .client_cache
        .join("native");
    let Ok(cache) = cache.canonicalize() else {
        return false;
    };
    cache != root
        && cache.starts_with(root)
        && version.parent() == Some(cache.as_path())
        && version
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.parse::<u64>().is_ok())
        && archive
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("7z"))
}

fn quarantine_rejected_archive(archive: &Path, snapshot: &Path) -> Result<Option<PathBuf>> {
    let _reservation = DownloadReservation::acquire(archive)?;
    if !matches_snapshot(archive, snapshot)? {
        return Ok(None);
    }
    let parent = archive.parent().context("客户端更新包没有父目录")?;
    let name = archive.file_name().context("客户端更新包文件名无效")?;
    let folder = tempfile::Builder::new()
        .prefix(".hotpe-rejected-update-")
        .tempdir_in(parent)?;
    let rejected = folder.path().join(name);
    fs::rename(archive, &rejected)?;
    let folder = folder.keep();

    // A different process can replace the cache entry between comparison and rename.
    let proof = matches_snapshot(&rejected, snapshot);
    if matches!(proof, Ok(true)) {
        return Ok(Some(rejected));
    }
    (|| -> Result<()> {
        let mut moved = tempfile::TempPath::try_from_path(rejected.clone())?;
        moved.disable_cleanup(true);
        moved
            .persist_noclobber(archive)
            .map_err(|error| error.error)?;
        Ok(())
    })()
    .with_context(|| format!("无法放回已更改的缓存，文件已保留在 {}", rejected.display()))?;
    let _ = fs::remove_dir(folder);
    proof.map(|_| None)
}

fn matches_snapshot(archive: &Path, snapshot: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(archive) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() || ensure_plain_update_node(&metadata).is_err() {
        return Ok(false);
    }
    let mut archive = File::open(archive)?;
    let mut snapshot = File::open(snapshot)?;
    if archive.metadata()?.len() != snapshot.metadata()?.len() {
        return Ok(false);
    }
    let mut actual = [0_u8; 16 * 1024];
    let mut expected = [0_u8; 16 * 1024];
    loop {
        let count = snapshot.read(&mut expected)?;
        if count == 0 {
            return Ok(archive.read(&mut actual)? == 0);
        }
        archive.read_exact(&mut actual[..count])?;
        if actual[..count] != expected[..count] {
            return Ok(false);
        }
    }
}

fn validate_archive_listing(list: &str) -> Result<()> {
    let mut paths = HashSet::new();
    for line in list.lines() {
        if let Some(value) = line.strip_prefix("Path = ") {
            let normalized = value.replace('\\', "/");
            let mut has_component = false;
            for part in normalized.trim_end_matches('/').split('/') {
                validate_basename(part).with_context(|| format!("不安全的更新路径：{value}"))?;
                has_component = true;
            }
            ensure!(
                has_component && paths.insert(normalized.trim_end_matches('/').to_lowercase()),
                "更新包包含重复路径：{value}"
            );
        } else if line.starts_with("Symbolic Link =")
            || line.starts_with("Hard Link =")
            || line.starts_with("Reparse Point =")
        {
            bail!("更新包包含链接");
        } else if let Some(value) = line.strip_prefix("Attributes = ") {
            ensure!(
                !value
                    .split_ascii_whitespace()
                    .any(|item| item.starts_with('l')),
                "更新包包含符号链接"
            );
        }
    }
    ensure!(!paths.is_empty(), "更新包没有文件");
    Ok(())
}

fn inspect_payload_tree(directory: &Path) -> Result<()> {
    let directory_metadata = fs::symlink_metadata(directory)?;
    ensure_plain_update_node(&directory_metadata)?;
    ensure!(directory_metadata.is_dir(), "更新包目录无效");
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        validate_basename(
            name.to_str()
                .context(RejectedUpdateArchive("更新包含非 UTF-8 文件名"))?,
        )
        .context(RejectedUpdateArchive("客户端更新包的文件名无效"))?;
        let metadata = fs::symlink_metadata(entry.path())?;
        ensure_plain_update_node(&metadata)
            .context(RejectedUpdateArchive("客户端更新包包含不受支持的文件"))?;
        if metadata.is_dir() {
            inspect_payload_tree(&entry.path())?;
        }
    }
    Ok(())
}

fn ensure_plain_update_node(metadata: &fs::Metadata) -> Result<()> {
    ensure!(
        metadata.is_dir() || metadata.is_file(),
        "更新包包含链接或其他特殊文件"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        ensure!(
            metadata.file_attributes() & REPARSE_POINT == 0,
            "更新包包含重解析点"
        );
    }
    Ok(())
}

fn payload_root(extraction: &Path) -> Result<PathBuf> {
    let folder = extraction.join(ARCHIVE_ROOT);
    let root = if folder.try_exists()? && fs::symlink_metadata(&folder)?.is_dir() {
        folder
    } else {
        extraction.to_path_buf()
    };
    let program = root.join(ARCHIVE_PROGRAM);
    ensure!(
        program.try_exists()? && fs::symlink_metadata(&program)?.is_file(),
        RejectedUpdateArchive("更新包缺少 HotPE_Client.exe")
    );
    ensure!(
        !root.join("resources/app.asar").try_exists()?
            && !root.join("resources/app").try_exists()?
            && !root.join("chrome_elf.dll").try_exists()?,
        RejectedUpdateArchive("服务提供的是 Electron 客户端包，当前原生客户端需要同渠道更新包")
    );
    Ok(root)
}

fn executable_machine(path: &Path) -> Result<u16> {
    const IMAGE_FILE_EXECUTABLE_IMAGE: u16 = 0x0002;
    const IMAGE_FILE_DLL: u16 = 0x2000;
    const COFF_HEADER_END: u64 = 24;

    let mut file = File::open(path)?;
    let mut head = [0_u8; 64];
    file.read_exact(&mut head)?;
    ensure!(&head[..2] == b"MZ", "不是 Windows 可执行文件");
    let pe_offset = u32::from_le_bytes(head[60..64].try_into()?);
    ensure!(u64::from(pe_offset) >= 64, "可执行文件的头无效");
    file.seek(SeekFrom::Start(u64::from(pe_offset)))?;
    let mut pe = [0_u8; 26];
    file.read_exact(&mut pe)
        .context("可执行文件的 PE 头不完整")?;
    ensure!(&pe[..4] == b"PE\0\0", "可执行文件的 PE 签名无效");
    let characteristics = u16::from_le_bytes(pe[22..24].try_into()?);
    ensure!(
        characteristics & IMAGE_FILE_EXECUTABLE_IMAGE != 0 && characteristics & IMAGE_FILE_DLL == 0,
        "更新文件不是可启动的 PE 程序"
    );
    let optional_header_size = u16::from_le_bytes(pe[20..22].try_into()?);
    let minimum_size = match u16::from_le_bytes(pe[24..26].try_into()?) {
        0x010b => 96,
        0x020b => 112,
        _ => bail!("可执行文件的 PE 可选头格式无效"),
    };
    ensure!(
        optional_header_size >= minimum_size
            && u64::from(pe_offset) + COFF_HEADER_END + u64::from(optional_header_size)
                <= file.metadata()?.len(),
        "可执行文件的 PE 可选头不完整"
    );
    Ok(u16::from_le_bytes(pe[4..6].try_into()?))
}

pub fn apply_update(root: &Path, stage: &Path, old_pid: u32) -> Result<()> {
    ensure!(cfg!(windows), "客户端自更新需要 Windows");
    ensure!(
        old_pid != 0 && old_pid != std::process::id(),
        "原程序进程号不正确"
    );
    let root = fs::canonicalize(root)?;
    let stage = fs::canonicalize(stage)?;
    let expected = fs::canonicalize(root.join(UPDATE_DIRECTORY))?;
    ensure!(
        expected.starts_with(&root)
            && stage.parent().is_some_and(|parent| parent == expected)
            && stage
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("stage-")),
        "更新暂存目录无效"
    );
    let owner = fs::canonicalize(std::env::current_exe()?)?;
    ensure!(
        owner == stage.join("HotPE_Updater.exe"),
        "更新必须由暂存的更新程序执行"
    );
    wait_for_exit(old_pid)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(expected.join("apply.lock"))?;
    lock.try_lock().context("另一项客户端更新正在执行")?;

    let extraction = stage.join("payload");
    inspect_payload_tree(&extraction)?;
    let payload = payload_root(&extraction)?;
    let app = root.join(PROGRAM);
    ensure!(
        executable_machine(&payload.join(ARCHIVE_PROGRAM))? == executable_machine(&app)?,
        "更新包的处理器架构与当前客户端不匹配"
    );
    let marker = root.join(UPDATE_MARK);
    let mut created_marker = false;
    let result = deploy_payload(&root, &stage, &payload, || {
        if !marker.try_exists()? {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
                .context("无法创建更新完成标记")?;
            created_marker = true;
        }
        let probe = stage.join("started");
        let _ = fs::remove_file(&probe);
        let mut child = Command::new(&app)
            .current_dir(&root)
            .env("HOTPE_STARTUP_PROBE", &probe)
            .spawn()
            .context("启动更新后的客户端失败")?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if probe.is_file() {
                break;
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    ensure!(status.success(), "更新后的客户端启动失败：{status}");
                    bail!("更新后的客户端未完成启动握手");
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error).context("无法检查更新后的客户端启动状态");
                }
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!("更新后的客户端启动超时");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    });
    if let Err(error) = &result {
        if created_marker {
            let _ = fs::remove_file(marker);
        }
        if error.downcast_ref::<PreviousVersionRestored>().is_some() {
            Command::new(&app)
                .current_dir(&root)
                .spawn()
                .with_context(|| format!("{error:#}；无法重新启动旧客户端"))?;
        }
    }
    result
}

/// Removes staging directories left by a completed self-update. Running the client proves the
/// new version started; the apply lock avoids touching a concurrently running updater.
pub fn cleanup_update_stages(root: &Path) {
    let directory = root.join(UPDATE_DIRECTORY);
    let Ok(entries) = fs::read_dir(&directory) else {
        return;
    };
    let Ok(lock) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("apply.lock"))
    else {
        return;
    };
    if lock.try_lock().is_err() {
        return;
    }
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("stage-") {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && !is_reparse_point(&metadata)
            && let Err(error) = fs::remove_dir_all(&path)
        {
            eprintln!("无法清理更新暂存目录 {}: {error}", path.display());
        }
    }
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &fs::Metadata) -> bool {
    false
}

#[derive(Debug)]
struct PreviousVersionRestored;

impl std::fmt::Display for PreviousVersionRestored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "客户端文件已恢复到更新前的版本")
    }
}

struct Swap {
    from: PathBuf,
    destination: PathBuf,
    saved: PathBuf,
    saved_original: bool,
    moved_original: bool,
    installed: bool,
}

impl Swap {
    fn new(from: PathBuf, destination: PathBuf, saved: PathBuf) -> Self {
        Self {
            from,
            destination,
            saved,
            saved_original: false,
            moved_original: false,
            installed: false,
        }
    }

    fn install(&mut self) -> Result<()> {
        let replacement = fs::symlink_metadata(&self.from)?;
        ensure_plain_update_node(&replacement)?;
        match fs::symlink_metadata(&self.destination) {
            Ok(metadata) => {
                ensure_plain_update_node(&metadata)?;
                ensure!(
                    metadata.is_dir() == replacement.is_dir(),
                    "更新目标文件类型不匹配：{}",
                    self.destination.display()
                );
                if metadata.is_file() {
                    copy_synced(&self.destination, &self.saved)
                        .with_context(|| format!("无法备份 {}", self.destination.display()))?;
                } else {
                    fs::rename(&self.destination, &self.saved)
                        .with_context(|| format!("无法备份 {}", self.destination.display()))?;
                    self.moved_original = true;
                }
                self.saved_original = true;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if replacement.is_file() {
            OpenOptions::new()
                .write(true)
                .open(&self.from)?
                .sync_all()?;
        }
        fs::rename(&self.from, &self.destination)
            .with_context(|| format!("无法替换 {}", self.destination.display()))?;
        self.installed = true;
        Ok(())
    }

    fn restore(&mut self) -> Result<()> {
        if self.installed && self.saved_original && !self.moved_original {
            // The downloaded archive remains in cache, so preserving the rejected
            // replacement cannot decide whether the previous version was restored.
            let _ = copy_synced(&self.destination, &self.from);
            fs::rename(&self.saved, &self.destination)?;
            return Ok(());
        }
        if self.moved_original {
            if self.installed {
                self.relocate_rejected_directory()?;
            }
            fs::rename(&self.saved, &self.destination)?;
        } else if self.installed {
            fs::rename(&self.destination, &self.from)?;
        }
        Ok(())
    }

    fn relocate_rejected_directory(&self) -> Result<()> {
        match fs::symlink_metadata(&self.destination) {
            Ok(metadata) => {
                ensure_plain_update_node(&metadata)?;
                ensure!(metadata.is_dir(), "待回退的更新目录已变更");
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        if fs::symlink_metadata(&self.from)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            && fs::rename(&self.destination, &self.from).is_ok()
        {
            return Ok(());
        }

        // Preserve both directories when the staged path is no longer available.
        let backup = self.saved.parent().context("更新备份目录无效")?;
        let recovery = tempfile::Builder::new()
            .prefix("rejected-")
            .tempdir_in(backup)?;
        fs::rename(&self.destination, recovery.path().join("replacement"))
            .context("无法暂存被拒绝的更新目录")?;
        let _ = recovery.keep();
        Ok(())
    }
}

fn copy_synced(from: &Path, to: &Path) -> Result<()> {
    let mut input = File::open(from)?;
    let mut output = File::create_new(to)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    output.set_permissions(input.metadata()?.permissions())?;
    Ok(())
}

fn deploy_payload(
    root: &Path,
    stage: &Path,
    payload: &Path,
    start_new: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let resources = fs::canonicalize(root.join("resources"))?;
    ensure!(resources.starts_with(root), "客户端 resources 指向外部路径");
    let backup = stage.join("backup");
    fs::create_dir(&backup).context("不能覆盖已有的更新备份")?;

    let mut swaps = Vec::new();
    let tools = payload.join("resources/tools");
    if tools.is_dir() {
        swaps.push(Swap::new(
            tools,
            resources.join("tools"),
            backup.join("tools"),
        ));
    }

    for managed in ["README.md", "LICENSE", "licenses"] {
        let source = payload.join(managed);
        if source.try_exists()? {
            swaps.push(Swap::new(source, root.join(managed), backup.join(managed)));
        }
    }

    // The old executable remains runnable until the other managed files are in place.
    swaps.push(Swap::new(
        payload.join(ARCHIVE_PROGRAM),
        root.join(PROGRAM),
        backup.join(PROGRAM),
    ));
    let updated = (|| {
        for swap in &mut swaps {
            swap.install()?;
        }
        start_new()
    })();
    if let Err(error) = updated {
        let mut errors = Vec::new();
        for swap in swaps.iter_mut().rev() {
            if let Err(rollback) = swap.restore() {
                errors.push(format!("{}: {rollback:#}", swap.destination.display()));
            }
        }
        if !errors.is_empty() {
            bail!(
                "更新失败：{error:#}；回退未完成：{}；备份位置：{}",
                errors.join("；"),
                backup.display()
            );
        }
        return Err(error).context(PreviousVersionRestored);
    }
    Ok(())
}

fn quiet_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

#[cfg(windows)]
fn wait_for_exit(pid: u32) -> Result<()> {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    // SYNCHRONIZE is sufficient to wait for the original process.
    let handle = unsafe { OpenProcess(0x0010_0000, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(87) {
            return Ok(());
        }
        return Err(error).context("无法等待原客户端退出");
    }
    let result = unsafe { WaitForSingleObject(handle, 30_000) };
    let error = io::Error::last_os_error();
    unsafe { CloseHandle(handle) };
    match result {
        0 => Ok(()),
        258 => bail!("原客户端未在限定时间内退出"),
        _ => Err(error).context("无法等待原客户端退出"),
    }
}

#[cfg(not(windows))]
fn wait_for_exit(_pid: u32) -> Result<()> {
    bail!("客户端自更新需要 Windows");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn archive_header() -> [u8; ARCHIVE_HEADER_SIZE] {
        let mut header = [0_u8; ARCHIVE_HEADER_SIZE];
        header[..ARCHIVE_SIGNATURE.len()].copy_from_slice(&ARCHIVE_SIGNATURE);
        header
    }

    fn amd64_pe_header(characteristics: u16) -> Vec<u8> {
        let pe_offset = 64_usize;
        let optional_header_size = 112_u16;
        let mut image = vec![0_u8; pe_offset + 24 + usize::from(optional_header_size)];
        image[0..2].copy_from_slice(b"MZ");
        image[60..64].copy_from_slice(&(pe_offset as u32).to_le_bytes());
        image[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
        image[pe_offset + 4..pe_offset + 6].copy_from_slice(&0x8664_u16.to_le_bytes());
        image[pe_offset + 20..pe_offset + 22].copy_from_slice(&optional_header_size.to_le_bytes());
        image[pe_offset + 22..pe_offset + 24].copy_from_slice(&characteristics.to_le_bytes());
        image[pe_offset + 24..pe_offset + 26].copy_from_slice(&0x20b_u16.to_le_bytes());
        image
    }

    #[test]
    fn rejects_same_architecture_dlls_and_truncated_update_images() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let main = directory.path().join(ARCHIVE_PROGRAM);
        let executable = amd64_pe_header(0x0002);
        fs::write(&main, &executable)?;
        assert_eq!(executable_machine(&main)?, 0x8664);

        fs::write(&main, amd64_pe_header(0x2002))?;
        assert!(
            executable_machine(&main).is_err(),
            "a DLL cannot be launched as the updated client"
        );

        fs::write(&main, &executable[..90])?;
        assert!(
            executable_machine(&main).is_err(),
            "the PE optional header must be complete"
        );
        Ok(())
    }

    #[test]
    fn validates_archive_paths_and_rejects_special_entries() -> Result<()> {
        validate_archive_listing(
            "Path = HotPE_Client\nFolder = +\n\nPath = HotPE_Client\\HotPE_Client.exe\nSize = 64",
        )?;
        for listing in [
            "Path = ..\\HotPE_Client.exe",
            "Path = C:\\HotPE_Client.exe",
            "Path = HotPE_Client.exe\nHard Link = elsewhere.exe",
            "Path = HotPE_Client.exe\nAttributes = A_ lrwxrwxrwx",
            "Path = HotPE_Client.exe\nPath = HOTPE_CLIENT.EXE",
            "Path = /HotPE_Client.exe",
        ] {
            assert!(validate_archive_listing(listing).is_err(), "{listing}");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_linked_stage_root_and_a_linked_payload_entry() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let outside = directory.path().join("outside");
        let payload = directory.path().join("payload");
        fs::create_dir(&outside)?;
        std::os::unix::fs::symlink(&outside, &payload)?;
        assert!(inspect_payload_tree(&payload).is_err());
        fs::remove_file(&payload)?;
        fs::create_dir(&payload)?;
        std::os::unix::fs::symlink(&outside, payload.join("resources"))?;
        assert!(inspect_payload_tree(&payload).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn archive_preparation_snapshots_bytes_and_copies_the_previous_program() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir()?;
        let root = directory.path().join("app");
        let store = directory.path().join("staging");
        fs::create_dir(&root)?;
        fs::create_dir(&store)?;
        let source = root.join(PROGRAM);
        let executable = amd64_pe_header(0x0002);
        fs::write(&source, &executable)?;
        let archive = directory.path().join("incoming.7z");
        fs::write(&archive, archive_header())?;
        let fake = directory.path().join("fake-7z");
        fs::write(
            &fake,
            r#"#!/bin/sh
for arg in "$@"; do
    case "$arg" in
        -o*) out=${arg#-o} ;;
        *) last=$arg ;;
    esac
done
case "$last" in
    */staging/stage-*/package.7z) ;;
    *) exit 11 ;;
esac
case "$1" in
    l) printf 'Path = HotPE_Client\\HotPE_Client.exe\nSize = 200\n' ;;
    x)
        mkdir "$out/HotPE_Client" || exit 12
        cp "$(dirname "$0")/app/HotPE_Client" "$out/HotPE_Client/HotPE_Client.exe"
        ;;
    *) exit 13 ;;
esac
"#,
        )?;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o700))?;

        let prepared = prepare_archive(&root, &store, &fake, &archive)?;
        assert_eq!(fs::read(&prepared.updater)?, executable);
        assert_eq!(
            fs::read(prepared.stage.join("payload/HotPE_Client/HotPE_Client.exe"))?,
            executable
        );
        assert_eq!(fs::read(&source)?, executable);
        assert!(!prepared.stage.join("package.7z").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn retry_downloads_the_same_release_after_a_client_package_is_rejected() -> Result<()> {
        use std::{os::unix::fs::PermissionsExt, sync::atomic::AtomicBool};

        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?.join("app");
        let store = root.join(UPDATE_DIRECTORY);
        let version = root.join("resources/files/client/native/260101");
        let archive = version.join("HotPE_Client.7z");
        fs::create_dir_all(&store)?;
        fs::create_dir_all(&version)?;
        let rejected = b"a document saved as an update package";
        fs::write(&archive, rejected)?;
        let error = prepare_archive(&root, &store, &root.join("unused-7z"), &archive)
            .expect_err("invalid update package should be rejected");
        assert!(!archive.exists(), "{error:#}");
        let quarantined = fs::read_dir(&version)?
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".hotpe-rejected-update-")
            })
            .context("rejected package directory")?;
        assert_eq!(
            fs::read(quarantined.path().join("HotPE_Client.7z"))?,
            rejected
        );

        let fixed = archive_header();
        fs::write(directory.path().join("replacement.7z"), fixed)?;
        let aria2 = directory.path().join("fake-aria2");
        fs::write(
            &aria2,
            r#"#!/bin/sh
for arg in "$@"; do
    case "$arg" in
        --dir=*) dir=${arg#--dir=} ;;
        --out=*) out=${arg#--out=} ;;
    esac
done
cp "$(dirname "$0")/replacement.7z" "$dir/$out"
"#,
        )?;
        fs::set_permissions(&aria2, fs::Permissions::from_mode(0o700))?;
        let request = crate::online::DownloadRequest {
            urls: vec!["https://example.invalid/HotPE_Client.7z".into()],
            destination: archive.clone(),
            threads: 1,
            expected_size: Some(fixed.len() as u64),
            sha256: None,
        };
        assert_eq!(
            crate::online::download(&aria2, &request, &AtomicBool::new(false), |_| {})?,
            archive
        );
        assert_eq!(fs::read(&archive)?, fixed);
        Ok(())
    }

    #[test]
    fn does_not_quarantine_a_corrected_archive_with_matching_size_and_timestamp() -> Result<()> {
        use std::time::{Duration, UNIX_EPOCH};

        let directory = tempfile::tempdir()?;
        let cached = directory.path().join("HotPE_Client.7z");
        let snapshot = directory.path().join("package.7z");
        fs::write(&cached, b"corrected package")?;
        fs::write(&snapshot, b"incorrect package")?;
        let times = fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(30));
        for path in [&cached, &snapshot] {
            OpenOptions::new()
                .write(true)
                .open(path)?
                .set_times(times)?;
        }
        assert_eq!(fs::metadata(&cached)?.len(), fs::metadata(&snapshot)?.len());
        assert_eq!(
            fs::metadata(&cached)?.modified()?,
            fs::metadata(&snapshot)?.modified()?
        );
        assert!(quarantine_rejected_archive(&cached, &snapshot)?.is_none());
        assert_eq!(fs::read(&cached)?, b"corrected package");
        assert_eq!(fs::read_dir(directory.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn distinguishes_a_rejected_electron_payload_and_preserves_manual_archives() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("app");
        let store = root.join(UPDATE_DIRECTORY);
        let payload = directory.path().join(ARCHIVE_ROOT);
        fs::create_dir_all(payload.join("resources"))?;
        fs::write(
            payload.join("resources/app.asar"),
            b"legacy Electron resources",
        )?;
        fs::write(payload.join(ARCHIVE_PROGRAM), amd64_pe_header(0x0002))?;
        let error = payload_root(directory.path())
            .expect_err("legacy package cannot replace native client");
        assert!(error.downcast_ref::<RejectedUpdateArchive>().is_some());

        fs::create_dir_all(&store)?;
        let manual = directory.path().join("download.7z");
        let manually_downloaded = b"a manual archive outside the managed update cache";
        fs::write(&manual, manually_downloaded)?;
        let error = prepare_archive(&root, &store, &root.join("unused-7z"), &manual)
            .expect_err("non-7z file should be rejected");
        assert!(error.downcast_ref::<RejectedUpdateArchive>().is_some());
        assert_eq!(fs::read(&manual)?, manually_downloaded);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn does_not_quarantine_a_cache_alias_outside_the_client_root() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?.join("app");
        let outside = directory.path().join("other downloads");
        let cache = root.join("resources/files/client");
        fs::create_dir_all(outside.join("260101"))?;
        fs::create_dir_all(&cache)?;
        std::os::unix::fs::symlink(&outside, cache.join("native"))?;
        let archive = outside.join("260101/HotPE_Client.7z");
        fs::write(&archive, archive_header())?;
        assert!(!is_native_cache_archive(&root, &archive.canonicalize()?));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn preserves_cached_package_on_a_7zip_tool_error() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?.join("app");
        let store = root.join(UPDATE_DIRECTORY);
        let version = root.join("resources/files/client/native/260101");
        let archive = version.join("HotPE_Client.7z");
        fs::create_dir_all(&store)?;
        fs::create_dir_all(&version)?;
        fs::write(&archive, archive_header())?;
        let tool = directory.path().join("fake-7z");
        fs::write(&tool, "#!/bin/sh\necho tool failed >&2\nexit 2\n")?;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700))?;

        let error = prepare_archive(&root, &store, &tool, &archive)
            .expect_err("tool error should prevent preparation");
        assert!(error.downcast_ref::<RejectedUpdateArchive>().is_none());
        assert_eq!(fs::read(&archive)?, archive_header());
        assert_eq!(fs::read_dir(&version)?.count(), 1);
        assert_eq!(fs::read_dir(&store)?.count(), 0);
        Ok(())
    }

    #[test]
    fn restores_previous_program_even_if_failed_replacement_cannot_be_preserved() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?.join("root");
        let stage = root.join("resources/temp/stage-test");
        let payload = stage.join("payload");
        fs::create_dir_all(&payload)?;
        fs::write(root.join(PROGRAM), b"old program")?;
        fs::write(root.join("resources/config.json"), b"user settings")?;
        fs::write(payload.join(ARCHIVE_PROGRAM), b"new program")?;

        let error = deploy_payload(&root, &stage, &payload, || {
            // A concurrent process already filled the old staging location. That
            // must not prevent atomic restoration or count as a failed rollback.
            fs::write(payload.join(ARCHIVE_PROGRAM), b"concurrent staging file")?;
            bail!("startup failed");
        })
        .expect_err("startup failure should be reported");
        assert!(
            error.downcast_ref::<PreviousVersionRestored>().is_some(),
            "{error:#}"
        );
        assert_eq!(fs::read(root.join(PROGRAM))?, b"old program");
        assert_eq!(
            fs::read(root.join("resources/config.json"))?,
            b"user settings"
        );
        assert_eq!(
            fs::read(payload.join(ARCHIVE_PROGRAM))?,
            b"concurrent staging file"
        );
        Ok(())
    }

    #[test]
    fn restores_previous_tools_even_if_the_rejected_directory_cannot_return_to_stage() -> Result<()>
    {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?.join("root");
        let stage = root.join("resources/temp/stage-test");
        let payload = stage.join("payload");
        let staged_tools = payload.join("resources/tools");
        let installed_tools = root.join("resources/tools");
        fs::create_dir_all(&staged_tools)?;
        fs::create_dir_all(&installed_tools)?;
        fs::write(root.join(PROGRAM), b"old program")?;
        fs::write(root.join("resources/config.json"), b"user settings")?;
        fs::write(installed_tools.join("tool.exe"), b"old tool")?;
        fs::write(payload.join(ARCHIVE_PROGRAM), b"new program")?;
        fs::write(staged_tools.join("tool.exe"), b"new tool")?;

        let error = deploy_payload(&root, &stage, &payload, || {
            fs::create_dir(&staged_tools)?;
            fs::write(staged_tools.join("competing.txt"), b"another process")?;
            bail!("startup failed");
        })
        .expect_err("startup failure should be reported");
        assert!(
            error.downcast_ref::<PreviousVersionRestored>().is_some(),
            "{error:#}"
        );
        assert_eq!(fs::read(root.join(PROGRAM))?, b"old program");
        assert_eq!(
            fs::read(root.join("resources/config.json"))?,
            b"user settings"
        );
        assert_eq!(fs::read(installed_tools.join("tool.exe"))?, b"old tool");
        assert_eq!(
            fs::read(staged_tools.join("competing.txt"))?,
            b"another process"
        );
        let rejected = fs::read_dir(stage.join("backup"))?
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("rejected-"))
            .context("rejected tools recovery directory")?
            .path();
        assert_eq!(
            fs::read(rejected.join("replacement/tool.exe"))?,
            b"new tool"
        );
        Ok(())
    }

    #[test]
    fn deployment_keeps_settings_and_rolls_back_short_start_failure() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?.join("root");
        let stage = root.join("resources/temp/stage-test");
        let payload = stage.join("payload");
        fs::create_dir_all(payload.join("resources/tools"))?;
        fs::create_dir_all(root.join("resources/tools"))?;
        fs::create_dir_all(root.join("resources/files/pe"))?;
        fs::write(root.join(PROGRAM), b"old")?;
        fs::write(root.join("README.md"), b"old instructions")?;
        fs::write(root.join("resources/config.json"), b"user settings")?;
        fs::write(root.join("resources/files/pe/a.iso"), b"cached pe")?;
        fs::write(root.join("resources/tools/old.exe"), b"old tools")?;
        fs::write(payload.join(ARCHIVE_PROGRAM), b"new")?;
        fs::write(payload.join("README.md"), b"new instructions")?;
        fs::write(payload.join("resources/config.json"), b"packaged defaults")?;
        fs::write(payload.join("resources/tools/new.exe"), b"new tools")?;

        let fail = deploy_payload(&root, &stage, &payload, || bail!("startup failed"));
        assert!(fail.is_err());
        assert_eq!(fs::read(root.join(PROGRAM))?, b"old");
        assert_eq!(fs::read(root.join("README.md"))?, b"old instructions");
        assert_eq!(
            fs::read(root.join("resources/config.json"))?,
            b"user settings"
        );
        assert_eq!(
            fs::read(root.join("resources/files/pe/a.iso"))?,
            b"cached pe"
        );
        assert_eq!(
            fs::read(root.join("resources/tools/old.exe"))?,
            b"old tools"
        );
        assert_eq!(fs::read(payload.join(ARCHIVE_PROGRAM))?, b"new");
        assert_eq!(fs::read(payload.join("README.md"))?, b"new instructions");
        assert_eq!(
            fs::read(payload.join("resources/tools/new.exe"))?,
            b"new tools"
        );
        Ok(())
    }

    #[test]
    fn deployment_swaps_webview_loader_and_notices_with_their_tools() -> Result<()> {
        let docs_files: &[(&str, &[u8], &[u8])] = &[
            (
                "resources/tools/docs/WebView2Loader.dll",
                b"MZ previous Microsoft loader",
                b"MZ updated Microsoft loader",
            ),
            (
                "licenses/Microsoft-WebView2-LICENSE.txt",
                b"Previous SDK license",
                b"Updated SDK license",
            ),
            (
                "licenses/Microsoft-WebView2-NOTICE.txt",
                b"Previous SDK notice",
                b"Updated SDK notice",
            ),
        ];
        let user_files: &[(&str, &[u8])] = &[
            ("resources/config.json", b"user settings"),
            ("resources/files/pe/HotPE.iso", b"cached PE image"),
            ("resources/files/client/previous.7z", b"cached update"),
            ("resources/temp/hpm/module.hpm.part", b"partial module"),
            ("user-notes.txt", b"user files"),
        ];
        let write = |base: &Path, relative: &str, data: &[u8]| -> Result<()> {
            let file = base.join(relative);
            fs::create_dir_all(file.parent().context("test fixture parent")?)?;
            fs::write(file, data)?;
            Ok(())
        };

        for (had_loader, launch_succeeds) in [(false, true), (true, false)] {
            let directory = tempfile::tempdir()?;
            let root = directory.path().canonicalize()?.join("app");
            let stage = root.join("resources/temp/stage-test");
            let payload = stage.join("payload");
            write(&root, PROGRAM, b"previous client")?;
            write(&payload, ARCHIVE_PROGRAM, b"updated client")?;
            write(&root, "resources/tools/aria2c.exe", b"previous aria2")?;
            write(&payload, "resources/tools/aria2c.exe", b"updated aria2")?;
            for &(relative, bytes) in user_files {
                write(&root, relative, bytes)?;
                write(&payload, relative, b"packaged defaults")?;
            }
            for &(relative, old, new) in docs_files {
                if had_loader {
                    write(&root, relative, old)?;
                }
                write(&payload, relative, new)?;
            }

            let result = deploy_payload(&root, &stage, &payload, || {
                for &(relative, _, new) in docs_files {
                    assert_eq!(fs::read(root.join(relative))?, new, "{relative}");
                }
                assert_eq!(fs::read(root.join(PROGRAM))?, b"updated client");
                ensure!(launch_succeeds, "startup failed");
                Ok(())
            });

            if launch_succeeds {
                result?;
                for &(relative, _, new) in docs_files {
                    assert_eq!(fs::read(root.join(relative))?, new, "{relative}");
                }
                assert_eq!(
                    fs::read(stage.join("backup/tools/aria2c.exe"))?,
                    b"previous aria2"
                );
                assert_eq!(
                    fs::read(root.join("resources/tools/aria2c.exe"))?,
                    b"updated aria2"
                );
            } else {
                let error = result.expect_err("startup failure should be reported");
                assert!(error.downcast_ref::<PreviousVersionRestored>().is_some());
                for &(relative, old, new) in docs_files {
                    assert_eq!(fs::read(root.join(relative))?, old, "{relative}");
                    assert_eq!(fs::read(payload.join(relative))?, new, "{relative}");
                }
                assert_eq!(fs::read(root.join(PROGRAM))?, b"previous client");
                assert_eq!(
                    fs::read(root.join("resources/tools/aria2c.exe"))?,
                    b"previous aria2"
                );
            }
            for &(relative, bytes) in user_files {
                assert_eq!(fs::read(root.join(relative))?, bytes, "{relative}");
            }
        }
        Ok(())
    }
}
