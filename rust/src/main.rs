#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![allow(non_snake_case)] // Preserve the legacy portable executable name.

mod controller;
mod docs;
#[cfg(windows)]
mod tools;
mod window_frame;

use hotpe_client::{local, online, platform};

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use slint::{ComponentHandle, Image, SharedPixelBuffer};

slint::include_modules!();

fn main() {
    // The updater sets this to a marker path and suppresses the blocking error dialog so a
    // failed startup exits promptly with a non-zero status instead of looking alive.
    let probe = std::env::var_os("HOTPE_STARTUP_PROBE").map(PathBuf::from);
    if let Err(error) = run(probe.as_deref()) {
        eprintln!("{error:#}");
        #[cfg(windows)]
        if probe.is_none() {
            rfd::MessageDialog::new()
                .set_title("HotPE Client")
                .set_description(format!("{error:#}"))
                .set_level(rfd::MessageLevel::Error)
                .show();
        }
        std::process::exit(1);
    }
}

fn run(probe: Option<&Path>) -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut root = None;
    let mut fixture = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--root") => {
                root = Some(PathBuf::from(args.next().context("--root needs a path")?));
            }
            Some("--fixture") => fixture = true,
            Some("--apply-update") => {
                let root = PathBuf::from(args.next().context("missing application directory")?);
                let stage = PathBuf::from(args.next().context("missing update stage")?);
                let pid = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .context("missing previous process ID")?
                    .parse()
                    .context("invalid previous process ID")?;
                anyhow::ensure!(args.next().is_none(), "unexpected update argument");
                return online::apply_update(&root, &stage, pid);
            }
            Some("--help" | "-h") => {
                println!("HotPE_Client [--root PATH] [--fixture]");
                return Ok(());
            }
            _ => bail!("unknown argument: {}", arg.to_string_lossy()),
        }
    }

    let root = root.map_or_else(default_root, Ok)?;
    let root = root.canonicalize().context("无法打开客户端目录")?;
    #[cfg(windows)]
    let cleanup_root = root.clone();
    #[cfg(windows)]
    let tools_dir = if fixture {
        None
    } else {
        tools::cleanup_stale();
        match tools::ToolsDir::extract() {
            Ok(tools) => Some(tools),
            Err(error) => {
                let legacy = root.join("resources/tools");
                if tools::is_toolset(&legacy) {
                    eprintln!("无法释放内置工具，继续使用旧版工具目录: {error:#}");
                    None
                } else {
                    return Err(error).context("无法准备内置工具");
                }
            }
        }
    };
    #[cfg(windows)]
    let tools_path = tools_dir.as_ref().map_or_else(
        || root.join("resources/tools"),
        |tools| tools.path().to_owned(),
    );
    #[cfg(windows)]
    let (font_family, emoji_family) = windows_ui_fonts()?;
    let window = AppWindow::new().context("无法创建 HotPE Client 窗口")?;
    window_frame::install_resize_frame(&window);
    #[cfg(windows)]
    {
        window.set_ui_font_family(font_family.into());
        window.set_home_emoji_font_family(emoji_family.into());
    }
    #[cfg(windows)]
    let controller = Rc::new(RefCell::new(controller::Controller::new_with_tools(
        root,
        fixture,
        tools_path.clone(),
    )?));
    #[cfg(not(windows))]
    let controller = Rc::new(RefCell::new(controller::Controller::new(root, fixture)?));

    let weak_window = window.as_weak();
    let action_state = Rc::clone(&controller);
    window.on_action(move |action, value| {
        if let Some(window) = weak_window.upgrade() {
            action_state.borrow_mut().action(&window, &action, &value);
        }
    });
    window.on_rotate_wallpaper_left(rotate_wallpaper_left);
    let weak_window = window.as_weak();
    let close_state = Rc::clone(&controller);
    window.window().on_close_requested(move || {
        if let Some(window) = weak_window.upgrade()
            && !close_state.borrow_mut().close(&window)
        {
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        slint::CloseRequestResponse::HideWindow
    });

    let timer = slint::Timer::default();
    let weak_window = window.as_weak();
    let event_state = Rc::clone(&controller);
    #[cfg(windows)]
    let docs_view = Rc::new(RefCell::new(docs::DocsWebView::new(
        fixture,
        tools_path.join("docs").join("WebView2Loader.dll"),
    )));
    #[cfg(windows)]
    let docs_tick = Rc::clone(&docs_view);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(60),
        move || {
            if let Some(window) = weak_window.upgrade() {
                event_state.borrow_mut().tick(&window);
                #[cfg(windows)]
                docs_tick.borrow_mut().sync(&window);
            }
        },
    );

    controller.borrow_mut().start(&window);
    #[cfg(windows)]
    if !fixture {
        if tools_dir.is_some() {
            let root = cleanup_root.clone();
            std::thread::spawn(move || tools::cleanup_legacy_tools(&root));
        }
        let root = cleanup_root;
        std::thread::spawn(move || online::cleanup_update_stages(&root));
    }
    if let Some(probe) = probe {
        window.show().context("无法显示 HotPE Client 窗口")?;
        std::fs::write(probe, b"ready").context("无法写入启动完成标记")?;
    }
    let result = window.run().context("HotPE Client 界面运行失败");
    #[cfg(windows)]
    {
        docs_view.borrow_mut().shutdown();
        if let Some(tools) = tools_dir {
            tools.cleanup();
        }
    }
    result
}

