use super::ensure_not_link;
#[cfg(windows)]
use anyhow::ensure;
use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(windows)]
pub(super) const DATA_DOS_ATTRIBUTES: u32 = {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_SYSTEM,
    };
    FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM
};

pub(super) struct DataEntryMetadata {
    relative: PathBuf,
    modified: std::time::SystemTime,
    #[cfg(windows)]
    dos_attributes: u32,
}

impl DataEntryMetadata {
    pub(super) fn capture(root: &Path, path: &Path, entries: &mut Vec<Self>) -> Result<()> {
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;

        ensure_not_link(path)?;
        let info = fs::metadata(path)?;
        if info.is_dir() {
            for child in fs::read_dir(path)? {
                Self::capture(root, &child?.path(), entries)?;
            }
        }
        // Restore directories after their children so writes do not reset their timestamps.
        entries.push(Self {
            relative: path.strip_prefix(root)?.to_owned(),
            modified: info.modified()?,
            #[cfg(windows)]
            dos_attributes: info.file_attributes() & DATA_DOS_ATTRIBUTES,
        });
        Ok(())
    }

    pub(super) fn restore(&self, root: &Path) -> Result<()> {
        (|| {
            let mut path = root.to_owned();
            for component in self.relative.components() {
                path.push(component);
                ensure_not_link(&path)?;
            }
            self.apply(&path)
        })()
        .with_context(|| format!("无法还原 HotPE 文件属性 {:?}", root.join(&self.relative)))
    }

    #[cfg(not(windows))]
    fn apply(&self, path: &Path) -> Result<()> {
        fs::File::open(path)?.set_times(fs::FileTimes::new().set_modified(self.modified))?;
        Ok(())
    }

    #[cfg(windows)]
    fn apply(&self, path: &Path) -> Result<()> {
        use std::os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_WRITE_ATTRIBUTES, FileBasicInfo, SetFileInformationByHandle,
        };

        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let attributes = file.metadata()?.file_attributes();
        ensure!(
            attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "不写入重解析点 {path:?}。"
        );
        file.set_times(fs::FileTimes::new().set_modified(self.modified))?;
        if file.metadata()?.file_attributes() & DATA_DOS_ATTRIBUTES != self.dos_attributes {
            let info = FILE_BASIC_INFO {
                FileAttributes: if self.dos_attributes == 0 {
                    FILE_ATTRIBUTE_NORMAL
                } else {
                    self.dos_attributes
                },
                ..Default::default()
            };
            // Both calls act on the same exclusive handle without following a reparse point.
            let updated = unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FileBasicInfo,
                    std::ptr::from_ref(&info).cast(),
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                )
            };
            if updated == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            ensure!(
                file.metadata()?.file_attributes() & DATA_DOS_ATTRIBUTES == self.dos_attributes,
                "无法验证已还原的文件属性 {path:?}。"
            );
        }
        Ok(())
    }
}
