use std::env;
use std::fs::{self, File};
use std::io::Cursor;
use std::path::{Path, PathBuf};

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

/// Packs `resources/tools` into a deterministic tar.zst in OUT_DIR.
///
/// The client extracts this archive into a temporary directory at startup and
/// removes it on exit, so portable packages no longer ship the tools tree.
#[cfg(feature = "_ui")]
fn embed_tools() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let tools = manifest.join("../resources/tools");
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

    let mut files = Vec::new();
    collect_files(&tools, Path::new(""), &mut files);
    files.sort_by(|left, right| left.0.cmp(&right.0));
    if let Some(loader) = loader {
        files.retain(|(name, _)| name != "docs/WebView2Loader.dll");
        files.push(("docs/WebView2Loader.dll".into(), loader));
        files.sort_by(|left, right| left.0.cmp(&right.0));
    }

    let mut tar = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar);
        for (name, source) in files {
            let mut file = File::open(&source)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", source.display()));
            let size = file
                .metadata()
                .unwrap_or_else(|error| panic!("cannot stat {}: {error}", source.display()))
                .len();
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_mode(0o755);
            header.set_size(size);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            header
                .set_path(&name)
                .unwrap_or_else(|error| panic!("cannot encode tool path {name}: {error}"));
            header.set_cksum();
            builder
                .append(&header, &mut file)
                .unwrap_or_else(|error| panic!("cannot pack {name}: {error}"));
        }
        builder.finish().expect("finish tools archive");
    }

    let compressed =
        zstd::stream::encode_all(Cursor::new(tar), 10).expect("compress tools archive");
    let destination = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("tools.tar.zst");
    fs::write(&destination, compressed)
        .unwrap_or_else(|error| panic!("cannot write {}: {error}", destination.display()));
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
        let name = entry.file_name();
        let child = relative.join(&name);
        let metadata = fs::metadata(&path)
            .unwrap_or_else(|error| panic!("cannot stat {}: {error}", path.display()));
        if metadata.is_dir() {
            collect_files(root, &child, files);
        } else if metadata.is_file() {
            let name = child
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            files.push((name, path));
        }
    }
}