#[cfg(windows)]
fn windows_ui_fonts() -> Result<(&'static str, &'static str)> {
    use slint::fontique_012::{fontique, set_shared_collection};

    let mut fonts = fontique::Collection::new(fontique::CollectionOptions::default());
    let family = if fonts.family_id("Microsoft YaHei").is_some() {
        "Microsoft YaHei"
    } else {
        "HarmonyOS Sans"
    };
    let system_emoji_available = fonts.family_id("Segoe UI Emoji").is_some();
    let emoji_family = if system_emoji_available {
        "Segoe UI Emoji"
    } else {
        "HotPE Emoji Fallback"
    };
    let generic_families = [
        fontique::GenericFamily::SystemUi,
        fontique::GenericFamily::SansSerif,
    ];
    let generic_fallback_needed = generic_families
        .iter()
        .all(|&generic| fonts.generic_families(generic).next().is_none());
    if generic_fallback_needed {
        // Slint also needs a generic fallback for text requesting an absent family, such as emoji.
        let bundled_font: &'static [u8] = include_bytes!("../ui/fonts/HarmonyOS_Sans_Regular.ttf");
        let registered =
            fonts.register_fonts(fontique::Blob::new(std::sync::Arc::new(bundled_font)), None);
        anyhow::ensure!(!registered.is_empty(), "无法加载内置字体");
        for generic in generic_families {
            fonts.append_generic_families(generic, registered.iter().map(|(id, _)| *id));
        }
    }
    if !system_emoji_available {
        let bundled_emoji: &'static [u8] = include_bytes!("../ui/fonts/HotPEEmojiFallback.ttf");
        let registered = fonts.register_fonts(
            fontique::Blob::new(std::sync::Arc::new(bundled_emoji)),
            None,
        );
        anyhow::ensure!(!registered.is_empty(), "无法加载内置表情字体");
    }
    if generic_fallback_needed || !system_emoji_available {
        set_shared_collection(fonts).context("无法配置 Windows 字体回退")?;
    }
    Ok((family, emoji_family))
}

fn rotate_wallpaper_left(image: Image) -> Image {
    if let Some(pixels) = image.to_rgb8() {
        return Image::from_rgb8(rotate_pixels_left(&pixels));
    }
    image
        .to_rgba8()
        .map(|pixels| Image::from_rgba8(rotate_pixels_left(&pixels)))
        .unwrap_or_default()
}

fn rotate_pixels_left<Pixel: Copy + Default>(
    source: &SharedPixelBuffer<Pixel>,
) -> SharedPixelBuffer<Pixel> {
    let width = source.width() as usize;
    let height = source.height() as usize;
    let mut rotated = SharedPixelBuffer::new(source.height(), source.width());
    let destination = rotated.make_mut_slice();
    if width > 0 {
        for (y, row) in source.as_slice().chunks_exact(width).enumerate() {
            for (x, &pixel) in row.iter().enumerate() {
                destination[(width - 1 - x) * height + y] = pixel;
            }
        }
    }
    rotated
}

fn default_root() -> Result<PathBuf> {
    let executable = std::env::current_exe()?;
    let current = std::env::current_dir()?;
    Ok(root_for(&executable, &current))
}

