use super::super::command;
use super::super::inventory::native_storage_serial;
use super::omnifs_info::{OmniTarget, resolve_target};
use super::{
    FreshEfiCopy, check_efi_mount, decode_output, dual_layout, ensure_not_link, run,
    verify_data_volume_extent, verify_efi_payload,
};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const VENDOR_SHA256: &str = "b83a190e22c00934428ef6a45503f5082ccbd954b4c9d30339154f79c95d24b4";

pub(super) fn recover(scope: &FreshEfiCopy<'_>, payload: &Path) -> Result<PathBuf> {
    let vendor_source = legacy_directory(payload)?;
    let scratch = scope.machine.scratch("hotpe-omnifs-")?;
    let vendor_scratch = legacy_directory(scratch.path())?;
    let vendor = vendor_scratch.join("OmniFs.exe");
    let original = scope.machine.bundle_tool("OmniFs.exe");
    let bytes = fs::read(original.get_program()).context("无法读取自带 OmniFs。")?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == VENDOR_SHA256,
        "自带 OmniFs 与已验收的版本不符。"
    );
    fs::write(&vendor, bytes)?;

    let binding = checked_binding(scope, payload, &vendor)?;
    let mut secret = [0_u8; 32];
    getrandom::fill(&mut secret)
        .map_err(|error| anyhow::anyhow!("无法生成 EFI 卷校验标记：{error}"))?;
    let leaf = format!("{:08X}.HPE", u32::from_be_bytes(secret[..4].try_into()?));
    let seed = binding.volume.join(&leaf);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&seed)
        .context("无法在 EFI 卷创建独占校验标记。")?;
    file.write_all(&secret)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("EFI 卷校验标记 {leaf} 写入失败，无法使用 OmniFs。"))?;
    drop(file);

    let copied = vendor_scratch.join("WITNESS.DAT");
    let result = (|| {
        check_witness(&seed, &secret)?;
        run(command(&vendor)
            .current_dir(&vendor_scratch)
            .arg("copy")
            .arg(binding.vendor.witness_argument(&leaf)?)
            .arg(&copied))
        .context("OmniFs 无法读回 EFI 卷校验标记。")?;
        check_witness(&copied, &secret)?;
        recheck(scope, payload, &vendor, &binding)?;
        check_witness(&seed, &secret)?;
        super::omnifs_writer::copy_directory(&vendor, &vendor_source, binding.vendor)?;
        recheck(scope, payload, &vendor, &binding)?;
        verify_efi_payload(payload, &binding.volume)
            .context("OmniFs 写入的 EFI 文件未通过原生卷读回校验。")
    })();

    let cleanup = (|| {
        recheck(scope, payload, &vendor, &binding)?;
        check_witness(&seed, &secret)?;
        fs::remove_file(&seed).context("无法清理 EFI 卷校验标记。")
    })();
    match result {
        Ok(()) => cleanup?,
        Err(error) => {
            return Err(error).with_context(|| match cleanup {
                Ok(()) => "OmniFs 备用写入失败。".to_owned(),
                Err(cleanup) => format!("OmniFs 备用写入失败，校验标记无法安全清理：{cleanup:#}"),
            });
        }
    }
    Ok(binding.volume)
}

fn legacy_directory(path: &Path) -> Result<PathBuf> {
    let canonical = path.canonicalize()?;
    let text = canonical.to_str().context("OmniFs 目录路径无效。")?;
    let plain = text.strip_prefix(r"\\?\").unwrap_or(text);
    ensure!(
        matches!(plain.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
            && Path::new(plain).canonicalize()? == canonical,
        "无法将 OmniFs 目录表示为等价的本机盘符路径。"
    );
    Ok(PathBuf::from(plain))
}

#[derive(PartialEq, Eq)]
struct Binding {
    volume: PathBuf,
    serial: String,
    vendor: OmniTarget,
}

fn checked_binding(scope: &FreshEfiCopy<'_>, payload: &Path, vendor: &Path) -> Result<Binding> {
    let (disk, volume) = scope.check(payload)?;
    let (data, efi) = dual_layout(&disk)?;
    let data_guid = scope
        .data
        .volume_guid_root()
        .context("无法确认原数据卷标识。")?;
    ensure!(
        data.volume_guid_root().as_ref() == Some(&data_guid)
            && scope.data.offset > 0
            && data.offset == scope.data.offset
            && data.size == scope.data.size,
        "所选 U 盘的数据分区范围或卷标识已改变。"
    );
    check_efi_mount(scope.data_root, &data_guid)?;
    verify_data_volume_extent(disk.number, &data, &data_guid)?;
    verify_data_volume_extent(disk.number, &efi, &volume)?;
    let serial = native_storage_serial(&disk)?;
    let letter = efi
        .drive_letter()
        .context("OmniFs 无法核对无盘符 EFI 卷。")?;
    let output = run(command(vendor).arg("info")).context("无法读取 OmniFs 磁盘清单。")?;
    let vendor = resolve_target(&decode_output(&output.stdout), &serial, letter)?;
    // The vendor census takes time. Confirm the same Windows device and extents again.
    ensure!(
        scope.check(payload)? == (disk, volume.clone()),
        "读取 OmniFs 清单时所选 U 盘发生变化。"
    );
    Ok(Binding {
        volume,
        serial,
        vendor,
    })
}

fn recheck(
    scope: &FreshEfiCopy<'_>,
    payload: &Path,
    vendor: &Path,
    expected: &Binding,
) -> Result<()> {
    ensure!(
        checked_binding(scope, payload, vendor)? == *expected,
        "OmniFs 编号或 EFI 卷标识已改变。"
    );
    Ok(())
}

fn check_witness(path: &Path, expected: &[u8; 32]) -> Result<()> {
    ensure_not_link(path)?;
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(33).read_to_end(&mut bytes)?;
    ensure!(bytes.as_slice() == expected, "EFI 卷校验标记内容不符。");
    Ok(())
}
