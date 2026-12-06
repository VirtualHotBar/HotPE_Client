use anyhow::{Context, Result, ensure};
use std::collections::HashSet;
use std::num::NonZeroU32;

const MAX_INFO_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct OmniTarget {
    disk: NonZeroU32,
    partition: NonZeroU32,
}

impl OmniTarget {
    pub(super) fn directory_argument(self) -> String {
        format!("{}:{}\\", self.disk, self.partition)
    }

    pub(super) fn witness_argument(self, leaf: &str) -> Result<String> {
        let (stem, extension) = leaf.split_once('.').context("OmniFs 校验文件名无效。")?;
        ensure!(
            (1..=8).contains(&stem.len())
                && (1..=3).contains(&extension.len())
                && stem.bytes().all(|byte| byte.is_ascii_alphanumeric())
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric()),
            "OmniFs 校验文件名无效。"
        );
        let stem = stem.to_ascii_uppercase();
        let reserved_port = ["COM", "LPT"].into_iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']))
        });
        ensure!(
            !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") && !reserved_port,
            "OmniFs 校验文件名是保留的设备名。"
        );
        Ok(format!("{}{leaf}", self.directory_argument()))
    }
}

struct PartitionRow {
    target: OmniTarget,
    letter: Option<char>,
    active_fat32: bool,
}

pub(super) fn resolve_target(
    output: &str,
    storage_serial: &str,
    letter: char,
) -> Result<OmniTarget> {
    let serial = storage_serial.trim();
    ensure!(
        !serial.is_empty()
            && serial.is_ascii()
            && simple_field(serial)
            && letter.is_ascii_alphabetic(),
        "OmniFs 目标设备序列号或 EFI 盘符无效。"
    );
    ensure!(
        output.len() <= MAX_INFO_BYTES
            && output.chars().all(|character| {
                !character.is_control() || matches!(character, '\n' | '\r' | '\t')
            }),
        "OmniFs 设备清单过大或含有无效字符。"
    );
    let letter = letter.to_ascii_uppercase();
    let mut disks = HashSet::new();
    let mut partitions = HashSet::new();
    let mut letters = HashSet::new();
    let mut current_disk = None;
    let mut selected_disk = None;
    let mut selected_partition = None;

    for (index, line) in output.lines().enumerate() {
        let invalid_row = || format!("OmniFs 设备清单第 {} 行格式无效。", index + 1);
        ensure!(!line.contains('\r'), "{}", invalid_row());
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("Disk:") {
            let (disk, reported_serial) = disk_heading(line).with_context(invalid_row)?;
            ensure!(disks.insert(disk), "OmniFs 报告了重复的磁盘编号。");
            current_disk = Some(disk);
            if reported_serial == serial {
                ensure!(
                    selected_disk.replace(disk).is_none(),
                    "OmniFs 报告了重复的目标设备序列号。"
                );
            }
            continue;
        }
        let disk = current_disk.context("OmniFs 分区记录缺少磁盘标识。")?;
        if line.starts_with('(') {
            ensure!(
                matches!(
                    after_size(line),
                    Some("Unused Space" | "Unused Space Primary" | "Unused Space Logical")
                ),
                "{}",
                invalid_row()
            );
            continue;
        }

        let entry = partition_row(line).with_context(invalid_row)?;
        ensure!(
            entry.target.disk == disk,
            "OmniFs 分区记录与磁盘编号不一致。"
        );
        ensure!(
            partitions.insert(entry.target),
            "OmniFs 报告了重复的分区编号。"
        );
        if let Some(reported_letter) = entry.letter {
            ensure!(letters.insert(reported_letter), "OmniFs 报告了重复的盘符。");
            if reported_letter == letter {
                ensure!(
                    Some(disk) == selected_disk && entry.active_fat32,
                    "OmniFs 的 EFI 盘符没有指向所选磁盘的活动 FAT32 分区。"
                );
                selected_partition = Some(entry.target);
            }
        }
    }

    selected_partition.context("OmniFs 未能唯一确认所选磁盘的 FAT32 EFI 分区。")
}

fn simple_field(value: &str) -> bool {
    !value.contains(['[', ']']) && value.chars().all(|character| !character.is_control())
}

fn number(text: &str) -> Option<NonZeroU32> {
    if text.is_empty() || text.starts_with('0') || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().and_then(NonZeroU32::new)
}

fn after_size(text: &str) -> Option<&str> {
    let (size, remaining) = text.trim_start().strip_prefix('(')?.split_once(')')?;
    let size = size.trim();
    let amount = ["TB", "GB", "MB", "KB", "B"]
        .into_iter()
        .find_map(|unit| size.strip_suffix(unit))?;
    let digits = |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    let valid_amount = amount.split_once('.').map_or_else(
        || digits(amount),
        |(whole, fractional)| digits(whole) && digits(fractional),
    );
    valid_amount.then(|| remaining.trim())
}

fn disk_heading(line: &str) -> Option<(NonZeroU32, &str)> {
    let (index, rest) = line.strip_prefix("Disk: ")?.split_once(' ')?;
    let (model, serial) = after_size(rest)?.strip_prefix("M:[")?.split_once("] S:[")?;
    let serial = serial.strip_suffix(']')?.trim();
    if !simple_field(model) || !serial.is_ascii() || !simple_field(serial) {
        return None;
    }
    Some((number(index)?, serial))
}

