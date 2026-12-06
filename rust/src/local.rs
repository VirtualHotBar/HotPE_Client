use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

mod hpm;
mod media;
#[cfg(test)]
mod tests;

pub use hpm::{
    LocalHpm, delete_hpm, ensure_hpm_download_path, hpm_download_path, list_hpm, migrate_hpm,
    set_hpm_enabled, validate_basename,
};
pub use media::{
    CachedIso, export_iso, export_wallpaper, read_pe_install, release_id_from_iso_name,
    save_wallpaper, scan_iso_cache, valid_iso_image, wallpaper_path, write_pe_install,
};

const MODULES: &str = "HotProgMods";
const LEGACY_MODULES: &str = "HotPEModule";
const SECTOR: usize = 2048;

#[derive(Clone, Debug)]
pub struct LocalPaths {
    pub root: PathBuf,
    pub tools: PathBuf,
    pub temp: PathBuf,
    pub pe_cache: PathBuf,
    pub client_cache: PathBuf,
    pub config: PathBuf,
}

impl LocalPaths {
    pub fn new(root: PathBuf) -> Self {
        let resources = root.join("resources");
        Self {
            root,
            tools: resources.join("tools"),
            temp: resources.join("temp"),
            pe_cache: resources.join("files").join("pe"),
            client_cache: resources.join("files").join("client"),
            config: resources.join("config.json"),
        }
    }

