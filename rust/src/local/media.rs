use super::{
    LEGACY_MODULES, MODULES, SECTOR, decode_wide_text, directory_entries, encode_text, export_file,
    is_regular_file, parent_directory, read_optional, replace_file, safe_directory,
};
use anyhow::{Context, Result, ensure};
use std::{
    borrow::Cow,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedIso {
    pub path: PathBuf,
    pub file_name: String,
    pub release_id: u64,
    pub size: u64,
}

pub fn scan_iso_cache(cache: &Path) -> Result<Vec<CachedIso>> {
    let Some(entries) = directory_entries(cache)? else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        if !file_name.to_ascii_lowercase().ends_with(".iso") {
            continue;
        }
        let path = entry.path();
        if has_legacy_iso_sidecar(&path)? {
            continue;
        }
        // An unavailable image should not hide independent cached releases.
        let size = match validated_iso_size(&path) {
            Ok(Some(size)) => size,
            Ok(None) => continue,
            Err(error) if unavailable_iso(&error) => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("无法读取镜像 {}", path.display()));
            }
        };
        result.push(CachedIso {
            release_id: release_id_from_iso_name(&file_name),
            size,
            path,
            file_name,
        });
    }
    result.sort_by(|left, right| {
        right
            .release_id
            .cmp(&left.release_id)
            .then_with(|| right.file_name.cmp(&left.file_name))
    });
    Ok(result)
}

fn has_legacy_iso_sidecar(image: &Path) -> io::Result<bool> {
    // Native transfers write to a separate .part file before publishing the ISO.
    match image.with_added_extension("aria2").try_exists() {
        Err(error) if error.kind() == io::ErrorKind::InvalidFilename => Ok(false),
        result => result,
    }
}

fn unavailable_iso(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};

        if error.raw_os_error().is_some_and(|code| {
            matches!(code as u32, ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        }) {
            return true;
        }
    }
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::UnexpectedEof
    )
}

pub fn release_id_from_iso_name(name: &str) -> u64 {
    let versions = || name.split('.').filter_map(|part| part.parse::<u64>().ok());
    versions()
        .find(|id| *id > 250_000)
        .or_else(|| {
            // Older HotPE releases also use YYMMDD identifiers, including 24xxxx dates.
            versions().find(|id| {
                (100_000..=250_000).contains(id)
                    && (1..=12).contains(&((id / 100) % 100))
                    && (1..=31).contains(&(id % 100))
            })
        })
        .unwrap_or(0)
}

pub fn valid_iso_image(path: &Path) -> Result<bool> {
    Ok(validated_iso_size(path)
        .with_context(|| format!("无法读取镜像 {}", path.display()))?
        .is_some())
}

fn validated_iso_size(path: &Path) -> io::Result<Option<u64>> {
    let mut image = File::open(path)?;
    let length = image.metadata()?.len();
    let sectors = length / SECTOR as u64;
    if sectors < 17 || !length.is_multiple_of(SECTOR as u64) {
        return Ok(None);
    }

    let mut sector = [0; SECTOR];
    image.seek(SeekFrom::Start((SECTOR * 16) as u64))?;
    let mut saw_udf = false;
    for _ in 16..64_u64.min(sectors) {
        image.read_exact(&mut sector)?;
        if (sector[0] == 1 || sector[0] == 2) && &sector[1..7] == b"CD001\x01" {
            let volume_blocks =
                u32::from_le_bytes(sector[80..84].try_into().expect("ISO field width"));
            let volume_blocks_be =
                u32::from_be_bytes(sector[84..88].try_into().expect("ISO field width"));
            let block_size =
                u16::from_le_bytes(sector[128..130].try_into().expect("ISO field width"));
            if volume_blocks != 0
                && volume_blocks == volume_blocks_be
                && block_size != 0
                && u64::from(volume_blocks) * u64::from(block_size) <= length
            {
                return Ok(Some(length));
            }
        }
        if matches!(&sector[1..6], b"NSR02" | b"NSR03") {
            saw_udf = true;
        }
    }

    if saw_udf && sectors > 256 {
        // The UDF volume anchors include a backup at the end or 256 blocks before it.
        for position in [sectors - 1, sectors - 257] {
            image.seek(SeekFrom::Start(position * SECTOR as u64))?;
            image.read_exact(&mut sector)?;
            let location = u32::from_le_bytes(sector[12..16].try_into().expect("UDF field width"));
            if sector[..2] == [2, 0] && u64::from(location) == position {
                return Ok(Some(length));
            }
        }
    }
    Ok(None)
}

