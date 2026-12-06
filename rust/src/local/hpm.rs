use super::{
    LEGACY_MODULES, MODULES, directory_entries, has_download_sidecar, is_regular_file,
    parent_directory, safe_directory, stage_file,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufReader, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};

static MODULE_OPERATIONS: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalHpm {
    pub path: PathBuf,
    pub file_name: String,
    pub name: String,
    pub maker: String,
    pub version: String,
    pub description: String,
    pub size: u64,
    pub enabled: bool,
    pub legacy: bool,
}

pub fn list_hpm(root: &Path) -> Result<Vec<LocalHpm>> {
    let mut results = Vec::new();
    let mut names = HashSet::new();
    let mut current_modules = HashSet::new();
    for legacy in [false, true] {
        let directory = root.join(if legacy { LEGACY_MODULES } else { MODULES });
        let Some(entries) = module_directory_entries(&directory)? else {
            continue;
        };
        let mut entries = entries.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            if !entry.file_type()?.is_file() || !is_regular_file(&entry.path())? {
                continue;
            }
            let Ok(file_name) = entry.file_name().into_string() else {
                continue;
            };
            let Some(enabled) = hpm_enabled(&file_name) else {
                continue;
            };
            if validate_basename(&file_name).is_err()
                || has_download_sidecar(&directory, &file_name)?
            {
                continue;
            }
            let name_key = file_name.to_lowercase();
            let module_key = name_key.strip_suffix(".off").unwrap_or(&name_key);
            if legacy && current_modules.contains(module_key) {
                continue;
            }
            if !legacy {
                // Treat the old directory as a fallback for this module, regardless of its state.
                current_modules.insert(module_key.to_owned());
            }
            if names.insert(name_key) {
                results.push(module_metadata(
                    entry.path(),
                    file_name,
                    entry.metadata()?.len(),
                    enabled,
                    legacy,
                ));
            }
        }
    }
    results.sort_by(|left, right| {
        right
            .file_name
            .to_lowercase()
            .cmp(&left.file_name.to_lowercase())
    });
    Ok(results)
}

fn module_metadata(
    path: PathBuf,
    file_name: String,
    size: u64,
    enabled: bool,
    legacy: bool,
) -> LocalHpm {
    // Match the original manager's display fields without changing the file name.
    let parts: Vec<&str> = file_name.split('_').collect();
    let name = parts[0].to_owned();
    let (maker, version, description) = if let [_, maker, version, description] = parts.as_slice() {
        (
            (*maker).to_owned(),
            (*version).to_owned(),
            description.split('.').next().unwrap_or_default().to_owned(),
        )
    } else {
        ("获取失败".into(), "获取失败".into(), "获取失败".into())
    };
    LocalHpm {
        path,
        file_name,
        name,
        maker,
        version,
        description,
        size,
        enabled,
        legacy,
    }
}

fn hpm_enabled(name: &str) -> Option<bool> {
    let name = name.to_ascii_lowercase();
    if name.ends_with(".hpm.off") {
        Some(false)
    } else {
        name.ends_with(".hpm").then_some(true)
    }
}

fn opposite_state_name(file_name: &str, enabled: bool) -> String {
    if enabled {
        format!("{file_name}.off")
    } else {
        file_name[..file_name.len() - ".off".len()].to_owned()
    }
}

pub fn hpm_download_path(root: &Path, file_name: &str) -> Result<PathBuf> {
    validate_basename(file_name)?;
    ensure!(
        hpm_enabled(file_name) == Some(true),
        "模块下载文件必须使用 .HPM 扩展名"
    );
    let directory = root.join(MODULES);
    match fs::symlink_metadata(&directory) {
        Ok(_) => ensure!(safe_directory(&directory)?, "模块目录不可写或是链接"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("无法验证模块目录"),
    }
    Ok(directory.join(file_name))
}

pub fn ensure_hpm_download_path(root: &Path, file_name: &str) -> Result<PathBuf> {
    let target = hpm_download_path(root, file_name)?;
    let directory = parent_directory(&target);
    let disabled_name = format!("{file_name}.off");
    let old_directory = root.join(LEGACY_MODULES);
    if safe_directory(&old_directory)? {
        for name in [file_name, &disabled_name] {
            if let Some(existing) = find_basename(&old_directory, name)? {
                let basename = existing
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or(name);
                ensure!(
                    has_download_sidecar(&old_directory, basename)?,
                    "旧模块目录已存在同名模块 {file_name}"
                );
            }
        }
    }
    fs::create_dir(directory).or_else(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            Ok(())
        } else {
            Err(error)
        }
    })?;
    ensure!(safe_directory(directory)?, "模块目录不可写或是链接");
    ensure!(
        find_basename(directory, file_name)?.is_none()
            && find_basename(directory, &disabled_name)?.is_none(),
        "已存在同名模块 {file_name}"
    );
    ensure_no_module_sidecar(&target)?;
    Ok(target)
}