    pub fn ensure_directories(&self) -> Result<()> {
        for path in [&self.temp, &self.pe_cache, &self.client_cache] {
            fs::create_dir_all(path).with_context(|| format!("无法创建目录 {}", path.display()))?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub api_base: String,
    pub github_api_base: String,
    pub download_base: String,
    pub download_threads: u32,
    pub boot_wait_seconds: u32,
    pub theme_mode: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            api_base: "https://api.hotpe.top/".into(),
            github_api_base: "http://ghapi.hotpe.top/".into(),
            download_base: "http://p0.hotpe.top/".into(),
            download_threads: 16,
            boot_wait_seconds: 3,
            theme_mode: "auto".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeState {
    pub content: String,
    pub kind: String,
    pub show: bool,
}

impl Default for NoticeState {
    fn default() -> Self {
        Self {
            content: String::new(),
            kind: "info".into(),
            show: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    pub settings: Settings,
    pub notice: NoticeState,
    saved_settings: Settings,
    saved_notice: NoticeState,
    disk_snapshot: Option<ConfigFile>,
}

#[derive(Clone, Debug)]
struct ConfigFile {
    encoding: TextEncoding,
    value: Value,
}

#[derive(Debug, PartialEq, Eq)]
struct ConfigLink {
    directory: PathBuf,
    target: PathBuf,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let original = read_config(path)?;
        let mut settings = Settings::default();
        let mut notice = NoticeState::default();
        if let Some(config) = &original {
            let data = &config.value;
            for (pointer, setting) in [
                ("/api/api", &mut settings.api_base),
                ("/api/ghapi", &mut settings.github_api_base),
                ("/api/dl", &mut settings.download_base),
            ] {
                if let Some(value) = data
                    .pointer(pointer)
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                {
                    *setting = value.to_owned();
                }
            }
            if let Some(value) = setting_number(data, "/download/thread", 1..=128) {
                settings.download_threads = value;
            }
            if let Some(value) = setting_number(data, "/setting/pe/bootWaitTime", 3..=600) {
                settings.boot_wait_seconds = value;
            }
            if let Some(value @ ("auto" | "light" | "dark")) = data
                .pointer("/setting/client/themeMode")
                .and_then(Value::as_str)
            {
                settings.theme_mode = value.to_owned();
            }
            if let Some(value) = data.pointer("/notice/content").and_then(Value::as_str) {
                notice.content = value.to_owned();
            }
            if let Some(value) = data.pointer("/notice/type").and_then(Value::as_str) {
                notice.kind = value.to_owned();
            }
            if let Some(value) = data.pointer("/notice/show").and_then(Value::as_bool) {
                notice.show = value;
            }
        }
        Ok(Self {
            saved_settings: settings.clone(),
            saved_notice: notice.clone(),
            settings,
            notice,
            disk_snapshot: original,
        })
    }

    pub fn save(&mut self, path: &Path) -> Result<()> {
        let settings = &self.settings;
        ensure!(
            (1..=128).contains(&settings.download_threads),
            "下载线程数超出范围"
        );
        ensure!(
            (3..=600).contains(&settings.boot_wait_seconds),
            "启动等待秒数超出范围"
        );
        ensure!(
            matches!(settings.theme_mode.as_str(), "auto" | "light" | "dark"),
            "未知主题"
        );
        // Merge and publish at the resolved target so an atomic save keeps the alias.
        let link = config_link(path)?;
        let destination = link.as_ref().map_or(path, |link| link.target.as_path());
        let bytes = read_optional(destination)?;
        let original_bytes = if link.is_some() { bytes.clone() } else { None };
        let existing = bytes
            .map(|bytes| parse_config(destination, bytes))
            .transpose()?;
        let write_all = existing.is_none();
        let mut config = existing
            .or_else(|| self.disk_snapshot.clone())
            .unwrap_or_else(|| ConfigFile {
                encoding: TextEncoding::Bytes,
                value: json!({}),
            });
        // The on-disk file can be edited while the settings window is open.
        let current = config_fields(settings, &self.notice);
        let saved = config_fields(&self.saved_settings, &self.saved_notice);
        let mut changed = false;
        for ((keys, value_to_store), (_, saved_value)) in current.into_iter().zip(saved) {
            if !write_all && value_to_store == saved_value {
                continue;
            }
            let mut cursor = &mut config.value;
            for key in keys {
                if !cursor.is_object() {
                    *cursor = json!({});
                }
                cursor = &mut cursor[*key];
            }
            *cursor = value_to_store;
            changed = true;
        }
        if changed {
            if let Some(link) = &link {
                ensure!(
                    link.target.starts_with(&link.directory),
                    "配置文件链接指向资源目录之外，已保留原文件"
                );
            } else {
                fs::create_dir_all(parent_directory(destination))?;
            }
            let mut serialized = serde_json::to_vec_pretty(&config.value)?;
            serialized.push(b'\n');
            let serialized = encode_text(config.encoding, serialized)?;
            check_config_save_target(path, link.as_ref(), original_bytes.as_deref())?;
            let staged = stage_file(destination, |file| Ok(file.write_all(&serialized)?))?;
            check_config_save_target(path, link.as_ref(), original_bytes.as_deref())?;
            staged
                .persist(destination)
                .with_context(|| format!("无法保存配置 {}", path.display()))?;
            self.saved_settings = self.settings.clone();
            self.saved_notice = self.notice.clone();
        }
        self.disk_snapshot = Some(config);
        Ok(())
    }
}

fn config_link(path: &Path) -> Result<Option<ConfigLink>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(Some(ConfigLink {
            directory: fs::canonicalize(parent_directory(path))?,
            target: fs::canonicalize(path).context("无法解析配置文件链接")?,
        })),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("无法验证配置文件 {}", path.display())),
    }
}

fn check_config_save_target(
    path: &Path,
    link: Option<&ConfigLink>,
    original: Option<&[u8]>,
) -> Result<()> {
    ensure!(config_link(path)?.as_ref() == link, "配置文件链接已变更");
    if let Some(link) = link {
        ensure!(
            is_regular_file(&link.target)? && read_optional(&link.target)?.as_deref() == original,
            "链接的配置文件在保存期间已变更"
        );
    }
    Ok(())
}

fn config_fields(
    settings: &Settings,
    notice: &NoticeState,
) -> [(&'static [&'static str], Value); 9] {
    [
        (&["api", "api"], json!(settings.api_base)),
        (&["api", "ghapi"], json!(settings.github_api_base)),
        (&["api", "dl"], json!(settings.download_base)),
        (&["download", "thread"], json!(settings.download_threads)),
        (
            &["setting", "pe", "bootWaitTime"],
            json!(settings.boot_wait_seconds),
        ),
        (
            &["setting", "client", "themeMode"],
            json!(settings.theme_mode),
        ),
        (&["notice", "content"], json!(notice.content)),
        (&["notice", "type"], json!(notice.kind)),
        (&["notice", "show"], json!(notice.show)),
    ]
}

fn setting_number(
    data: &Value,
    pointer: &str,
    range: std::ops::RangeInclusive<u32>,
) -> Option<u32> {
    let value = data.pointer(pointer)?;
    let number = value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())?;
    (number.fract() == 0.0
        && (f64::from(*range.start())..=f64::from(*range.end())).contains(&number))
    .then_some(number as u32)
}

fn read_config(path: &Path) -> Result<Option<ConfigFile>> {
    read_optional(path)?
        .map(|bytes| parse_config(path, bytes))
        .transpose()
}

