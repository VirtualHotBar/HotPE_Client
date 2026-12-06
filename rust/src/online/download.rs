use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    StatusCode, Url,
    blocking::{Client, Response},
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, RANGE},
    redirect,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{update::is_native_cache_archive, web_url};
use crate::local::{valid_iso_image, validate_basename};

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub urls: Vec<String>,
    pub destination: PathBuf,
    pub threads: u16,
    pub expected_size: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadProgress {
    pub percentage: u8,
    pub downloaded: String,
    pub total: String,
    pub speed: String,
    pub eta: String,
    pub message: String,
}

static ACTIVE_DOWNLOADS: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

pub(super) struct DownloadReservation(PathBuf);

impl DownloadReservation {
    pub(super) fn acquire(file: &Path) -> Result<Self> {
        let directory = file.parent().context("目标路径没有父目录")?;
        let basename = file
            .file_name()
            .and_then(|name| name.to_str())
            .context("目标文件名无效")?;
        let canonical = fs::canonicalize(directory)?;
        let key = if cfg!(windows) {
            canonical.join(basename.to_lowercase())
        } else {
            canonical.join(basename)
        };
        let mut active = ACTIVE_DOWNLOADS
            .lock()
            .map_err(|_| anyhow::anyhow!("下载队列不可用"))?;
        ensure!(
            active.get_or_insert_with(HashSet::new).insert(key.clone()),
            "这个文件已在下载"
        );
        Ok(Self(key))
    }
}

impl Drop for DownloadReservation {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE_DOWNLOADS.lock()
            && let Some(active) = active.as_mut()
        {
            active.remove(&self.0);
        }
    }
}