fn root_for(executable: &Path, current: &Path) -> PathBuf {
    let portable = executable.parent().unwrap_or(Path::new("."));
    if portable.join("resources").is_dir() {
        return portable.to_owned();
    }
    // Ancestor discovery exists only for `cargo run` under rust/target/{debug,release}. Installed
    // clients must not inherit a parent directory that happens to contain resources/tools.
    let development_build = executable
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("target"));
    if development_build {
        for candidate in current.ancestors() {
            if executable.starts_with(candidate.join("rust/target"))
                && candidate.join(Path::new("rust/Cargo.toml")).is_file()
                && candidate.join(Path::new("resources/tools")).is_dir()
            {
                return candidate.to_owned();
            }
        }
    }
    portable.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::{Rgb8Pixel, Rgba8Pixel};

    #[test]
    fn installed_root_does_not_inherit_a_parent_tools_directory() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let install = temporary.path().join("install");
        let executable = install.join("HotPE_Client.exe");
        std::fs::create_dir_all(&install)?;
        std::fs::create_dir_all(temporary.path().join("resources/tools"))?;
        assert_eq!(root_for(&executable, &install), install);
        Ok(())
    }

    #[test]
    fn development_root_uses_the_repository_ancestor() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let repository = temporary.path().join("repository");
        let build = repository.join("rust/target/release");
        let executable = build.join("HotPE_Client.exe");
        std::fs::create_dir_all(&build)?;
        std::fs::create_dir_all(repository.join("rust"))?;
        std::fs::write(repository.join("rust/Cargo.toml"), b"[package]\n")?;
        std::fs::create_dir_all(repository.join("resources/tools"))?;
        assert_eq!(root_for(&executable, &repository.join("rust")), repository);
        Ok(())
    }

    #[test]
    fn installed_target_named_directory_does_not_inherit_a_parent_tools_directory() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let executable = temporary.path().join("target/release/HotPE_Client.exe");
        std::fs::create_dir_all(executable.parent().unwrap())?;
        std::fs::create_dir_all(temporary.path().join("rust"))?;
        std::fs::write(temporary.path().join("rust/Cargo.toml"), b"[package]\n")?;
        std::fs::create_dir_all(temporary.path().join("resources/tools"))?;
        assert_eq!(
            root_for(&executable, temporary.path()),
            executable.parent().unwrap()
        );
        Ok(())
    }

    #[test]
    fn wallpaper_rotation_preserves_pixels_alpha_and_original_orientation() {
        let pixels = [
            Rgba8Pixel::new(1, 2, 3, 4),
            Rgba8Pixel::new(5, 6, 7, 8),
            Rgba8Pixel::new(9, 10, 11, 12),
            Rgba8Pixel::new(13, 14, 15, 16),
            Rgba8Pixel::new(17, 18, 19, 20),
            Rgba8Pixel::new(21, 22, 23, 24),
        ];
        let mut buffer = SharedPixelBuffer::new(3, 2);
        buffer.make_mut_slice().copy_from_slice(&pixels);
        let original = Image::from_rgba8(buffer);
        let mut rotated = rotate_wallpaper_left(original.clone());
        let result = rotated.to_rgba8().unwrap();
        assert_eq!((result.width(), result.height()), (2, 3));
        assert_eq!(
            result.as_slice(),
            [
                pixels[2], pixels[5], pixels[1], pixels[4], pixels[0], pixels[3]
            ]
        );
        for _ in 0..3 {
            rotated = rotate_wallpaper_left(rotated);
        }
        assert_eq!(rotated.size(), original.size());
        assert_eq!(rotated.to_rgba8().unwrap().as_slice(), pixels);
        assert_eq!(original.to_rgba8().unwrap().as_slice(), pixels);
    }

    #[test]
    fn opaque_wallpaper_rotation_keeps_rgb_storage() {
        let left = Rgb8Pixel::new(20, 30, 40);
        let right = Rgb8Pixel::new(100, 110, 120);
        let mut buffer = SharedPixelBuffer::new(2, 1);
        buffer.make_mut_slice().copy_from_slice(&[left, right]);
        let original = Image::from_rgb8(buffer);
        let result = rotate_wallpaper_left(original).to_rgb8().unwrap();
        assert_eq!((result.width(), result.height()), (1, 2));
        assert_eq!(result.as_slice(), [right, left]);
    }
}