fn parse_config(path: &Path, mut bytes: Vec<u8>) -> Result<ConfigFile> {
    let (encoding, bytes) = if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
        (TextEncoding::Utf8Bom, bytes)
    } else {
        decode_wide_text(bytes).with_context(|| format!("无法读取配置编码 {}", path.display()))?
    };
    let value: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("无法解析旧版配置 {}", path.display()))?;
    ensure!(value.is_object(), "配置文件必须是 JSON 对象");
    Ok(ConfigFile { encoding, value })
}

#[derive(Clone, Copy, Debug)]
enum TextEncoding {
    Bytes,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

fn decode_wide_text(bytes: Vec<u8>) -> Result<(TextEncoding, Vec<u8>)> {
    let encoding = if bytes.starts_with(b"\xff\xfe") {
        TextEncoding::Utf16Le
    } else if bytes.starts_with(b"\xfe\xff") {
        TextEncoding::Utf16Be
    } else {
        return Ok((TextEncoding::Bytes, bytes));
    };
    let (pairs, tail) = bytes[2..].as_chunks::<2>();
    ensure!(tail.is_empty(), "UTF-16 数据不完整");
    let units = pairs
        .iter()
        .map(|pair| match encoding {
            TextEncoding::Utf16Le => u16::from_le_bytes(*pair),
            _ => u16::from_be_bytes(*pair),
        })
        .collect::<Vec<_>>();
    Ok((encoding, String::from_utf16(&units)?.into_bytes()))
}

fn encode_text(encoding: TextEncoding, mut bytes: Vec<u8>) -> Result<Vec<u8>> {
    let mut encoded = match encoding {
        TextEncoding::Bytes => return Ok(bytes),
        TextEncoding::Utf8Bom => {
            bytes.splice(..0, [0xef, 0xbb, 0xbf]);
            return Ok(bytes);
        }
        TextEncoding::Utf16Le => vec![0xff, 0xfe],
        TextEncoding::Utf16Be => vec![0xfe, 0xff],
    };
    for unit in String::from_utf8(bytes)?.encode_utf16() {
        encoded.extend(match encoding {
            TextEncoding::Utf16Le => unit.to_le_bytes(),
            _ => unit.to_be_bytes(),
        });
    }
    Ok(encoded)
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("无法读取 {}", path.display())),
    }
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn stage_file(
    destination: &Path,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<tempfile::TempPath> {
    let directory = parent_directory(destination);
    let mut file = tempfile::Builder::new()
        .prefix(".hotpe-")
        .suffix(".part")
        .tempfile_in(directory)
        .with_context(|| format!("无法创建临时文件 {}", directory.display()))?;
    write(file.as_file_mut())?;
    file.as_file().sync_all()?;
    Ok(file.into_temp_path())
}

fn replace_file(destination: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    stage_file(destination, write)?
        .persist(destination)
        .with_context(|| format!("无法替换 {}", destination.display()))
}

fn has_download_sidecar(directory: &Path, name: &str) -> Result<bool> {
    for suffix in [".aria2", ".part"] {
        let candidate = directory.join(format!("{name}{suffix}"));
        match candidate.try_exists() {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            // The original file can occupy the full basename length. Appending a
            // download suffix then names an impossible file, not a partial download.
            Err(error) if error.kind() == io::ErrorKind::InvalidFilename => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

fn export_file(source: &Path, destination: &Path) -> Result<()> {
    ensure!(is_regular_file(source)?, "源文件不存在或不是普通文件");
    if destination.try_exists()? && fs::canonicalize(source)? == fs::canonicalize(destination)? {
        return Ok(());
    }
    let mut original = File::open(source)?;
    let expected = original.metadata()?.len();
    replace_file(destination, |target| {
        let copied = io::copy(&mut original, target)?;
        ensure!(copied == expected, "复制时源文件大小发生变化");
        Ok(())
    })
}

fn directory_entries(directory: &Path) -> Result<Option<fs::ReadDir>> {
    match fs::read_dir(directory) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("无法读取目录 {}", directory.display())),
    }
}

fn safe_directory(path: &Path) -> Result<bool> {
    no_redirect(path, |metadata| metadata.is_dir())
}

fn is_regular_file(path: &Path) -> Result<bool> {
    no_redirect(path, |metadata| metadata.is_file())
}

fn no_redirect(path: &Path, expected_type: impl FnOnce(&fs::Metadata) -> bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 {
                    return Ok(false);
                }
            }
            Ok(!metadata.file_type().is_symlink() && expected_type(&metadata))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("无法读取文件类型 {}", path.display())),
    }
}