pub fn validate_basename(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && !name.ends_with(['.', ' ']),
        "无效的文件名"
    );
    ensure!(
        !name.chars().any(|ch| ch.is_control()
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')),
        "无效的文件名"
    );
    let prefix = name.split('.').next().unwrap_or_default().trim_end();
    let prefix = prefix.to_ascii_uppercase();
    let numbered_device = ["COM", "LPT"].iter().any(|device| {
        prefix.strip_prefix(device).is_some_and(|tail| {
            matches!(
                tail,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    ensure!(
        !numbered_device
            && !matches!(
                prefix.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
            ),
        "文件名为保留的 Windows 设备名"
    );
    Ok(())
}

fn module_directory_entries(directory: &Path) -> Result<Option<fs::ReadDir>> {
    if safe_directory(directory)? {
        directory_entries(directory)
    } else {
        Ok(None)
    }
}

fn find_module(root: &Path, file_name: &str, legacy: bool) -> Result<LocalHpm> {
    validate_basename(file_name)?;
    let name_key = file_name.to_lowercase();
    list_hpm(root)?
        .into_iter()
        .find(|module| module.legacy == legacy && module.file_name.to_lowercase() == name_key)
        .with_context(|| format!("原目录中找不到模块 {file_name}"))
}

pub fn set_hpm_enabled(root: &Path, file_name: &str, legacy: bool, enabled: bool) -> Result<()> {
    let _guard = MODULE_OPERATIONS
        .lock()
        .map_err(|_| anyhow::anyhow!("模块操作已中断"))?;
    let module = find_module(root, file_name, legacy)?;
    if module.enabled == enabled {
        return Ok(());
    }
    let new_name = opposite_state_name(&module.file_name, module.enabled);
    let directory = parent_directory(&module.path);
    ensure!(
        find_basename(directory, &new_name)?.is_none(),
        "已存在同名模块 {new_name}"
    );
    ensure_no_module_sidecar(&directory.join(&new_name))?;
    rename_module(&module.path, &new_name)
        .with_context(|| format!("无法改变模块状态 {}", module.file_name))?;
    Ok(())
}

#[cfg(windows)]
fn rename_module(source: &Path, new_name: &str) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    // Canonicalizing a Windows volume GUID path can return a mutable drive-letter alias.
    // Preserve that volume identity and resolve other directories for extended-length paths.
    let parent = parent_directory(source);
    let directory = if is_volume_guid_path(parent) {
        parent.to_path_buf()
    } else {
        fs::canonicalize(parent)?
    };
    let from = directory.join(source.file_name().context("模块文件名无效")?);
    let to = directory.join(new_name);
    let encode = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let from = encode(&from);
    let to = encode(&to);
    // Both encoded paths remain allocated and NUL-terminated for the duration of the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
fn is_volume_guid_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    path.is_absolute()
        && matches!(prefix.kind(), Prefix::Verbatim(stem) if stem.to_str().is_some_and(is_volume_guid_stem))
}

#[cfg(any(windows, test))]
fn is_volume_guid_stem(stem: &str) -> bool {
    let Some((kind, guid)) = stem.strip_suffix('}').and_then(|stem| stem.split_once('{')) else {
        return false;
    };
    kind.eq_ignore_ascii_case("Volume")
        && guid.len() == 36
        && guid.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

#[cfg(not(windows))]
fn rename_module(source: &Path, new_name: &str) -> Result<()> {
    let mut path = tempfile::TempPath::try_from_path(source)?;
    // The existing module belongs to the user even if the destination appears concurrently.
    path.disable_cleanup(true);
    path.persist_noclobber(parent_directory(source).join(new_name))?;
    Ok(())
}

pub fn delete_hpm(root: &Path, file_name: &str, legacy: bool) -> Result<()> {
    let _guard = MODULE_OPERATIONS
        .lock()
        .map_err(|_| anyhow::anyhow!("模块操作已中断"))?;
    let module = find_module(root, file_name, legacy)?;
    fs::remove_file(&module.path).with_context(|| format!("无法删除模块 {}", module.file_name))
}

fn find_basename(directory: &Path, name: &str) -> Result<Option<PathBuf>> {
    let name_key = name.to_lowercase();
    let Some(entries) = directory_entries(directory)? else {
        return Ok(None);
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|value| value.to_lowercase() == name_key)
        {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

fn ensure_no_module_sidecar(path: &Path) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("模块文件名无效")?;
    ensure!(
        !has_download_sidecar(parent_directory(path), name)?,
        "目标模块存在下载进度 {name}，已保留现有文件"
    );
    Ok(())
}

pub fn migrate_hpm(root: &Path) -> Result<usize> {
    let _guard = MODULE_OPERATIONS
        .lock()
        .map_err(|_| anyhow::anyhow!("模块操作已中断"))?;
    let source = root.join(LEGACY_MODULES);
    let Some(entries) = module_directory_entries(&source)? else {
        return Ok(0);
    };
    let destination = root.join(MODULES);
    fs::create_dir_all(&destination)?;
    ensure!(safe_directory(&destination)?, "模块目标目录不可写或是链接");
    let mut created = HashSet::new();
    let mut migrated = 0;
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(enabled) = hpm_enabled(&name) else {
            continue;
        };
        if !is_regular_file(&entry.path())? {
            continue;
        }
        if validate_basename(&name).is_err() || has_download_sidecar(&source, &name)? {
            continue;
        }
        let input = entry.path();
        let alternate = opposite_state_name(&name, enabled);
        let existing = match find_basename(&destination, &name)? {
            Some(path) => Some(path),
            // Only an existing choice in the current directory takes precedence.
            None if !created.contains(&alternate.to_lowercase()) => {
                find_basename(&destination, &alternate)?
            }
            None => None,
        };
        let needs_copy = existing.is_none();
        let output = existing.unwrap_or_else(|| destination.join(&name));
        ensure_no_module_sidecar(&output)?;
        if needs_copy {
            let staged = stage_file(&output, |file| {
                let mut original = File::open(&input)?;
                let modified = original.metadata()?.modified()?;
                io::copy(&mut original, file)?;
                file.set_times(fs::FileTimes::new().set_modified(modified))?;
                Ok(())
            })?;
            ensure!(files_match(&input, &staged)?, "模块复制校验失败 {name}");
            ensure_no_module_sidecar(&output)?;
            staged.persist_noclobber(&output)?;
            created.insert(name.to_lowercase());
        }
        ensure!(
            is_regular_file(&output)? && files_match(&input, &output)?,
            "新旧目录存在内容不同的同名模块 {name}，已保留源文件"
        );
        ensure_no_module_sidecar(&output)?;
        fs::remove_file(&input).with_context(|| format!("无法清理已迁移的模块 {name}"))?;
        migrated += 1;
    }
    match fs::remove_dir(&source) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
        Err(error) => return Err(error).context("无法清理旧模块目录"),
    }
    Ok(migrated)
}

fn files_match(left: &Path, right: &Path) -> Result<bool> {
    let left = File::open(left)?;
    let right = File::open(right)?;
    if left.metadata()?.len() != right.metadata()?.len() {
        return Ok(false);
    }
    let mut left = BufReader::new(left);
    let mut right = BufReader::new(right);
    let mut left_buffer = [0_u8; 8192];
    let mut right_buffer = [0_u8; 8192];
    loop {
        let amount = left.read(&mut left_buffer)?;
        if amount == 0 {
            return Ok(right.read(&mut right_buffer[..1])? == 0);
        }
        right.read_exact(&mut right_buffer[..amount])?;
        if left_buffer[..amount] != right_buffer[..amount] {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_volume_guid_stem;

    #[test]
    fn requires_a_well_formed_volume_guid_stem() {
        assert!(is_volume_guid_stem(
            "Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}"
        ));
        assert!(is_volume_guid_stem(
            "VOLUME{AABBBCCC-AAAA-BBBB-CCCC-0123456789AB}"
        ));
        for invalid in [
            "Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}x",
            "Volume{zaabbbcc-aaaa-bbbb-cccc-0123456789ab}",
            "Volume{aabbbcccaaaa-bbbb-cccc-0123456789ab}",
            "Device{aabbbccc-aaaa-bbbb-cccc-0123456789ab}",
        ] {
            assert!(!is_volume_guid_stem(invalid), "{invalid}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn recognizes_the_guid_namespace_and_excludes_drive_letter_or_unc_paths() {
        use super::{Path, is_volume_guid_path};

        assert!(is_volume_guid_path(Path::new(
            r"\\?\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\HotProgMods"
        )));
        for path in [
            r"\\?\C:\HotProgMods",
            r"\\?\UNC\server\share\HotProgMods",
            r"C:\Embedded\Volume{aabbbccc-aaaa-bbbb-cccc-0123456789ab}\HotProgMods",
            r"\\?\Volume{invalid}\HotProgMods",
        ] {
            assert!(!is_volume_guid_path(Path::new(path)), "{path}");
        }
    }
}
