use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempPath};

use super::{DownloadRequest, download::DownloadReservation};
use crate::local::validate_basename;

#[derive(Debug)]
pub struct LegacyHpmPartial {
    target: PathBuf,
    data: Option<Fingerprint>,
    control: Fingerprint,
}

#[derive(Debug, PartialEq, Eq)]
struct Fingerprint {
    size: u64,
    digest: [u8; 32],
}

/// Discard resumable bytes owned by a failed native HPM transfer.
/// A completed cache file can still be reused if publishing to the medium failed.
pub fn discard_hpm_partial(client_root: &Path, destination: &Path) -> Result<()> {
    let resources = client_root.join("resources");
    let temp = resources.join("temp");
    let cache = temp.join("hpm");
    let key = destination
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".hpm"))
        .context("模块暂存文件名无效")?;
    ensure!(
        destination.parent() == Some(cache.as_path())
            && key.len() == 64
            && key.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "模块文件不属于客户端暂存目录"
    );

    for folder in [&resources, &temp, &cache] {
        match fs::symlink_metadata(folder) {
            Ok(metadata) => ensure!(
                metadata.is_dir() && !is_link(&metadata),
                "模块暂存路径不是普通目录：{}",
                folder.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }

    let _reservation = DownloadReservation::acquire(destination)?;
    let partial = with_suffix(destination, ".part");
    let control = with_suffix(&partial, ".aria2");
    let control_exists = regular_file_exists(&control)?;
    let partial_exists = regular_file_exists(&partial)?;
    for (path, exists) in [(control, control_exists), (partial, partial_exists)] {
        if exists
            && let Err(error) = fs::remove_file(&path)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error).with_context(|| format!("清理 {} 失败", path.display()));
        }
    }
    Ok(())
}

/// Seed portable staging from an old data/aria2 pair while leaving that pair in place.
pub fn seed_legacy_hpm_partial(
    target: &Path,
    request: &DownloadRequest,
    cancelled: &AtomicBool,
) -> Result<Option<LegacyHpmPartial>> {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .context("模块文件名无效")?;
    validate_basename(name)?;
    ensure!(
        name.to_ascii_lowercase().ends_with(".hpm"),
        "模块文件格式无效"
    );
    let sidecar = with_suffix(target, ".aria2");
    match (regular_file_exists(target)?, regular_file_exists(&sidecar)?) {
        (false, false) => return Ok(None),
        (true, false) => bail!("此模块已安装"),
        (false, true) => {
            // A piece map without data cannot seed a transfer. Remember it so it
            // can be retired only when the replacement is ready to publish.
            let control = fingerprint(&sidecar, None, cancelled)?;
            ensure!(
                !regular_file_exists(target)?,
                "旧版模块部分文件已变更，请重新下载"
            );
            return Ok(Some(LegacyHpmPartial {
                target: target.to_owned(),
                data: None,
                control,
            }));
        }
        (true, true) => {}
    }

    let cache = request.destination.parent().context("下载暂存目录无效")?;
    let cache_name = request
        .destination
        .file_name()
        .and_then(|name| name.to_str())
        .context("下载暂存文件名无效")?;
    validate_basename(cache_name)?;
    ensure!(
        target.file_name() != request.destination.file_name()
            || target.parent() != request.destination.parent(),
        "模块暂存位置必须与目标位置不同"
    );
    fs::create_dir_all(cache)?;
    let _reservation = DownloadReservation::acquire(&request.destination)?;
    let partial = with_suffix(&request.destination, ".part");
    let partial_control = with_suffix(&partial, ".aria2");
    let legacy_cache_control = with_suffix(&request.destination, ".aria2");
    let fresh_cache = !regular_file_exists(&request.destination)?
        && !regular_file_exists(&partial)?
        && !regular_file_exists(&partial_control)?
        && !regular_file_exists(&legacy_cache_control)?;
    let expected_size = request.expected_size.filter(|size| *size != 0);
    let can_resume = |data_size, control_size| {
        control_size != 0 && expected_size.is_none_or(|size| data_size <= size)
    };
    // A pair that cannot seed the new download still needs a snapshot so that
    // only those exact legacy files are replaced when the new module is ready.
    let (data, control) = if fresh_cache
        && can_resume(
            fs::symlink_metadata(target)?.len(),
            fs::symlink_metadata(&sidecar)?.len(),
        ) {
        let mut staged_data = NamedTempFile::new_in(cache)?;
        let mut staged_control = NamedTempFile::new_in(cache)?;
        let data = fingerprint(target, Some(&mut staged_data), cancelled)?;
        let control = fingerprint(&sidecar, Some(&mut staged_control), cancelled)?;
        if can_resume(data.size, control.size) {
            verify_pair(target, &sidecar, &data, &control, cancelled)?;
            staged_data.as_file().sync_all()?;
            staged_control.as_file().sync_all()?;
            staged_control
                .persist_noclobber(&partial_control)
                .context("无法保存旧版模块下载进度")?;
            if let Err(error) = staged_data.persist_noclobber(&partial) {
                let _ = fs::remove_file(&partial_control);
                return Err(error).context("无法保存旧版模块部分数据");
            }
        }
        (data, control)
    } else {
        (
            fingerprint(target, None, cancelled)?,
            fingerprint(&sidecar, None, cancelled)?,
        )
    };

    Ok(Some(LegacyHpmPartial {
        target: target.to_owned(),
        data: Some(data),
        control,
    }))
}

