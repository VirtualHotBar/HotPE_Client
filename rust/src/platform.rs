#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod windows;

use crate::local::LocalPaths;
use anyhow::Result;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Firmware {
    Uefi,
    Legacy,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub struct Inventory {
    pub drives: Vec<Drive>,
    pub installations: Vec<Drive>,
    pub firmware: Firmware,
    pub system_root: Option<PathBuf>,
}

impl Inventory {
    pub fn system_drive(&self) -> Option<&Drive> {
        let root = self.system_root.as_ref()?;
        self.installations
            .iter()
            .find(|drive| drive.is_system && drive.root.as_ref() == Some(root))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Drive {
    /// Selection ID for a disk or, when listed as an installation, its volume.
    pub id: String,
    /// Selection ID for the underlying physical disk, shared by its volumes.
    pub disk_id: String,
    /// Hardware identity, independent of the disk number assigned by Windows.
    pub hardware_identity: Option<String>,
    pub disk_number: u32,
    pub name: String,
    pub size_bytes: u64,
    pub size_label: String,
    pub is_usb: bool,
    pub is_system: bool,
    pub identity_verified: bool,
    /// The last inventory could not authorize a USB disk change.
    pub usb_write_blocked: bool,
    /// Drive-letter roots in Windows partition order.
    pub mounted_roots: Vec<PathBuf>,
    pub root: Option<PathBuf>,
    /// Stable Windows volume root for a recognized installation, if reported consistently.
    pub volume_guid_root: Option<PathBuf>,
    pub pe_version: Option<String>,
}

impl Drive {
    pub fn same_physical_disk(&self, other: &Self) -> bool {
        match (&self.hardware_identity, &other.hardware_identity) {
            (Some(left), Some(right)) => left == right,
            _ => !self.disk_id.is_empty() && self.disk_id == other.disk_id,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    InstallSystem,
    UpdateSystem,
    UninstallSystem,
    InstallUsb,
    UpdateUsb,
    RestoreUsb,
    SetBootWait(u16),
}

/// Reads storage metadata and HotPE markers without making disk changes.
pub fn probe(paths: &LocalPaths) -> Result<Inventory> {
    #[cfg(windows)]
    {
        windows::probe(paths)
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
        Ok(Inventory::default())
    }
}

/// Applies a confirmed operation. USB operations require the exact opaque
/// selection from the last inventory, so a reused disk number is insufficient.
pub fn perform(
    paths: &LocalPaths,
    action: Operation,
    selected_id: Option<&str>,
    image: Option<&Path>,
    notify: impl FnMut(i32, &str),
) -> Result<()> {
    #[cfg(windows)]
    {
        windows::perform(paths, action, selected_id, image, notify)
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, action, selected_id, image, notify);
        anyhow::bail!("此操作需要在 Windows 上运行。")
    }
}