fn partition_row(line: &str) -> Option<PartitionRow> {
    let (address, rest) = line.split_once([' ', '\t'])?;
    let (disk, partition) = address.split_once(':')?;
    let target = OmniTarget {
        disk: number(disk)?,
        partition: number(partition)?,
    };
    let mut rest = after_size(rest)?;
    let mut letter = None;
    if let Some(alias) = rest.strip_prefix('[') {
        let (path, details) = alias.split_once(']')?;
        let [drive, b':', b'\\'] = path.as_bytes() else {
            return None;
        };
        if !drive.is_ascii_alphabetic() {
            return None;
        }
        letter = Some(char::from(drive.to_ascii_uppercase()));
        rest = details.trim_start();
    }
    let active = if let Some(details) = rest.strip_prefix("Active ") {
        rest = details;
        true
    } else {
        false
    };
    rest = rest.strip_prefix("Volume ")?;
    let (file_system, tail) = rest.split_once(' ').unwrap_or((rest, ""));
    if file_system.is_empty()
        || !file_system
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'/')
        || !partition_trailer(tail)
    {
        return None;
    }
    Some(PartitionRow {
        target,
        letter,
        active_fat32: active && file_system == "FAT32",
    })
}

fn partition_trailer(tail: &str) -> bool {
    let mut tail = tail.trim_start();
    if let Some(label) = tail
        .strip_prefix("l:[")
        .or_else(|| tail.strip_prefix("L:["))
    {
        let Some((label, next)) = label.split_once(']') else {
            return false;
        };
        if !simple_field(label) {
            return false;
        }
        tail = next.trim_start();
    }
    matches!(
        tail,
        "" | "Removable Drive" | "Fixed Drive" | "Primary" | "Logical"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = concat!(
        "Disk: 1 (3GB) M:[QEMU QEMU HARDDISK 2.5+] S:[HPQABOOT01]\r\n",
        "          (     1MB) Unused Space\r\n",
        "  1:1 (     2GB) [D:\\] Volume NTFS/HPFS Removable Drive\r\n",
        "  1:2 (     1GB) [C:\\] Active Volume FAT32 l:[EFI] Removable Drive\r\n",
        "Disk: 2 (512MB) M:[QEMU QEMU HARDDISK 2.5+] S:[HPQATOOLS01]\r\n",
        "  2:1 (511MB) [E:\\] Volume FAT32 l:[HPAPPWORK] Removable Drive\r\n",
        "Disk: 3 (1.5GB) M:[QEMU QEMU HARDDISK 2.5+] S:[HPQALEGACYDECOY01]\r\n",
        "  3:1 (511MB) [F:\\] Volume NTFS/HPFS l:[HotPE工具箱] Removable Drive\r\n",
        "  3:2 (1GB) [G:\\] Active Volume FAT32 l:[EFI] Removable Drive\r\n",
        "Disk: 4 (1.5GB) M:[QEMU QEMU HARDDISK 2.5+] S:[HPQALEGACYAPP01]\r\n",
        "  4:1 (511MB) [H:\\] Volume NTFS/HPFS Removable Drive\r\n",
        "  4:2 (1GB) [I:\\] Active Volume FAT32 l:[EFI] Removable Drive\r\n",
        "          (2MB) Unused Space\r\n",
    );

    #[test]
    fn maps_live_serial_and_letter_to_the_vendor_pair_not_the_windows_number() {
        let target = resolve_target(INFO, "HPQALEGACYAPP01", 'i').unwrap();
        assert_eq!(target.directory_argument(), "4:2\\");
        assert_eq!(
            target.witness_argument("OW8712C8.DAT").unwrap(),
            "4:2\\OW8712C8.DAT"
        );
        assert!(resolve_target(INFO, "HPQALEGACYAPP01", 'G').is_err());
        assert!(resolve_target(INFO, "HPQALEGACYAPP0", 'I').is_err());
        assert!(resolve_target(INFO, "hpqalegacyapp01", 'I').is_err());
    }

    #[test]
    fn rejects_incomplete_malformed_and_ambiguous_inventory_records() {
        let partition = "  4:2 (1GB) [I:\\] Active Volume FAT32 l:[EFI] Removable Drive\r\n";
        for changed in [
            INFO.replace("S:[HPQALEGACYDECOY01]", "S:[HPQALEGACYAPP01]"),
            INFO.replace("[G:\\]", "[I:\\]"),
            INFO.replace("Disk: 4", "Disk: 3"),
            INFO.replace("4:2", "3:2"),
            INFO.replace("4:2", "4:02"),
            INFO.replace("S:[HPQALEGACYAPP01]", "S:[HPQALEGACYAPP01"),
            INFO.replace(partition, &format!("{partition}{partition}")),
            INFO.replace(
                partition,
                "  4:2 (1GB) Active Volume FAT32 l:[EFI] Removable Drive\r\n",
            ),
            INFO.replace(
                partition,
                "  4:2 (1GB) [I:\\] Volume FAT32 Removable Drive\r\n",
            ),
            INFO.replace(
                partition,
                "  4:2 (1GB) [I:\\] Active Volume NTFS/HPFS Removable Drive\r\n",
            ),
            INFO.replace(
                partition,
                "  4:2 (1GB) [I:\\] Active Volume FAT32 l:[EFI] [G:\\]\r\n",
            ),
            INFO.replace(partition, ""),
            format!("{INFO}\0"),
            " ".repeat(MAX_INFO_BYTES + 1),
        ] {
            assert!(resolve_target(&changed, "HPQALEGACYAPP01", 'I').is_err());
        }
    }

    #[test]
    fn witness_argument_does_not_accept_a_path_or_device_name() {
        let target = resolve_target(INFO, "HPQALEGACYAPP01", 'I').unwrap();
        for leaf in [
            "..\\A.DAT",
            "A:.DAT",
            "A..DAT",
            "CON.DAT",
            "com1.txt",
            "a b.dat",
            "例.DAT",
        ] {
            assert!(target.witness_argument(leaf).is_err(), "{leaf}");
        }
    }
}