/// Replace only the exact incomplete pair observed at the start of the transfer.
pub fn publish_legacy_hpm_partial(
    legacy: &LegacyHpmPartial,
    staged: NamedTempFile,
    mut verify_target: impl FnMut() -> Result<()>,
) -> Result<()> {
    let target = &legacy.target;
    let sidecar = with_suffix(target, ".aria2");
    let folder = target.parent().context("模块目标目录无效")?;
    ensure!(
        staged.path().parent() == Some(folder) && staged.as_file().metadata()?.len() > 0,
        "模块发布临时文件无效"
    );
    let not_cancelled = AtomicBool::new(false);
    verify_target()?;
    verify_legacy_snapshot(legacy, target, &sidecar, &not_cancelled)?;
    verify_target()?;

    let backup = tempfile::Builder::new()
        .prefix(".hotpe-module-recovery-")
        .tempdir_in(folder)?;
    let backup_data = backup.path().join("module");
    let backup_control = backup.path().join("control");

    if legacy.data.is_some() {
        fs::rename(target, &backup_data).context("无法暂存旧版模块部分数据")?;
    }
    let result = (|| {
        fs::rename(&sidecar, &backup_control).context("无法暂存旧版模块下载进度")?;
        verify_legacy_snapshot(legacy, &backup_data, &backup_control, &not_cancelled)?;
        verify_target()?;
        ensure!(
            !regular_file_exists(&sidecar)?,
            "旧版模块下载进度已在其他进程中改变"
        );
        staged
            .persist_noclobber(target)
            .context("保存模块失败，模块可能已被其他进程安装")?;
        Ok(())
    })();

    if let Err(error) = result {
        let restore = (|| -> Result<()> {
            if legacy.data.is_some() {
                restore_without_replacing(&backup_data, target)?;
            }
            if fs::symlink_metadata(&backup_control).is_ok() {
                // Reattaching an orphan marker to another process's completed
                // module would incorrectly hide that module from the inventory.
                ensure!(
                    legacy.data.is_some() || !regular_file_exists(target)?,
                    "已存在同名模块，旧进度文件暂不恢复"
                );
                restore_without_replacing(&backup_control, &sidecar)?;
            }
            Ok(())
        })();
        if let Err(restore_error) = restore {
            let folder = backup.keep();
            bail!(
                "模块保存失败：{error:#}；需要从 {} 恢复旧文件：{restore_error:#}",
                folder.display()
            );
        }
        return Err(error);
    }
    Ok(())
}

fn restore_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    let mut temporary = TempPath::try_from_path(source.to_path_buf())?;
    // A failed restore must leave the original in the recovery directory.
    temporary.disable_cleanup(true);
    temporary
        .persist_noclobber(destination)
        .map_err(|error| error.error.into())
}

fn verify_legacy_snapshot(
    legacy: &LegacyHpmPartial,
    data_path: &Path,
    control_path: &Path,
    cancelled: &AtomicBool,
) -> Result<()> {
    if let Some(data) = &legacy.data {
        return verify_pair(data_path, control_path, data, &legacy.control, cancelled);
    }
    ensure!(
        !regular_file_exists(data_path)?
            && fingerprint(control_path, None, cancelled)? == legacy.control,
        "旧版模块部分文件已变更，请重新下载"
    );
    Ok(())
}

fn verify_pair(
    target: &Path,
    control_path: &Path,
    data: &Fingerprint,
    control: &Fingerprint,
    cancelled: &AtomicBool,
) -> Result<()> {
    ensure!(
        fingerprint(target, None, cancelled)? == *data
            && fingerprint(control_path, None, cancelled)? == *control,
        "旧版模块部分文件已变更，请重新下载"
    );
    Ok(())
}

