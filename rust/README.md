# HotPE Client 原生 Rust 版

原生窗口和控件由 Slint 渲染。Rust 负责界面状态、资源下载、HPM、配置和 Windows 安装流程。此目录的功能对照基于旧版提交 `86bc29c`。执行计划和验收记录见 [Rust 迁移计划](../docs/RUST-MIGRATION.md)。

## 构建与运行

需要 Rust 1.95 或更新版本。Linux 构建需要 C 编译器、`pkg-config` 和 Fontconfig 开发文件。Windows 正式便携包需要 x64 MSVC Rust 工具链和 Windows SDK。

从仓库根目录运行：

```sh
cargo build --locked --manifest-path rust/Cargo.toml
cargo run --locked --manifest-path rust/Cargo.toml -- --fixture
```

`--fixture` 使用固定数据展示窗口和界面交互。正常启动从可执行文件所在的便携目录读取 `resources/`，也可通过 `--root PATH` 显式选择便携目录。

从 `86bc29c` 的 Electron 便携版迁移时，退出旧版，将 Rust 便携包解压到新目录。把旧版的 `resources/config.json`、`resources/files/` 以及有未完成模块下载时的 `resources/temp/hpm/` 复制到新目录下相同的位置，再从新目录运行 `HotPE_Client.exe`。保留旧目录即可继续运行旧版。原生自更新要求同架构的原生包和当前可执行文件所在的便携目录。 [配置和缓存对照](../docs/RUST-MIGRATION.md#对照修复)

侧栏和设置里的文档入口访问 `https://docs.hotpe.top/`，Windows 在内容区嵌入已安装的系统 WebView2。WebView2 不可用或初始化失败时，用默认浏览器打开原网址；文档内需要新窗口的 HTTP(S) 链接也交给默认浏览器。Linux 直接交给默认浏览器。客户端清单要求管理员权限，因此 WebView2 宿主也处于高完整性级别；微软建议 WebView2 宿主使用标准用户完整性，正式发布前应评估把提权操作拆到独立进程。 [文档嵌入](src/docs/webview.rs) · [浏览器回退](src/docs/browser.rs)

默认构建使用 Skia CPU。要构建仅使用 Slint 软件渲染器的原生客户端，可运行：

```sh
cargo build --locked --release --manifest-path rust/Cargo.toml --no-default-features --features winit-software
cargo run --locked --manifest-path rust/Cargo.toml --no-default-features --features winit-software -- --fixture
```

Linux 交叉构建 Windows x64 软件渲染候选版时，需要 Rust 的 `x86_64-pc-windows-gnu` 标准库，并将 `x86_64-w64-mingw32-gcc` 和 `x86_64-w64-mingw32-windres` 放入 `PATH`。

```sh
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS='-C target-feature=+crt-static' \
cargo build --locked --release --manifest-path rust/Cargo.toml --target x86_64-pc-windows-gnu \
  --no-default-features --features winit-software
```

在 Windows PowerShell 中运行 `./rust/package.ps1`，生成 `out/rust/HotPE_Client.7z` 并打印 SHA-256。便携包只包含主程序、说明和许可证；`resources/tools` 与 WebView2 加载器在构建时以 zstd 压缩 tar 嵌入可执行文件，启动时释放到 `%TEMP%\HotPE-tools-*`，正常退出时删除。加载器在 WebView 会话期间保持映射，关闭文档线程后才释放，因为 WebView2 会在环境创建后继续调用加载器导出。打包脚本按固定版本下载并校验 Microsoft SDK，也可通过 `-WebView2SdkPackage` 传入已下载的包，并把加载器路径通过 `HOTPE_WEBVIEW2_LOADER` 交给构建脚本。运行时使用 Windows 已安装的 WebView2，其临时用户数据目录 `%TEMP%\HotPE-docs-*` 也会在退出时清理。旧配置、镜像缓存和临时下载属于使用者的便携目录数据。 [SDK 摘要清单](webview2-loader.json)

用 `./rust/package.ps1 -Renderer Software -OutputDirectory out/rust-software` 可以另外生成软件渲染版便携包。

使用 Python 3.11 或更新版本对构建产物和归档执行只读验收。运行于 Linux 时，通过 `--seven-zip` 指定本机 `7zz` 的路径。

```sh
python rust/verify-release.py --exe rust/target/release/HotPE_Client.exe --archive out/rust/HotPE_Client.7z
```

验证器检查 x64 GUI PE 的权限清单、主程序图标、普通和延迟 DLL 导入、归档结构，以及程序和许可证的字节一致性。它还会从 EXE 中定位内嵌工具清单、按清单哈希核对实际 zstd 归档、解包 tar 后逐个核对成员，并与仓库已跟踪的 `resources/tools` 和固定版本 WebView2 加载器比对；归档不得包含 `resources/tools` 或 WebView2 加载器。Windows 实机验收覆盖内嵌文档、浏览器回退、启动、写盘、BCD 和更新。

## 验证

```sh
cargo fmt --manifest-path rust/Cargo.toml -- --check
cargo test --locked --manifest-path rust/Cargo.toml
cargo test --locked --manifest-path rust/Cargo.toml --no-default-features --features winit-software
python3 docs/check-rust-parity.py
rust/visual/render.sh /path/to/slint-viewer /path/to/screenshots
cargo check --locked --manifest-path rust/Cargo.toml --no-default-features --target x86_64-pc-windows-msvc --all-targets
cargo check --locked --manifest-path rust/Cargo.toml --target x86_64-pc-windows-msvc --all-targets
cargo check --locked --manifest-path rust/Cargo.toml --no-default-features --target i686-pc-windows-msvc --all-targets
cargo check --locked --manifest-path rust/Cargo.toml --no-default-features --features winit-software --target i686-pc-windows-msvc --all-targets
```

截图命令用 Slint Viewer 1.19.1 逐项渲染固定状态，验证 PNG 在 100% 和 125% 缩放下的尺寸。静态对照脚本核对旧页面、原生事件和固定状态。Windows 磁盘及引导操作的最终验收在隔离的 Windows 环境中执行。

本项目的原生 UI 使用 [Slint](https://slint.dev/)。

Windows 缺少 Segoe UI Emoji 时，首页使用随程序嵌入的三个 Noto Color Emoji 2.051 字形。子集与原字体同为 SIL Open Font License 1.1。 [字体许可证](ui/fonts/Noto-Emoji-OFL.txt)