pub fn export_iso(source: &Path, destination: &Path) -> Result<()> {
    source.file_name().context("没有指定源 ISO 镜像")?;
    ensure!(
        !has_legacy_iso_sidecar(source)? && valid_iso_image(source)?,
        "源 ISO 镜像无效或尚未下载完成"
    );
    export_file(source, destination).context("无法保存 ISO 镜像")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeInstall {
    pub release_id: Option<u64>,
    pub method: Option<String>,
}

pub fn read_pe_install(root: &Path) -> Result<Option<PeInstall>> {
    let directory = root.join("HotPE");
    let path = directory.join("confi.ini");
    if !safe_directory(&directory)? || !is_regular_file(&path)? {
        return Ok(None);
    }
    // Either module directory is a valid legacy installation marker when it is on this volume.
    if !safe_directory(&root.join(MODULES))? && !safe_directory(&root.join(LEGACY_MODULES))? {
        return Ok(None);
    }
    let Some(source) = read_optional(&path)? else {
        return Ok(None);
    };
    let (_, bytes) = decode_wide_text(source)?;
    let fields = installation_fields(&bytes);
    // These markers also authorize updating or restoring a recognized USB, so a
    // directory name paired with an empty, unrelated or corrupt INI is insufficient.
    let Some(release_id) = fields
        .version
        .and_then(|(_, value)| parse_release_version(value))
    else {
        return Ok(None);
    };
    Ok(Some(PeInstall {
        release_id: Some(release_id),
        method: fields
            .method
            .map(|(_, value)| decode_ini_value(value).into_owned()),
    }))
}

fn parse_release_version(value: &[u8]) -> Option<u64> {
    let decoded = decode_ini_value(value);
    let value = decoded.trim_matches(is_ini_whitespace);
    if let Ok(id) = value.parse::<u64>() {
        return Some(id);
    }
    // Older clients interpreted INI values through Number(...), which also accepts
    // decimal-form integers. Keep those versions without rounding invalid IDs.
    let numeric = value.parse::<f64>().ok()?;
    (numeric.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&numeric))
        .then_some(numeric as u64)
}

pub fn write_pe_install(root: &Path, method: &str, release_id: u64) -> Result<()> {
    ensure!(matches!(method, "System" | "UDisk"), "未知 HotPE 安装方式");
    let path = root.join("HotPE").join("confi.ini");
    let (encoding, original) = decode_wide_text(read_optional(&path)?.unwrap_or_default())?;
    let fields = installation_fields(&original);
    let break_text = fields
        .information_ending
        .or(fields.file_ending)
        .unwrap_or(b"\r\n");

    let mut replacement: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    let mut additions = Vec::new();
    let release_id = release_id.to_string();
    for (field, key, value) in [
        (fields.method, "Installation_Method", method),
        (fields.version, "ReleaseVersion", release_id.as_str()),
    ] {
        if let Some((offset, old_value)) = field {
            replacement.push((offset, offset + old_value.len(), value.as_bytes().to_vec()));
        } else {
            additions.extend_from_slice(key.as_bytes());
            additions.push(b'=');
            additions.extend_from_slice(value.as_bytes());
            additions.extend_from_slice(break_text);
        }
    }
    if !additions.is_empty() {
        let offset = fields.information_end.unwrap_or(original.len());
        let mut insertion = Vec::new();
        if offset > 0 && !matches!(original[offset - 1], b'\r' | b'\n') {
            insertion.extend_from_slice(break_text);
        }
        if fields.information_end.is_none() {
            insertion.extend_from_slice(b"[information]");
            insertion.extend_from_slice(break_text);
        }
        insertion.extend_from_slice(&additions);
        replacement.push((offset, offset, insertion));
    }
    replacement.sort_by_key(|(start, end, _)| (*start, *end));
    let mut updated = Vec::with_capacity(original.len() + additions.len());
    let mut cursor = 0;
    for (start, end, bytes) in replacement {
        updated.extend_from_slice(&original[cursor..start]);
        updated.extend_from_slice(&bytes);
        cursor = end;
    }
    updated.extend_from_slice(&original[cursor..]);
    let updated = encode_text(encoding, updated)?;
    fs::create_dir_all(parent_directory(&path))?;
    replace_file(&path, |file| Ok(file.write_all(&updated)?))
}

#[derive(Default)]
struct InstallationFields<'a> {
    method: Option<(usize, &'a [u8])>,
    version: Option<(usize, &'a [u8])>,
    information_end: Option<usize>,
    information_ending: Option<&'a [u8]>,
    file_ending: Option<&'a [u8]>,
}

fn ini_lines(mut remaining: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let end = remaining
            .iter()
            .position(|byte| matches!(byte, b'\r' | b'\n'))
            .unwrap_or(remaining.len());
        let (line, suffix) = remaining.split_at(end);
        let width = match suffix {
            [b'\r', b'\n', ..] => 2,
            [] => 0,
            _ => 1,
        };
        let (ending, following) = suffix.split_at(width);
        remaining = following;
        Some((line, ending))
    })
}