pub fn download(
    aria2: &Path,
    request: &DownloadRequest,
    cancelled: &AtomicBool,
    on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf> {
    download_aria2(
        aria2,
        request,
        cancelled,
        CancelledPartial::Discard,
        None,
        on_progress,
    )
}

pub fn download_hpm(
    aria2: &Path,
    request: &DownloadRequest,
    cancelled: &AtomicBool,
    on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf> {
    // The controller decides whether a stopped module task keeps its resume files.
    download_aria2(
        aria2,
        request,
        cancelled,
        CancelledPartial::Retain,
        None,
        on_progress,
    )
}

enum CancelledPartial {
    Discard,
    Retain,
}

fn download_aria2(
    aria2: &Path,
    request: &DownloadRequest,
    cancelled: &AtomicBool,
    cancelled_partial: CancelledPartial,
    client_root: Option<&Path>,
    on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf> {
    download_with(
        request,
        cancelled,
        cancelled_partial,
        client_root,
        on_progress,
        |partial, url, progress| {
            let aria2 = fs::canonicalize(aria2).context("找不到 aria2 下载工具")?;
            let parent = fs::canonicalize(partial.parent().context("目标路径没有父目录")?)?;
            let partial_name = partial.file_name().context("临时文件名无效")?;
            let control = append_suffix(partial, ".aria2");
            if ensure_regular_if_present(&control)? && !ensure_regular_if_present(partial)? {
                // A transfer whose data disappeared must not retain its completed pieces.
                remove_if_present(&control)?;
            } else if !control.is_file() && ensure_regular_if_present(partial)? {
                // Segmented partial files can contain holes without their aria2 bitfield.
                remove_if_present(partial)?;
            }
            remove_if_present(&http_resume_path(partial))?;
            if let Some(source) = pe_aria2_source_path(&request.destination, partial) {
                bind_pe_aria2_source(
                    partial,
                    &control,
                    &source,
                    url,
                    request.sha256.as_deref().is_none_or(str::is_empty),
                )?;
            }
            let (status, message) = run_aria2(
                &aria2,
                &parent,
                partial_name,
                url.as_str(),
                request.threads,
                cancelled,
                progress,
            )?;
            ensure!(status.success(), "{status}: {message}");
            Ok(())
        },
    )
}

/// Keep every redirect on HTTPS for executable updates that lack a release hash.
pub fn download_client(
    aria2: &Path,
    root: &Path,
    request: &DownloadRequest,
    cancelled: &AtomicBool,
    on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf> {
    ensure!(
        request
            .urls
            .iter()
            .filter_map(|url| web_url(url).ok())
            .any(|url| is_secure_url(&url)),
        "客户端下载仅支持 HTTPS"
    );
    if request
        .sha256
        .as_deref()
        .is_some_and(|hash| !hash.is_empty())
    {
        return download_aria2(
            aria2,
            request,
            cancelled,
            CancelledPartial::Discard,
            Some(root),
            on_progress,
        );
    }
    let client = Client::builder()
        .no_gzip()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .redirect(redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 || !is_secure_url(attempt.url()) {
                attempt.error("客户端更新重定向需要通过 HTTPS")
            } else {
                attempt.follow()
            }
        }))
        .build()?;
    download_with(
        request,
        cancelled,
        CancelledPartial::Discard,
        Some(root),
        on_progress,
        |partial, url, progress| {
            ensure!(is_secure_url(url), "客户端下载仅支持 HTTPS");
            let sidecar = append_suffix(partial, ".aria2");
            if sidecar.is_file() {
                // Segmented aria2 downloads may have holes before the apparent file end.
                remove_if_present(partial)?;
                remove_if_present(&sidecar)?;
            }
            transfer_https(&client, url, partial, cancelled, progress)
        },
    )
}

fn download_with<P: FnMut(DownloadProgress)>(
    request: &DownloadRequest,
    cancelled: &AtomicBool,
    cancelled_partial: CancelledPartial,
    client_root: Option<&Path>,
    mut on_progress: P,
    mut transfer: impl FnMut(&Path, &Url, &mut P) -> Result<()>,
) -> Result<PathBuf> {
    ensure!(!cancelled.load(Ordering::Relaxed), "下载已取消");
    let path = &request.destination;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("目标文件名无效")?;
    validate_basename(name)?;
    let parent = path.parent().context("目标路径没有父目录")?;
    let mut urls = Vec::new();
    let mut log = Vec::new();
    for (index, url) in request.urls.iter().enumerate() {
        let url = url.trim();
        if url.is_empty() {
            continue;
        }
        match web_url(url) {
            Ok(url) if client_root.is_some() && !is_secure_url(&url) => {
                log.push(format!("下载地址 {}：客户端下载仅支持 HTTPS", index + 1));
            }
            Ok(url) => urls.push(url),
            Err(error) => log.push(format!("下载地址 {}：{error:#}", index + 1)),
        }
    }
    if urls.is_empty() {
        if log.is_empty() {
            bail!("没有可用的下载地址");
        }
        bail!("没有可用的下载地址：{}", log.join("；"));
    }
    let hash = request.sha256.as_deref().filter(|hash| !hash.is_empty());
    if let Some(hash) = hash {
        ensure!(
            hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "下载校验信息不是有效的 SHA-256"
        );
    }

    fs::create_dir_all(parent)?;
    let _reservation = DownloadReservation::acquire(path)?;
    let partial = append_suffix(path, ".part");
    let partial_control = append_suffix(&partial, ".aria2");
    let partial_http_control = http_resume_path(&partial);
    let partial_aria2_source = pe_aria2_source_path(path, &partial);
    let legacy_control = append_suffix(path, ".aria2");
    for file in [
        path,
        &partial,
        &partial_control,
        &partial_http_control,
        &legacy_control,
    ] {
        ensure_regular_if_present(file)?;
    }
    if let Some(source) = &partial_aria2_source
        && (!partial.is_file() || !partial_control.is_file())
        && ensure_regular_if_present(source)?
    {
        // An orphaned binding does not belong to a legacy file we move in next.
        remove_if_present(source)?;
    }
    resume_legacy_partial(path, &legacy_control, &partial, &partial_control)?;

    if path.is_file() {
        let rejected = match verify_payload(path, name, request.expected_size, hash, cancelled) {
            Ok(()) => None,
            Err(error) => {
                let Some(root) = client_root.filter(|_| {
                    error.is::<CachedPayloadRejected>() && !cancelled.load(Ordering::Relaxed)
                }) else {
                    return Err(error).context("已有同名文件无法验证");
                };
                if !is_native_cache_archive(&root.canonicalize()?, &path.canonicalize()?) {
                    return Err(error).context("已有同名文件无法验证");
                }
                quarantine_invalid_cache(path, name, request.expected_size, hash, cancelled)?
            }
        };
        if let Some(rejected) = rejected {
            log.push(format!("已保留无效的客户端缓存：{}", rejected.display()));
        } else {
            on_progress(DownloadProgress {
                percentage: 100,
                ..Default::default()
            });
            return Ok(path.clone());
        }
    }

    let primary = urls[0].clone();
    let partial_name = partial.file_name().context("下载暂存文件名无效")?;
    for url in urls {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        // Without a digest, an alternate server may have a different same-size
        // artifact. Keep its data and piece map separate from the resumable primary.
        let alternate = if hash.is_none() && url != primary {
            Some(
                tempfile::Builder::new()
                    .prefix(".hotpe-mirror-")
                    .tempdir_in(parent)
                    .context("无法创建备用下载暂存目录")?,
            )
        } else {
            None
        };
        let candidate = alternate.as_ref().map_or_else(
            || partial.clone(),
            |directory| directory.path().join(partial_name),
        );
        let candidate_control = append_suffix(&candidate, ".aria2");
        let status = transfer(&candidate, &url, &mut on_progress);
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        match status {
            Ok(()) => {
                if let Err(error) =
                    verify_payload(&candidate, name, request.expected_size, hash, cancelled)
                {
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    remove_if_present(&candidate)?;
                    remove_if_present(&candidate_control)?;
                    remove_if_present(&http_resume_path(&candidate))?;
                    if let Some(source) = pe_aria2_source_path(path, &candidate) {
                        remove_if_present(&source)?;
                    }
                    log.push(format!("{error:#}"));
                    continue;
                }
                publish_completed_download(&candidate, path)?;
                // The finalized file is usable even if a stale partial is still open.
                let _ = remove_if_present(&partial_control);
                let _ = remove_if_present(&partial_http_control);
                if let Some(source) = &partial_aria2_source {
                    let _ = remove_if_present(source);
                }
                if alternate.is_some() {
                    let _ = remove_if_present(&partial);
                }
                on_progress(DownloadProgress {
                    percentage: 100,
                    ..Default::default()
                });
                return Ok(path.clone());
            }
            Err(error) => log.push(format!("{error:#}")),
        }
    }

    if cancelled.load(Ordering::Relaxed) {
        if matches!(cancelled_partial, CancelledPartial::Discard) {
            remove_if_present(&partial)?;
            remove_if_present(&partial_control)?;
            remove_if_present(&partial_http_control)?;
            if let Some(source) = &partial_aria2_source {
                remove_if_present(source)?;
            }
        }
        bail!("下载已取消");
    }
    bail!("下载失败：{}", log.join("；"));
}

fn is_secure_url(url: &Url) -> bool {
    url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
}

#[derive(Deserialize, Serialize)]
struct HttpResume {
    source: String,
    effective_url: String,
    etag: String,
}

fn http_resume_path(partial: &Path) -> PathBuf {
    append_suffix(partial, ".http-resume")
}

fn pe_aria2_source_path(destination: &Path, partial: &Path) -> Option<PathBuf> {
    destination
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("iso"))
        .then(|| append_suffix(partial, ".aria2-source"))
}

fn bind_pe_aria2_source(
    partial: &Path,
    control: &Path,
    binding: &Path,
    url: &Url,
    bind_untracked: bool,
) -> Result<()> {
    let bound = ensure_regular_if_present(binding)?;
    if !bound && !bind_untracked {
        return Ok(());
    }
    let source = url_identity(url);
    if bound {
        let mut previous = Vec::new();
        File::open(binding)?
            .take(source.len() as u64 + 1)
            .read_to_end(&mut previous)?;
        if previous == source.as_bytes() {
            return Ok(());
        }
        // A known pair can describe bytes from a different same-size image.
        remove_if_present(partial)?;
        remove_if_present(control)?;
    }

    // An unbound legacy pair may resume. Record the source before aria2 can add bytes.
    let parent = binding.parent().context("下载暂存文件没有父目录")?;
    let mut metadata = tempfile::NamedTempFile::new_in(parent)?;
    metadata.write_all(source.as_bytes())?;
    metadata.as_file().sync_all()?;
    metadata.persist(binding)?;
    Ok(())
}

fn url_identity(url: &Url) -> String {
    // Download URLs may contain signed query parameters.
    format!("{:x}", Sha256::digest(url.as_str().as_bytes()))
}

fn is_strong_etag(value: &str) -> bool {
    value.len() <= 1024
        && value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .is_some_and(|tag| {
                tag.bytes()
                    .all(|byte| byte == 0x21 || (0x23..=0x7e).contains(&byte))
            })
}

fn strong_etag(response: &Response) -> Option<&str> {
    let mut tags = response.headers().get_all(ETAG).iter();
    let tag = tags.next()?.to_str().ok()?;
    (tags.next().is_none() && is_strong_etag(tag)).then_some(tag)
}

fn transfer_https(
    client: &Client,
    url: &Url,
    partial: &Path,
    cancelled: &AtomicBool,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<()> {
    let length = if ensure_regular_if_present(partial)? {
        fs::metadata(partial)?.len()
    } else {
        0
    };
    let control = http_resume_path(partial);
    let source = url_identity(url);
    let saved = if ensure_regular_if_present(&control)? && length != 0 {
        serde_json::from_reader::<_, HttpResume>(File::open(&control)?.take(4096))
            .ok()
            .filter(|state| state.source == source && is_strong_etag(&state.etag))
    } else {
        None
    };
    let get = || client.get(url.clone()).header(ACCEPT_ENCODING, "identity");
    let mut offset = 0;
    let response = if let Some(saved) = saved {
        let ranged = get()
            .header(RANGE, format!("bytes={length}-"))
            .header(IF_RANGE, saved.etag.as_str())
            .send()?;
        match ranged.status() {
            StatusCode::PARTIAL_CONTENT
                if strong_etag(&ranged) == Some(saved.etag.as_str())
                    && url_identity(ranged.url()) == saved.effective_url =>
            {
                offset = length;
                ranged
            }
            StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => get().send()?,
            _ => ranged,
        }
    } else {
        get().send()?
    };
    let mut response = response.error_for_status()?;
    ensure!(
        response
            .headers()
            .get_all(CONTENT_ENCODING)
            .iter()
            .all(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"identity")),
        "客户端下载必须使用未压缩的响应"
    );
    let (total, response_end) = match response.status() {
        StatusCode::PARTIAL_CONTENT => {
            ensure!(offset != 0, "服务器返回了未请求的续传数据");
            let header = response
                .headers()
                .get(CONTENT_RANGE)
                .context("服务器未返回续传范围")?
                .to_str()?;
            let (start, last, total) = parse_content_range(header).context("续传范围无效")?;
            ensure!(start == offset, "服务端返回了不匹配的续传数据");
            if let Some(length) = response.content_length() {
                ensure!(length == last - start + 1, "续传响应的长度与范围不一致");
            }
            (total, Some(last + 1))
        }
        StatusCode::OK => {
            offset = 0;
            let length = response.content_length();
            (length, length)
        }
        status => bail!("服务器返回了无法使用的状态：{status}"),
    };
    let mut output = OpenOptions::new()
        .create(true)
        .write(offset == 0)
        .append(offset > 0)
        .truncate(offset == 0)
        .open(partial)?;
    if offset == 0 {
        // Bind the next attempt to this response before retaining any new bytes.
        if let Some(etag) = strong_etag(&response) {
            let directory = control.parent().context("下载暂存文件没有父目录")?;
            let file = tempfile::NamedTempFile::new_in(directory)?;
            serde_json::to_writer(
                file.as_file(),
                &HttpResume {
                    source,
                    effective_url: url_identity(response.url()),
                    etag: etag.to_owned(),
                },
            )?;
            file.persist(&control)?;
        } else {
            remove_if_present(&control)?;
        }
    }
    let mut downloaded = offset;
    let start = Instant::now();
    let mut next_report = Duration::ZERO;
    let mut buffer = [0_u8; 65_536];
    loop {
        ensure!(!cancelled.load(Ordering::Relaxed), "下载已取消");
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
        downloaded += count as u64;
        let elapsed = start.elapsed();
        if elapsed >= next_report {
            next_report = elapsed + Duration::from_millis(200);
            let bytes_per_second =
                ((downloaded - offset) as f64 / elapsed.as_secs_f64().max(0.01)) as u64;
            let percentage = total.filter(|total| *total != 0).map_or(0, |total| {
                (downloaded.saturating_mul(100) / total).min(99) as u8
            });
            let eta = total
                .filter(|_| bytes_per_second != 0)
                .map(|total| format!("{}s", total.saturating_sub(downloaded) / bytes_per_second))
                .unwrap_or_default();
            on_progress(DownloadProgress {
                percentage,
                downloaded: readable_size(downloaded),
                total: total.map(readable_size).unwrap_or_default(),
                speed: format!("{}/s", readable_size(bytes_per_second)),
                eta,
                message: String::new(),
            });
        }
    }
    ensure!(
        response_end.is_none_or(|expected| downloaded == expected)
            && total.is_none_or(|expected| downloaded == expected),
        "客户端更新包下载不完整"
    );
    output.sync_all()?;
    Ok(())
}

fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let value = value.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start: u64 = start.parse().ok()?;
    let end: u64 = end.parse().ok()?;
    let total: Option<u64> = if total == "*" {
        None
    } else {
        Some(total.parse().ok()?)
    };
    if start > end || end == u64::MAX || total.is_some_and(|total| total <= end) {
        return None;
    }
    Some((start, end, total))
}