fn regular_file_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                is_plain_file(&metadata),
                "模块下载路径不是普通文件：{}",
                path.display()
            );
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn is_plain_file(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && !is_link(metadata)
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn fingerprint(
    path: &Path,
    mut copy: Option<&mut dyn Write>,
    cancelled: &AtomicBool,
) -> Result<Fingerprint> {
    ensure!(
        regular_file_exists(path)?,
        "模块部分文件已断开或删除：{}",
        path.display()
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        const O_NOFOLLOW: i32 = 0o400000;
        options.custom_flags(O_NOFOLLOW);
    }
    let mut file: File = options.open(path)?;
    let before = file.metadata()?;
    ensure!(is_plain_file(&before), "模块部分文件已改变");
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0;
    loop {
        ensure!(!cancelled.load(Ordering::Acquire), "下载已取消");
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        hash.update(&buffer[..count]);
        if let Some(copy) = &mut copy {
            copy.write_all(&buffer[..count])?;
        }
    }
    let after = file.metadata()?;
    ensure!(
        size == before.len()
            && size == after.len()
            && before.modified().ok() == after.modified().ok()
            && regular_file_exists(path)?,
        "模块部分文件在读取期间已改变"
    );
    Ok(Fingerprint {
        size,
        digest: hash.finalize().into(),
    })
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discarding_partial_cache_respects_an_active_download_reservation() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let cache = root.join("resources/temp/hpm");
        fs::create_dir_all(&cache)?;
        let destination = cache.join(format!("{}.hpm", "a".repeat(64)));
        let partial = with_suffix(&destination, ".part");
        let control = with_suffix(&partial, ".aria2");
        fs::write(&partial, b"incomplete module")?;
        fs::write(&control, b"resume state")?;

        let reservation = DownloadReservation::acquire(&destination)?;
        assert!(discard_hpm_partial(root, &destination).is_err());
        assert!(partial.is_file() && control.is_file());
        drop(reservation);

        discard_hpm_partial(root, &destination)?;
        assert!(!partial.exists() && !control.exists());
        Ok(())
    }

    struct Fixture {
        _temporary: tempfile::TempDir,
        target: PathBuf,
        download: DownloadRequest,
        cancelled: AtomicBool,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let temp = tempfile::tempdir()?;
            let folder = temp.path().join("device");
            fs::create_dir(&folder)?;
            let target = folder.join("示例.HPM");
            fs::write(&target, b"old partial")?;
            fs::write(with_suffix(&target, ".aria2"), b"older aria state")?;
            let download = DownloadRequest {
                urls: Vec::new(),
                destination: temp.path().join("portable cache/task.hpm"),
                threads: 16,
                expected_size: Some(64),
                sha256: None,
            };
            Ok(Self {
                _temporary: temp,
                target,
                download,
                cancelled: AtomicBool::new(false),
            })
        }

        fn seed(&self) -> Result<LegacyHpmPartial> {
            seed_legacy_hpm_partial(&self.target, &self.download, &self.cancelled)?
                .context("legacy partial expected")
        }

        fn staged(&self) -> Result<NamedTempFile> {
            let mut file = NamedTempFile::new_in(self.target.parent().unwrap())?;
            file.write_all(b"complete package")?;
            Ok(file)
        }
    }

    #[test]
    fn seeds_cache_without_touching_media_and_publishes_completed_module() -> Result<()> {
        let fixture = Fixture::new()?;
        let legacy = fixture.seed()?;
        assert_eq!(fs::read(&fixture.target)?, b"old partial");
        let old_sidecar = with_suffix(&fixture.target, ".aria2");
        assert_eq!(fs::read(&old_sidecar)?, b"older aria state");
        let staged = with_suffix(&fixture.download.destination, ".part");
        assert_eq!(fs::read(&staged)?, b"old partial");
        assert_eq!(
            fs::read(with_suffix(&staged, ".aria2"))?,
            b"older aria state"
        );
        publish_legacy_hpm_partial(&legacy, fixture.staged()?, || Ok(()))?;
        assert_eq!(fs::read(&fixture.target)?, b"complete package");
        assert!(!old_sidecar.exists());
        Ok(())
    }

    #[test]
    fn orphan_legacy_progress_does_not_block_a_clean_download() -> Result<()> {
        let fixture = Fixture::new()?;
        fs::remove_file(&fixture.target)?;
        let sidecar = with_suffix(&fixture.target, ".aria2");
        let legacy = fixture.seed()?;
        assert!(legacy.data.is_none());
        assert_eq!(fs::read(&sidecar)?, b"older aria state");
        assert!(!with_suffix(&fixture.download.destination, ".part").exists());
        publish_legacy_hpm_partial(&legacy, fixture.staged()?, || Ok(()))?;
        assert_eq!(fs::read(&fixture.target)?, b"complete package");
        assert!(!sidecar.exists());
        Ok(())
    }

    #[test]
    fn unusable_legacy_pairs_allow_a_clean_download_before_replacement() -> Result<()> {
        let complete = b"complete package";
        for (old_data, old_control) in [
            (b"partial".as_slice(), b"".as_slice()),
            (
                b"older and larger package's partial data".as_slice(),
                b"old aria2 state".as_slice(),
            ),
        ] {
            let mut fixture = Fixture::new()?;
            fixture.download.expected_size = Some(complete.len() as u64);
            let control = with_suffix(&fixture.target, ".aria2");
            fs::write(&fixture.target, old_data)?;
            fs::write(&control, old_control)?;

            let legacy = fixture.seed()?;
            let partial = with_suffix(&fixture.download.destination, ".part");
            assert!(!partial.exists() && !with_suffix(&partial, ".aria2").exists());
            assert_eq!(fs::read(&fixture.target)?, old_data);
            assert_eq!(fs::read(&control)?, old_control);

            publish_legacy_hpm_partial(&legacy, fixture.staged()?, || Ok(()))?;
            assert_eq!(fs::read(&fixture.target)?, complete);
            assert!(!control.exists());
        }
        Ok(())
    }

    #[test]
    fn orphan_progress_is_not_reattached_to_a_competing_completed_module() -> Result<()> {
        let fixture = Fixture::new()?;
        fs::remove_file(&fixture.target)?;
        let legacy = fixture.seed()?;
        let sidecar = with_suffix(&fixture.target, ".aria2");
        let mut checks = 0;
        let result = publish_legacy_hpm_partial(&legacy, fixture.staged()?, || {
            checks += 1;
            if checks == 3 {
                fs::write(&fixture.target, b"independently installed")?;
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&fixture.target)?, b"independently installed");
        assert!(!sidecar.exists());
        let folder = fs::read_dir(fixture.target.parent().unwrap())?
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".hotpe-module-recovery-")
            })
            .context("orphan progress recovery directory")?
            .path();
        assert_eq!(fs::read(folder.join("control"))?, b"older aria state");
        Ok(())
    }

    #[test]
    fn preserves_a_pair_changed_by_another_process() -> Result<()> {
        let fixture = Fixture::new()?;
        let legacy = fixture.seed()?;
        let control = with_suffix(&fixture.target, ".aria2");
        fs::write(&control, b"changed contents")?;
        assert!(publish_legacy_hpm_partial(&legacy, fixture.staged()?, || Ok(())).is_err());
        assert_eq!(fs::read(&fixture.target)?, b"old partial");
        assert_eq!(fs::read(&control)?, b"changed contents");
        Ok(())
    }

    #[test]
    fn restores_the_old_pair_on_validation_failure_after_quarantine() -> Result<()> {
        let fixture = Fixture::new()?;
        let legacy = fixture.seed()?;
        let mut checks = 0;
        let failed = publish_legacy_hpm_partial(&legacy, fixture.staged()?, || {
            checks += 1;
            ensure!(checks < 3, "device verification failed");
            Ok(())
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&fixture.target)?, b"old partial");
        assert!(with_suffix(&fixture.target, ".aria2").is_file());
        Ok(())
    }

    #[test]
    fn keeps_the_old_pair_together_when_another_process_installs_a_module() -> Result<()> {
        let fixture = Fixture::new()?;
        let legacy = fixture.seed()?;
        let mut checks = 0;
        let failed = publish_legacy_hpm_partial(&legacy, fixture.staged()?, || {
            checks += 1;
            if checks == 3 {
                fs::write(&fixture.target, b"independently installed")?;
            }
            Ok(())
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&fixture.target)?, b"independently installed");
        assert!(!with_suffix(&fixture.target, ".aria2").exists());
        let backup = fs::read_dir(fixture.target.parent().unwrap())?
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".hotpe-module-recovery-")
            })
            .context("old pair recovery directory")?
            .path();
        assert_eq!(fs::read(backup.join("module"))?, b"old partial");
        assert_eq!(fs::read(backup.join("control"))?, b"older aria state");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_follow_a_legacy_sidecar_symlink() -> Result<()> {
        let fixture = Fixture::new()?;
        let control = with_suffix(&fixture.target, ".aria2");
        fs::remove_file(&control)?;
        std::os::unix::fs::symlink(&fixture.target, &control)?;
        assert!(fixture.seed().is_err());
        assert_eq!(fs::read(&fixture.target)?, b"old partial");
        Ok(())
    }
}