fn installation_fields(bytes: &[u8]) -> InstallationFields<'_> {
    let mut fields = InstallationFields::default();
    let mut information = false;
    let mut offset = 0;
    for (raw_line, ending) in ini_lines(bytes) {
        let prefix = usize::from(offset == 0 && raw_line.starts_with(b"\xef\xbb\xbf")) * 3;
        let line = &raw_line[prefix..];
        let trimmed = line.trim_ascii();
        if let Some(section) = trimmed.strip_prefix(b"[") {
            information = section
                .iter()
                .position(|byte| *byte == b']')
                .is_some_and(|end| {
                    trim_ini_space(&section[..end]).eq_ignore_ascii_case(b"information")
                });
            if information {
                fields.information_ending = None;
            }
        } else if information && let Some(equals) = line.iter().position(|byte| *byte == b'=') {
            let key = trim_ini_space(&line[..equals]);
            let target = if key.eq_ignore_ascii_case(b"Installation_Method") {
                Some(&mut fields.method)
            } else if key.eq_ignore_ascii_case(b"ReleaseVersion") {
                Some(&mut fields.version)
            } else {
                None
            };
            if let Some(target) = target {
                let remainder = &line[equals + 1..];
                let without_space = trim_ini_start(remainder);
                let start = offset + prefix + equals + 1 + remainder.len() - without_space.len();
                *target = Some((start, ini_value_span(without_space)));
            }
        }
        offset += raw_line.len() + ending.len();
        if !ending.is_empty() {
            fields.file_ending = Some(ending);
        }
        if information {
            fields.information_end = Some(offset);
            if !ending.is_empty() {
                fields.information_ending = Some(ending);
            }
        }
    }
    fields
}

fn is_ini_whitespace(character: char) -> bool {
    // Legacy ini@6 used JavaScript trim, which includes BOM and excludes NEL.
    character == '\u{feff}' || (character != '\u{0085}' && character.is_whitespace())
}

fn trim_ini_space(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.trim_matches(is_ini_whitespace).as_bytes(),
        Err(_) => bytes.trim_ascii(),
    }
}

fn trim_ini_start(bytes: &[u8]) -> &[u8] {
    // Read leading Unicode spaces even when an untouched inline comment is not UTF-8.
    let prefix = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).expect("valid UTF-8 prefix")
        }
    };
    let start = prefix.len() - prefix.trim_start_matches(is_ini_whitespace).len();
    &bytes[start..]
}

fn ini_value_span(bytes: &[u8]) -> &[u8] {
    let after_quote = if let [quote @ (b'"' | b'\''), interior @ ..] = bytes {
        let mut escaped = false;
        interior
            .iter()
            .position(|byte| {
                let closes_quote = !escaped && byte == quote;
                escaped = !escaped && *byte == b'\\';
                closes_quote
            })
            .map_or(0, |end| end + 2)
    } else {
        0
    };
    let end = bytes[after_quote..]
        .iter()
        .position(|byte| matches!(byte, b';' | b'#'))
        .map_or(bytes.len(), |index| after_quote + index);
    trim_ini_space(&bytes[..end])
}

fn decode_ini_value(bytes: &[u8]) -> Cow<'_, str> {
    let quoted = match bytes {
        [b'"', .., b'"'] => bytes,
        [b'\'', interior @ .., b'\''] => interior,
        _ => return String::from_utf8_lossy(bytes),
    };
    serde_json::from_slice::<String>(quoted)
        .map(Cow::Owned)
        .unwrap_or_else(|_| String::from_utf8_lossy(quoted))
}

pub fn wallpaper_path(root: &Path) -> Option<PathBuf> {
    let path = root.join("HotPE").join("wallpaper.jpg");
    path.is_file().then_some(path)
}

pub fn save_wallpaper(root: &Path, source: &Path) -> Result<()> {
    export_wallpaper(source, &root.join("HotPE").join("wallpaper.jpg"))
}

pub fn export_wallpaper(source: &Path, destination: &Path) -> Result<()> {
    let mut marker = [0_u8; 3];
    File::open(source)?.read_exact(&mut marker)?;
    ensure!(marker == [0xff, 0xd8, 0xff], "只支持 JPG/JPEG 壁纸");
    export_file(source, destination).context("无法保存壁纸")
}