fn readable_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * KIB;
    if bytes >= MIB {
        format!("{:.1}MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1}KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes}B")
    }
}

fn publish_completed_download(partial: &Path, target: &Path) -> Result<()> {
    let mut file = tempfile::TempPath::try_from_path(partial.to_owned())?;
    // Keep the completed temporary file for recovery when another process wins the race.
    file.disable_cleanup(true);
    file.persist_noclobber(target)
        .map_err(|error| error.error)
        .context("写入下载文件失败，目标文件可能已存在")
}

fn quarantine_invalid_cache(
    path: &Path,
    name: &str,
    expected_size: Option<u64>,
    expected_hash: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<Option<PathBuf>> {
    ensure!(!cancelled.load(Ordering::Relaxed), "下载已取消");
    let parent = path.parent().context("客户端缓存没有父目录")?;
    let directory = tempfile::Builder::new()
        .prefix(".hotpe-rejected-update-")
        .tempdir_in(parent)?;
    let rejected = directory.path().join(name);
    fs::rename(path, &rejected).context("无法移动无效的客户端缓存")?;
    let directory = directory.keep();

    // A different process could have corrected the cache before the rename.
    let outcome = verify_payload(&rejected, name, expected_size, expected_hash, cancelled);
    if outcome
        .as_ref()
        .is_err_and(|error| error.is::<CachedPayloadRejected>())
    {
        return Ok(Some(rejected));
    }
    publish_completed_download(&rejected, path)
        .with_context(|| format!("无法放回客户端缓存，文件已保留在 {}", rejected.display()))?;
    let _ = fs::remove_dir(directory);
    outcome.map(|()| None).context("已有同名文件无法验证")
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut with_suffix = path.as_os_str().to_owned();
    with_suffix.push(suffix);
    PathBuf::from(with_suffix)
}

fn ensure_regular_if_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.file_type().is_file(),
                "不是普通文件：{}",
                path.display()
            );
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn resume_legacy_partial(
    final_path: &Path,
    legacy_control: &Path,
    partial: &Path,
    partial_control: &Path,
) -> Result<()> {
    if !legacy_control.is_file() {
        return Ok(());
    }
    if !final_path.is_file() {
        remove_if_present(legacy_control)?;
        return Ok(());
    }
    ensure!(
        !partial.try_exists()? && !partial_control.try_exists()?,
        "存在两份下载进度文件，无法确定从哪一份续传"
    );
    fs::rename(final_path, partial)?;
    if let Err(error) = fs::rename(legacy_control, partial_control) {
        fs::rename(partial, final_path).context("恢复旧版部分下载文件失败")?;
        return Err(error).context("迁移旧版下载进度文件失败");
    }
    Ok(())
}

#[derive(Debug)]
enum CachedPayloadRejected {
    Empty,
    WrongSize { expected: u64, actual: u64 },
    WrongHash,
}

