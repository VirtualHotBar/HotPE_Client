use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

const REQUIRED_TOOLS: [&str; 9] = [
    "7z/7z.dll",
    "7z/7z.exe",
    "aria2c.exe",
    "BOOTICE.exe",
    "BootMode.exe",
    "fbplus.exe",
    "OmniFs.exe",
    "PACMDforUSB/PartAssist.exe",
    "PECMD.EXE",
];

const MANIFEST_PREFIX: &str = "HOTPE-TOOLS-MANIFEST-V1\n";

fn main() {
    #[cfg(feature = "_ui")]
    compile_native_ui();
}

#[cfg(feature = "_ui")]
fn compile_native_ui() {
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config)
        .expect("compile HotPE Client native interface");

    let windows_target = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let gnu_target = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu");
    if windows_target && (cfg!(windows) || gnu_target) {
        println!("cargo:rerun-if-changed=windows.rc");
        println!("cargo:rerun-if-changed=windows.manifest");
        println!("cargo:rerun-if-changed=../logo.ico");
        embed_resource::compile_for("windows.rc", ["HotPE_Client"], embed_resource::NONE)
            .manifest_required()
            .expect("compile Windows application resources");
    }
    if windows_target {
        embed_tools();
    }
}

/// Packs `resources/tools` into a deterministic tar.zst in OUT_DIR and records every member
/// hash in a manifest embedded in the executable for release verification.
#[cfg(feature = "_ui")]
fn embed_tools() {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let tools = manifest_dir.join("../resources/tools");
    assert!(
        tools.is_dir(),
        "missing tool input directory: {}",
        tools.display()
    );
    println!("cargo:rerun-if-changed={}", tools.display());
    println!("cargo:rerun-if-env-changed=HOTPE_WEBVIEW2_LOADER");

    let loader = match env::var_os("HOTPE_WEBVIEW2_LOADER") {
        Some(path) => {
            let path = PathBuf::from(path);
            assert!(
                path.is_file(),
                "missing WebView2 loader: {}",
                path.display()
            );
            println!("cargo:rerun-if-changed={}", path.display());
            Some(path)
        }
        None => {
            let path = tools.join("docs/WebView2Loader.dll");
            path.is_file().then(|| {
                println!("cargo:rerun-if-changed={}", path.display());
                path
            })
        }
    };

    let profile = env::var("PROFILE").unwrap_or_default();
    let msvc_release =
        profile == "release" && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if loader.is_none()
        && msvc_release
        && env::var_os("HOTPE_ALLOW_MISSING_WEBVIEW2_LOADER").is_none()
    {
        panic!(
            "HOTPE_WEBVIEW2_LOADER is required for MSVC release builds; use rust/package.ps1 \
             or set it to the pinned WebView2Loader.dll"
        );
    }

    let mut files = Vec::new();
    collect_files(&tools, Path::new(""), &mut files);
    if let Some(loader) = loader {
        files.retain(|(name, _)| name != "docs/WebView2Loader.dll");
        files.push(("docs/WebView2Loader.dll".into(), loader));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut seen = HashSet::new();
    for (name, _) in &files {
        assert!(
            seen.insert(name.to_ascii_lowercase()),
            "duplicate tool path (case-insensitive): {name}"
        );
        assert!(
            name.len() <= 200,
            "tool path is too long for the archive: {name}"
        );
    }
    for required in REQUIRED_TOOLS {
        assert!(
            files.iter().any(|(name, _)| name == required),
            "missing required tool: {required}"
        );
    }

    let mut tar = Vec::new();
    let mut records = Vec::new();
    let mut loader_sha256 = None;
    {
        let mut builder = tar::Builder::new(&mut tar);
        for (name, source) in files {
            let data = fs::read(&source)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", source.display()));
            let digest = format!("{:x}", Sha256::digest(&data));
            if name == "docs/WebView2Loader.dll" {
                loader_sha256 = Some(digest.clone());
            }
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_mode(0o755);
            header.set_size(data.len() as u64);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            header
                .set_path(&name)
                .unwrap_or_else(|error| panic!("cannot encode tool path {name}: {error}"));
            header.set_cksum();
            builder
                .append(&header, data.as_slice())
                .unwrap_or_else(|error| panic!("cannot pack {name}: {error}"));
            records.push(FileRecord {
                path: name,
                size: data.len() as u64,
                sha256: digest,
            });
        }
        builder.finish().expect("finish tools archive");
    }

    let compressed =
        zstd::stream::encode_all(Cursor::new(tar), 10).expect("compress tools archive");
    let archive_sha256 = format!("{:x}", Sha256::digest(&compressed));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let destination = out_dir.join("tools.tar.zst");
    fs::write(&destination, &compressed)
        .unwrap_or_else(|error| panic!("cannot write {}: {error}", destination.display()));

    let manifest = ToolsManifest {
        format: 1,
        archive_size: compressed.len() as u64,
        archive_sha256,
        loader_sha256,
        files: records,
    };
    let mut manifest_bytes = MANIFEST_PREFIX.as_bytes().to_vec();
    manifest_bytes.extend(serde_json::to_vec(&manifest).expect("serialize tools manifest"));
    manifest_bytes.push(b'\n');
    let manifest_path = out_dir.join("tools-manifest.json");
    fs::write(&manifest_path, manifest_bytes)
        .unwrap_or_else(|error| panic!("cannot write {}: {error}", manifest_path.display()));
}

#[cfg(feature = "_ui")]
#[derive(serde::Serialize)]
struct ToolsManifest {
    format: u32,
    archive_size: u64,
    archive_sha256: String,
    loader_sha256: Option<String>,
    files: Vec<FileRecord>,
}

#[cfg(feature = "_ui")]
#[derive(serde::Serialize)]
struct FileRecord {
    path: String,
    size: u64,
    sha256: String,
}

#[cfg(feature = "_ui")]
fn collect_files(root: &Path, relative: &Path, files: &mut Vec<(String, PathBuf)>) {
    let directory = root.join(relative);
    let entries = fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()));
    for entry in entries {
        let entry =
            entry.unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()));
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .unwrap_or_else(|error| panic!("cannot stat {}: {error}", path.display()));
        assert!(
            !metadata.file_type().is_symlink(),
            "tool tree must not contain links: {}",
            path.display()
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            assert!(
                metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "tool tree must not contain reparse points: {}",
                path.display()
            );
        }
        let name = entry.file_name();
        let child = relative.join(&name);
        if metadata.is_dir() {
            collect_files(root, &child, files);
        } else if metadata.is_file() {
            let Some(name) = child.to_str() else {
                panic!("tool path is not valid UTF-8: {}", path.display());
            };
            files.push((name.replace('\\', "/"), path));
        }
    }
}