impl std::fmt::Display for CachedPayloadRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => formatter.write_str("下载产物不是普通的非空文件"),
            Self::WrongSize { expected, actual } => write!(
                formatter,
                "文件大小与服务器记录不一致，预期 {expected} 字节，实际 {actual} 字节"
            ),
            Self::WrongHash => formatter.write_str("SHA-256 校验失败"),
        }
    }
}

impl std::error::Error for CachedPayloadRejected {}

fn verify_payload(
    file: &Path,
    name: &str,
    expected_size: Option<u64>,
    expected_hash: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<()> {
    let meta = fs::symlink_metadata(file).context("下载工具未创建文件")?;
    ensure!(meta.is_file(), "下载产物不是普通的非空文件");
    if meta.len() == 0 {
        bail!(CachedPayloadRejected::Empty);
    }
    if let Some(expected) = expected_size.filter(|size| *size > 0)
        && meta.len() != expected
    {
        bail!(CachedPayloadRejected::WrongSize {
            expected,
            actual: meta.len(),
        });
    }
    if let Some(expected) = expected_hash {
        let mut file = File::open(file)?;
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 65_536];
        loop {
            ensure!(!cancelled.load(Ordering::Relaxed), "下载已取消");
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        let actual = format!("{:x}", hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            bail!(CachedPayloadRejected::WrongHash);
        }
    }
    if name.to_ascii_lowercase().ends_with(".iso") {
        ensure!(valid_iso_image(file)?, "下载产物不是完整的 ISO 镜像");
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("清理 {} 失败", path.display())),
    }
}

fn run_aria2(
    binary: &Path,
    parent: &Path,
    filename: &std::ffi::OsStr,
    url: &str,
    threads: u16,
    cancelled: &AtomicBool,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<(ExitStatus, String)> {
    let threads = threads.clamp(1, 128);
    let server_limit = threads.min(16);
    let mut output = OsString::from("--out=");
    output.push(filename);
    let mut command = Command::new(binary);
    // Windows canonical paths can use a verbatim prefix that aria2 cannot parse.
    command
        .current_dir(parent)
        .args([
            "--no-conf=true",
            "--dir=.",
            "--enable-color=false",
            "--file-allocation=none",
            "--continue=true",
            "--auto-save-interval=5",
            "--check-certificate=true",
            "--allow-overwrite=false",
            "--auto-file-renaming=false",
            "--follow-torrent=false",
            "--follow-metalink=false",
            "--summary-interval=1",
            "--console-log-level=warn",
            "--max-tries=3",
            "--retry-wait=2",
            "--connect-timeout=20",
            "--timeout=30",
        ])
        .arg(format!("--split={threads}"))
        .arg(format!("--max-connection-per-server={server_limit}"))
        .arg(output)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = DownloadChild(command.spawn().context("无法启动 aria2")?);
    let stdout = child.0.stdout.take().context("无法读取 aria2 输出")?;
    let stderr = child.0.stderr.take().context("无法读取 aria2 错误输出")?;
    let (sender, receiver) = mpsc::channel();
    let decode = aria_output_decoder();
    read_progress(stdout, sender.clone(), decode);
    read_progress(stderr, sender, decode);
    let mut diagnostic = AriaDiagnostic::default();
    let mut report_progress = |progress| {
        if !cancelled.load(Ordering::Acquire) {
            on_progress(progress);
        }
    };

    let status = loop {
        if cancelled.load(Ordering::Acquire) {
            break child.stop()?;
        }
        match receiver.recv_timeout(Duration::from_millis(75)) {
            Ok(line) => {
                receive_line(line, &mut diagnostic, &mut report_progress);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => thread::sleep(Duration::from_millis(25)),
        }
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
    };
    // Drain trailing output without waiting indefinitely for inherited pipe handles.
    let drain_deadline = Instant::now() + Duration::from_millis(150);
    while !cancelled.load(Ordering::Acquire)
        && let Some(remaining) = drain_deadline.checked_duration_since(Instant::now())
    {
        let Ok(line) = receiver.recv_timeout(remaining) else {
            break;
        };
        receive_line(line, &mut diagnostic, &mut report_progress);
    }
    Ok((status, diagnostic.into_message()))
}

struct DownloadChild(Child);

impl DownloadChild {
    fn stop(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.0.try_wait()? {
            return Ok(status);
        }
        if let Err(error) = self.0.kill() {
            return self.0.try_wait()?.ok_or(error);
        }
        self.0.wait()
    }
}

impl Drop for DownloadChild {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn aria_output_decoder() -> impl Fn(&[u8]) -> String + Copy {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::GetOEMCP;

        // A no-window tool inherits the system's default legacy console code page.
        // SAFETY: This Windows API takes no arguments and returns a code page ID.
        let code_page = unsafe { GetOEMCP() };
        move |bytes| decode_aria_line(bytes, |bytes| decode_windows_code_page(bytes, code_page))
    }
    #[cfg(not(windows))]
    {
        |bytes| decode_aria_line(bytes, |_| None)
    }
}

fn decode_aria_line(bytes: &[u8], legacy_decode: impl FnOnce(&[u8]) -> Option<String>) -> String {
    match std::str::from_utf8(bytes) {
        Ok(line) => line.to_owned(),
        Err(_) => {
            legacy_decode(bytes).unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

#[cfg(windows)]
fn decode_windows_code_page(bytes: &[u8], code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;

    let length = i32::try_from(bytes.len()).ok()?;
    let mut wide = vec![0_u16; bytes.len()];
    // SAFETY: The input and output point to disjoint initialized buffers. Both
    // lengths are explicit, and the output capacity is at least the result.
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            0,
            bytes.as_ptr(),
            length,
            wide.as_mut_ptr(),
            length,
        )
    };
    let written = usize::try_from(written).ok()?;
    (written != 0).then(|| String::from_utf16_lossy(&wide[..written]))
}

fn read_progress(
    mut reader: impl Read + Send + 'static,
    sender: Sender<String>,
    decode: impl Fn(&[u8]) -> String + Send + 'static,
) {
    thread::spawn(move || {
        let mut buffer = [0_u8; 1024];
        let mut line = Vec::new();
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 {
                break;
            }
            for byte in &buffer[..count] {
                if matches!(byte, b'\r' | b'\n') {
                    if !line.is_empty() && sender.send(decode(&line)).is_err() {
                        return;
                    }
                    line.clear();
                } else if line.len() < 8192 {
                    line.push(*byte);
                }
            }
        }
        if !line.is_empty() {
            let _ = sender.send(decode(&line));
        }
    });
}

#[derive(Default)]
struct AriaDiagnostic {
    last_line: String,
    error: String,
}

impl AriaDiagnostic {
    fn record(&mut self, line: String) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed.contains("[ERROR]") {
            self.error = line;
        } else if self.error.is_empty() {
            self.last_line = line;
        } else if (trimmed.starts_with("Exception:") || trimmed.starts_with("->"))
            && self.error.len() + line.len() < 16_384
        {
            self.error.push('\n');
            self.error.push_str(&line);
        }
    }

    fn into_message(self) -> String {
        if self.error.is_empty() {
            self.last_line
        } else {
            self.error
        }
    }
}

fn receive_line(
    line: String,
    diagnostic: &mut AriaDiagnostic,
    on_progress: &mut impl FnMut(DownloadProgress),
) {
    if let Some(progress) = parse_progress(&line) {
        on_progress(progress);
    } else {
        diagnostic.record(line);
    }
}

fn parse_progress(line: &str) -> Option<DownloadProgress> {
    let first = line.split_once("[#")?.1;
    let mut words = first.split_whitespace();
    words.next()?;
    let sizes = words.next()?;
    let (sizes, percent) = sizes.split_once('(')?;
    let (downloaded, total) = sizes.split_once('/')?;
    let percentage = percent.split_once('%')?.0.parse::<u8>().ok()?.min(100);
    let mut speed = String::new();
    let mut eta = String::new();
    for word in words {
        if let Some(value) = word.strip_prefix("DL:") {
            speed = format!("{}/s", value.trim_end_matches(']'));
        } else if let Some(value) = word.strip_prefix("ETA:") {
            eta = value.trim_end_matches(']').into();
        }
    }
    Some(DownloadProgress {
        percentage,
        downloaded: downloaded.into(),
        total: total.into(),
        speed,
        eta,
        message: line.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type HttpFixture = (Client, Url, thread::JoinHandle<io::Result<Vec<String>>>);

    #[test]
    fn restarts_a_client_download_when_the_representation_changed() -> Result<()> {
        let (client, url, server) = http_fixture([
            "HTTP/1.1 200 OK\r\nETag: \"first\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\nold_",
            "HTTP/1.1 206 Partial Content\r\nETag: \"second\"\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\nConnection: close\r\n\r\npack",
            "HTTP/1.1 200 OK\r\nETag: \"second\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnew_pack",
        ])?;
        let directory = tempfile::tempdir()?;
        let partial = directory.path().join("update.7z.part");
        let cancelled = AtomicBool::new(false);
        assert!(transfer_https(&client, &url, &partial, &cancelled, &mut |_| {}).is_err());
        assert_eq!(fs::read(&partial)?, b"old_");

        transfer_https(&client, &url, &partial, &cancelled, &mut |_| {})?;
        assert_eq!(fs::read(&partial)?, b"new_pack");
        let requests = server.join().expect("client download fixture")?;
        assert!(requests[1].contains("range: bytes=4-\r\n"));
        assert!(requests[1].contains("if-range: \"first\"\r\n"));
        assert!(!requests[2].contains("range:"));
        Ok(())
    }

    #[test]
    fn resumes_and_publishes_a_client_download_with_the_same_strong_etag() -> Result<()> {
        let (client, url, server) = http_fixture([
            "HTTP/1.1 200 OK\r\nETag: \"stable\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\nsame",
            "HTTP/1.1 206 Partial Content\r\nETag: \"stable\"\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\nConnection: close\r\n\r\npack",
        ])?;
        let directory = tempfile::tempdir()?;
        let request = DownloadRequest {
            urls: vec![url.to_string()],
            destination: directory.path().join("update.7z"),
            threads: 1,
            expected_size: Some(8),
            sha256: None,
        };
        let cancelled = AtomicBool::new(false);
        let attempt = || {
            download_with(
                &request,
                &cancelled,
                CancelledPartial::Discard,
                None,
                |_| {},
                |partial, url, progress| {
                    transfer_https(&client, url, partial, &cancelled, progress)
                },
            )
        };
        assert!(attempt().is_err());
        let partial = append_suffix(&request.destination, ".part");
        assert!(http_resume_path(&partial).is_file());
        assert_eq!(fs::read(attempt()?)?, b"samepack");
        assert!(!partial.exists());
        assert!(!http_resume_path(&partial).exists());
        let requests = server.join().expect("client download fixture")?;
        assert!(requests[1].contains("range: bytes=4-\r\n"));
        assert!(requests[1].contains("if-range: \"stable\"\r\n"));
        Ok(())
    }

    #[test]
    fn restarts_an_interrupted_client_download_when_it_has_only_a_weak_etag() -> Result<()> {
        let (client, url, server) = http_fixture([
            "HTTP/1.1 200 OK\r\nETag: W/\"weak\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\nold_",
            "HTTP/1.1 200 OK\r\nETag: W/\"weak\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnew_pack",
        ])?;
        let directory = tempfile::tempdir()?;
        let partial = directory.path().join("update.7z.part");
        let cancelled = AtomicBool::new(false);
        assert!(transfer_https(&client, &url, &partial, &cancelled, &mut |_| {}).is_err());
        assert_eq!(fs::read(&partial)?, b"old_");
        assert!(!http_resume_path(&partial).exists());

        transfer_https(&client, &url, &partial, &cancelled, &mut |_| {})?;
        assert_eq!(fs::read(&partial)?, b"new_pack");
        let requests = server.join().expect("client download fixture")?;
        assert!(!requests[1].contains("range:"));
        Ok(())
    }

    #[test]
    fn compressed_update_response_keeps_the_previous_partial() -> Result<()> {
        let (client, url, server) = http_fixture([
            "HTTP/1.1 200 OK\r\nETag: \"stable\"\r\nContent-Length: 8\r\nConnection: close\r\n\r\nsame",
            "HTTP/1.1 206 Partial Content\r\nETag: \"stable\"\r\nContent-Range: bytes 4-7/8\r\nContent-Encoding: gzip\r\nContent-Length: 4\r\nConnection: close\r\n\r\nwire",
        ])?;
        let directory = tempfile::tempdir()?;
        let partial = directory.path().join("update.7z.part");
        let cancelled = AtomicBool::new(false);
        assert!(transfer_https(&client, &url, &partial, &cancelled, &mut |_| {}).is_err());
        let control = http_resume_path(&partial);
        let previous_control = fs::read(&control)?;

        let error = transfer_https(&client, &url, &partial, &cancelled, &mut |_| {})
            .expect_err("an encoded response cannot be appended to an identity representation");
        assert!(error.to_string().contains("未压缩"));
        assert_eq!(fs::read(&partial)?, b"same");
        assert_eq!(fs::read(control)?, previous_control);
        let requests = server.join().expect("client download fixture")?;
        assert!(requests[1].contains("accept-encoding: identity\r\n"));
        assert!(requests[1].contains("range: bytes=4-\r\n"));
        Ok(())
    }

    fn http_fixture<const N: usize>(responses: [&'static str; N]) -> Result<HttpFixture> {
        use std::{
            io::{BufRead, BufReader},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = Url::parse(&format!("http://{}/update.7z", listener.local_addr()?))?;
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut socket, _) = listener.accept()?;
                socket.set_read_timeout(Some(Duration::from_secs(3)))?;
                let mut reader = BufReader::new(&socket);
                let mut request = String::new();
                loop {
                    let before = request.len();
                    if reader.read_line(&mut request)? == 0 || &request[before..] == "\r\n" {
                        break;
                    }
                }
                requests.push(request);
                socket.write_all(response.as_bytes())?;
            }
            Ok(requests)
        });
        let client = Client::builder()
            .no_proxy()
            .no_gzip()
            .timeout(Duration::from_secs(3))
            .build()?;
        Ok((client, url, server))
    }

    #[test]
    fn accepts_only_well_formed_byte_ranges_and_https_client_urls() -> Result<()> {
        assert_eq!(
            parse_content_range("bytes 10-20/21"),
            Some((10, 20, Some(21)))
        );
        assert_eq!(parse_content_range("bytes 0-10/*"), Some((0, 10, None)));
        assert!(parse_content_range("bytes 20-10/30").is_none());
        assert!(parse_content_range("bytes 20-30/29").is_none());
        assert!(is_secure_url(&Url::parse("https://example.net/update.7z")?));
        assert!(!is_secure_url(&Url::parse("http://example.net/update.7z")?));
        Ok(())
    }

    #[test]
    fn keeps_chinese_aria2_diagnostics_in_the_process_output() -> Result<()> {
        let (sender, receiver) = mpsc::channel();
        let output = b"\xcf\xc2\xd4\xd8\xca\xa7\xb0\xdc\xa3\xba\xce\xde\xb7\xa8\xb4\xb4\xbd\xa8\xc4\xbf\xb1\xea\xce\xc4\xbc\xfe\r\n";
        let utf8 = "服务器拒绝连接";
        let output = [output.as_slice(), utf8.as_bytes()].concat();
        read_progress(io::Cursor::new(output), sender, |line| {
            decode_aria_line(line, |legacy| {
                Some(encoding_rs::GBK.decode(legacy).0.into_owned())
            })
        });
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(2))?,
            "下载失败：无法创建目标文件"
        );
        assert_eq!(receiver.recv_timeout(Duration::from_secs(2))?, utf8);
        Ok(())
    }

    #[test]
    fn reads_size_speed_progress_and_eta_from_old_aria2() {
        let progress = parse_progress("[#46fea8 210MiB/583MiB(36%) CN:4 DL:10MiB ETA:35s]")
            .expect("progress line");
        assert_eq!(progress.percentage, 36);
        assert_eq!(progress.downloaded, "210MiB");
        assert_eq!(progress.total, "583MiB");
        assert_eq!(progress.speed, "10MiB/s");
        assert_eq!(progress.eta, "35s");
        assert!(parse_progress("[NOTICE] request sent").is_none());
    }

    #[test]
    fn accepts_only_complete_size_and_matching_digest() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join("示例.7z.part");
        fs::write(&file, b"abc")?;
        let cancelled = AtomicBool::new(false);
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        verify_payload(&file, "示例.7z", Some(3), Some(hash), &cancelled)?;
        assert!(verify_payload(&file, "示例.7z", Some(4), Some(hash), &cancelled).is_err());
        assert!(verify_payload(&file, "示例.7z", Some(3), Some("wrong"), &cancelled).is_err());
        assert!(verify_payload(&file, "示例.iso", None, None, &cancelled).is_err());
        Ok(())
    }

    #[test]
    fn corrupt_client_cache_can_retry_the_same_release_after_failure_or_cancellation() -> Result<()>
    {
        let directory = tempfile::tempdir()?;
        let cache = crate::local::LocalPaths::new(directory.path().to_owned())
            .client_cache
            .join("native/260102");
        fs::create_dir_all(&cache)?;
        let request = DownloadRequest {
            urls: vec!["https://example.net/update.7z".into()],
            destination: cache.join("update.7z"),
            threads: 1,
            expected_size: Some(4),
            sha256: Some(format!("{:x}", Sha256::digest(b"good"))),
        };
        let cancelled = AtomicBool::new(false);
        let client_root = Some(directory.path());
        let mut attempts = 0;
        for previous in [b"bad".as_slice(), b"same".as_slice()] {
            fs::write(&request.destination, previous)?;
            let error = download_with(
                &request,
                &cancelled,
                CancelledPartial::Discard,
                client_root,
                |_| {},
                |partial, _, _| {
                    attempts += 1;
                    assert!(!request.destination.exists());
                    if attempts == 2 {
                        fs::write(partial, b"incomplete")?;
                        cancelled.store(true, Ordering::Relaxed);
                        return Ok(());
                    }
                    bail!("fixture disconnected")
                },
            )
            .expect_err("the fixture interrupts the transfer");
            if attempts == 1 {
                assert!(error.to_string().contains("fixture disconnected"));
            } else {
                assert_eq!(error.to_string(), "下载已取消");
            }
            assert!(!request.destination.exists());
            assert!(!append_suffix(&request.destination, ".part").exists());
        }
        assert_eq!(attempts, 2);
        let mut rejected = fs::read_dir(&cache)?
            .map(|entry| fs::read(entry?.path().join("update.7z")))
            .collect::<io::Result<Vec<_>>>()?;
        rejected.sort();
        assert_eq!(rejected, [b"bad".to_vec(), b"same".to_vec()]);

        cancelled.store(false, Ordering::Relaxed);
        let completed = download_with(
            &request,
            &cancelled,
            CancelledPartial::Discard,
            client_root,
            |_| {},
            |partial, _, _| Ok(fs::write(partial, b"good")?),
        )?;
        assert_eq!(completed, request.destination);
        assert_eq!(fs::read(completed)?, b"good");
        download_with(
            &request,
            &cancelled,
            CancelledPartial::Discard,
            client_root,
            |_| {},
            |_, _, _| panic!("a valid cache should skip downloading"),
        )?;
        Ok(())
    }

    #[test]
    fn failed_cache_validation_does_not_move_an_unmanaged_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let request = DownloadRequest {
            urls: vec!["https://example.net/update.7z".into()],
            destination: directory.path().join("update.7z"),
            threads: 1,
            expected_size: Some(4),
            sha256: None,
        };
        fs::write(&request.destination, b"bad")?;
        for client_root in [None, Some(directory.path())] {
            let error = download_with(
                &request,
                &AtomicBool::new(false),
                CancelledPartial::Discard,
                client_root,
                |_| {},
                |_, _, _| panic!("an unmanaged conflicting file should prevent replacement"),
            )
            .expect_err("the conflicting file is unmanaged");
            assert!(error.to_string().contains("已有同名文件无法验证"));
            assert_eq!(fs::read(&request.destination)?, b"bad");
            assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        }
        Ok(())
    }

    #[test]
    fn a_client_cache_corrected_before_quarantine_is_restored() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("update.7z");
        fs::write(&path, b"good")?;
        assert!(
            quarantine_invalid_cache(&path, "update.7z", Some(4), None, &AtomicBool::new(false))?
                .is_none()
        );
        assert_eq!(fs::read(&path)?, b"good");
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn malformed_optional_mirror_does_not_block_a_valid_download_candidate() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let broken = "https://[".to_owned();
        let primary = "https://example.net/module.HPM".to_owned();
        for (index, urls) in [
            vec![primary.clone(), broken.clone()],
            vec![broken.clone(), primary.clone()],
        ]
        .into_iter()
        .enumerate()
        {
            let request = DownloadRequest {
                urls,
                destination: directory.path().join(format!("module-{index}.HPM")),
                threads: 16,
                expected_size: Some(3),
                sha256: None,
            };
            let mut attempted = Vec::new();
            let output = download_with(
                &request,
                &AtomicBool::new(false),
                CancelledPartial::Discard,
                None,
                |_| {},
                |part, url, _| {
                    attempted.push(url.as_str().to_owned());
                    fs::write(part, b"abc")?;
                    Ok(())
                },
            )?;
            assert_eq!(attempted.as_slice(), std::slice::from_ref(&primary));
            assert_eq!(fs::read(output)?, b"abc");
        }
        Ok(())
    }

    #[test]
    fn no_valid_mirror_fails_before_touching_the_download_cache() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let cache = directory.path().join("download-cache");
        let request = DownloadRequest {
            urls: vec!["https://[".into(), "file:///example.iso".into()],
            destination: cache.join("example.iso"),
            threads: 16,
            expected_size: None,
            sha256: None,
        };
        let error = download_with(
            &request,
            &AtomicBool::new(false),
            CancelledPartial::Discard,
            None,
            |_| {},
            |_, _, _| panic!("invalid link reached the downloader"),
        )
        .expect_err("all mirrors are invalid");
        let message = error.to_string();
        assert!(message.contains("下载地址 1") && message.contains("下载地址 2"));
        assert!(!cache.exists());
        Ok(())
    }

    #[test]
    fn hashless_fallback_cannot_append_to_another_servers_partial_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let request = DownloadRequest {
            urls: vec![
                "https://primary.example/module.HPM".into(),
                "https://mirror.example/module.HPM".into(),
            ],
            destination: directory.path().join("module.HPM"),
            threads: 16,
            expected_size: Some(6),
            sha256: None,
        };
        let primary_partial = append_suffix(&request.destination, ".part");
        let output = download_with(
            &request,
            &AtomicBool::new(false),
            CancelledPartial::Discard,
            None,
            |_| {},
            |part, url, _| match url.host_str() {
                Some("primary.example") => {
                    fs::write(part, b"v1-")?;
                    fs::write(append_suffix(part, ".aria2"), b"primary piece map")?;
                    bail!("primary interrupted");
                }
                Some("mirror.example") => {
                    assert_eq!(fs::read(&primary_partial)?, b"v1-");
                    if part.exists() {
                        // A resumed same-sized download can pass size validation
                        // while containing bytes from different versions.
                        OpenOptions::new()
                            .append(true)
                            .open(part)?
                            .write_all(b"NEW")?;
                    } else {
                        fs::write(part, b"v2-NEW")?;
                    }
                    Ok(())
                }
                _ => bail!("unexpected fixture URL"),
            },
        )?;
        assert_eq!(fs::read(output)?, b"v2-NEW");
        assert!(!primary_partial.exists());
        assert!(!append_suffix(&primary_partial, ".aria2").exists());
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn failed_hashless_fallback_keeps_primary_resume_data_for_the_next_attempt() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut request = DownloadRequest {
            urls: vec![
                "https://primary.example/module.HPM".into(),
                "https://mirror.example/module.HPM".into(),
            ],
            destination: directory.path().join("module.HPM"),
            threads: 16,
            expected_size: Some(6),
            sha256: None,
        };
        let cancelled = AtomicBool::new(false);
        let original_partial = append_suffix(&request.destination, ".part");
        let result = download_with(
            &request,
            &cancelled,
            CancelledPartial::Discard,
            None,
            |_| {},
            |part, url, _| {
                let bytes = if url.host_str() == Some("primary.example") {
                    b"v1-"
                } else {
                    b"v2-"
                };
                fs::write(part, bytes)?;
                fs::write(append_suffix(part, ".aria2"), bytes)?;
                bail!("network interrupted");
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&original_partial)?, b"v1-");
        assert_eq!(
            fs::read(append_suffix(&original_partial, ".aria2"))?,
            b"v1-"
        );

        request.urls.truncate(1);
        let output = download_with(
            &request,
            &cancelled,
            CancelledPartial::Discard,
            None,
            |_| {},
            |part, _, _| {
                assert_eq!(part, original_partial);
                assert_eq!(fs::read(part)?, b"v1-");
                assert_eq!(fs::read(append_suffix(part, ".aria2"))?, b"v1-");
                OpenOptions::new()
                    .append(true)
                    .open(part)?
                    .write_all(b"OLD")?;
                Ok(())
            },
        )?;
        assert_eq!(fs::read(output)?, b"v1-OLD");
        Ok(())
    }

    #[test]
    fn completion_cannot_replace_another_processs_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let target = directory.path().join("image.iso");
        let partial = append_suffix(&target, ".part");
        fs::write(&target, b"someone else's file")?;
        fs::write(&partial, b"our completed file")?;
        assert!(publish_completed_download(&partial, &target).is_err());
        assert_eq!(fs::read(&target)?, b"someone else's file");
        assert_eq!(fs::read(&partial)?, b"our completed file");
        Ok(())
    }

    #[test]
    fn preserves_legacy_partial_download_and_sidecar() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let old = directory.path().join("Tool.HPM");
        let control = append_suffix(&old, ".aria2");
        let partial = append_suffix(&old, ".part");
        let partial_control = append_suffix(&partial, ".aria2");
        fs::write(&old, b"partial")?;
        fs::write(&control, b"control")?;
        resume_legacy_partial(&old, &control, &partial, &partial_control)?;
        assert_eq!(fs::read(&partial)?, b"partial");
        assert_eq!(fs::read(&partial_control)?, b"control");
        assert!(!old.exists() && !control.exists());
        Ok(())
    }

    #[test]
    fn hashless_pe_keeps_unbound_and_same_source_progress() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let partial = directory.path().join("HotPE.iso.part");
        let control = append_suffix(&partial, ".aria2");
        let binding = append_suffix(&partial, ".aria2-source");
        fs::write(&partial, b"legacy partial")?;
        fs::write(&control, b"legacy control")?;
        let url = Url::parse("https://example.net/HotPE.iso")?;

        // The first native retry adopts an old unbound pair. The next retry
        // with the same source continues to use exactly those bytes.
        for _ in 0..2 {
            bind_pe_aria2_source(&partial, &control, &binding, &url, true)?;
            assert_eq!(fs::read(&partial)?, b"legacy partial");
            assert_eq!(fs::read(&control)?, b"legacy control");
            assert_eq!(fs::read_to_string(&binding)?, url_identity(&url));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn hashless_pe_retries_start_fresh_when_the_primary_source_changes() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("aria2");
        let destination = directory.path().join("HotPE.ISO");
        let old_url = Url::parse("https://old.example/HotPE.iso")?;
        let new_url = Url::parse("https://new.example/HotPE.iso")?;
        fs::write(directory.path().join("old-source"), url_identity(&old_url))?;
        fs::write(directory.path().join("new-source"), url_identity(&new_url))?;
        let mut image = vec![0; 24 * 2048];
        let primary = &mut image[16 * 2048..17 * 2048];
        primary[..7].copy_from_slice(b"\x01CD001\x01");
        primary[80..84].copy_from_slice(&24_u32.to_le_bytes());
        primary[84..88].copy_from_slice(&24_u32.to_be_bytes());
        primary[128..130].copy_from_slice(&2048_u16.to_le_bytes());
        primary[130..132].copy_from_slice(&2048_u16.to_be_bytes());
        let completed_sibling = directory.path().join("Other.ISO");
        fs::write(&completed_sibling, &image)?;
        let unrelated = directory.path().join("Other.ISO.part");
        fs::write(&unrelated, b"unrelated progress")?;
        fs::write(
            &binary,
            r#"#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    --dir=*) dir=${arg#--dir=} ;;
    --out=*) out=${arg#--out=} ;;
    https://*) url=$arg ;;
  esac
done
fixture=$(dirname "$0")
part="$dir/$out"
case "$url" in
  https://old.example/*)
    test "$(cat "$part.aria2-source")" = "$(cat "$fixture/old-source")" || exit 10
    printf 'old image prefix' > "$part"
    printf 'old checkpoint' > "$part.aria2"
    exit 7 ;;
  https://new.example/*)
    test "$(cat "$part.aria2-source")" = "$(cat "$fixture/new-source")" || exit 11
    test ! -e "$part" && test ! -e "$part.aria2" || exit 12
    cp "$fixture/Other.ISO" "$part" ;;
  *) exit 13 ;;
esac
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let mut request = DownloadRequest {
            urls: vec![old_url.to_string()],
            destination: destination.clone(),
            threads: 1,
            expected_size: Some(image.len() as u64),
            sha256: None,
        };
        let cancelled = AtomicBool::new(false);
        assert!(download(&binary, &request, &cancelled, |_| {}).is_err());
        let partial = append_suffix(&destination, ".part");
        let control = append_suffix(&partial, ".aria2");
        let binding = append_suffix(&partial, ".aria2-source");
        assert_eq!(fs::read(&partial)?, b"old image prefix");
        assert_eq!(fs::read(&control)?, b"old checkpoint");
        assert_eq!(fs::read_to_string(&binding)?, url_identity(&old_url));

        request.urls = vec![new_url.to_string()];
        assert_eq!(
            download(&binary, &request, &cancelled, |_| {})?,
            destination
        );
        assert_eq!(fs::read(&destination)?, image);
        assert_eq!(fs::read(&completed_sibling)?, image);
        assert_eq!(fs::read(&unrelated)?, b"unrelated progress");
        assert!(!partial.exists() && !control.exists() && !binding.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn aria_failure_keeps_the_actual_error_before_the_results_footer() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("aria2");
        fs::write(
            &binary,
            r#"#!/bin/sh
printf '%s\n' '12/05 20:32:51 [ERROR] CUID#7 - Download aborted.' 'Exception: [AbstractDiskWriter.cc:231] errorCode=9' '  -> No space left on device' 'Download Results:' '(ERR):error occurred.'
exit 9
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let request = DownloadRequest {
            urls: vec!["https://example.net/HotPE.iso".into()],
            destination: directory.path().join("HotPE.iso"),
            threads: 16,
            expected_size: None,
            sha256: None,
        };

        let error = download(&binary, &request, &AtomicBool::new(false), |_| {})
            .expect_err("aria2 failure must propagate");
        let message = format!("{error:#}");
        assert!(message.contains("[ERROR] CUID#7"), "{message}");
        assert!(message.contains("No space left on device"), "{message}");
        assert!(!message.contains("Download Results:"), "{message}");
        assert!(!request.destination.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn cancels_its_child_and_cleans_only_the_partial_files() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("aria2");
        fs::write(
            &binary,
            r#"#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    --dir=*) dir=${arg#--dir=} ;;
    --out=*) out=${arg#--out=} ;;
  esac
done
printf data > "$dir/$out"
printf state > "$dir/$out.aria2"
printf '[#123 1B/3B(33%%) CN:1 DL:1B ETA:2s]\r[#123 2B/3B(66%%) CN:1 DL:1B ETA:1s]\r'
while :; do :; done
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let destination = directory.path().join("module.HPM");
        let untouched = directory.path().join("existing.HPM");
        fs::write(&untouched, b"existing user file")?;
        let request = DownloadRequest {
            urls: vec!["https://example.net/module.HPM".into()],
            destination: destination.clone(),
            threads: 16,
            expected_size: None,
            sha256: None,
        };
        let cancelled = AtomicBool::new(false);
        let mut progress = Vec::new();
        let error = download(&binary, &request, &cancelled, |update| {
            progress.push(update.percentage);
            cancelled.store(true, Ordering::Release);
        })
        .expect_err("transfer should be cancelled");
        assert!(error.to_string().contains("下载已取消"));
        assert_eq!(progress, [33]);
        assert!(!destination.exists());
        let partial = append_suffix(&destination, ".part");
        assert!(!partial.exists() && !append_suffix(&partial, ".aria2").exists());
        assert_eq!(fs::read(untouched)?, b"existing user file");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn restarts_orphan_partial_through_aria2_and_promotes_atomically() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("aria2");
        fs::write(
            &binary,
            r#"#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    --dir=*) dir=${arg#--dir=} ;;
    --out=*) out=${arg#--out=} ;;
  esac
done
test "$dir" = . || exit 14
test ! -e "$dir/$out" || exit 13
printf '[#123 1B/3B(33%%) CN:1 DL:1B ETA:2s]\r'
printf abc > "$dir/$out"
"#,
        )?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
        let cache = directory.path().join("下载 缓存");
        fs::create_dir(&cache)?;
        let destination = cache.join("首个模块.HPM");
        File::create(append_suffix(&destination, ".part"))?.set_len(3)?;
        let request = DownloadRequest {
            urls: vec!["https://example.net/my.HPM".into()],
            destination: destination.clone(),
            threads: 128,
            expected_size: Some(3),
            sha256: None,
        };
        let mut progress = Vec::new();
        let output = download(&binary, &request, &AtomicBool::new(false), |event| {
            progress.push(event.percentage)
        })?;
        assert_eq!(fs::read(output)?, b"abc");
        assert_eq!(progress, [33, 100]);
        assert!(!append_suffix(&destination, ".part").exists());
        Ok(())
    }
}
