# HotPE Client

HotPE 聚合客户端。当前实现为 Rust + Slint 原生界面；旧 Electron/React 版本已归档到
`archive/electron-20261206`，不再位于 `main`。

## 构建与运行

需要 Rust 1.95 或更新版本。Linux 构建还需要 C 编译器、`pkg-config` 和
Fontconfig 开发文件；Windows 便携包需要 x64 MSVC 工具链和 Windows SDK。

```sh
cargo build --locked --manifest-path rust/Cargo.toml
cargo run --locked --manifest-path rust/Cargo.toml -- --fixture
```

`--fixture` 使用固定数据运行界面。正常启动从可执行文件所在目录读取
`resources/`，也可用 `--root PATH` 指定便携目录。

## 测试

```sh
cargo fmt --manifest-path rust/Cargo.toml -- --check
cargo test --locked --manifest-path rust/Cargo.toml
cargo test --locked --manifest-path rust/Cargo.toml \
  --no-default-features --features winit-software
python3 docs/check-rust-parity.py
```

`docs/check-rust-parity.py` 从归档分支读取旧版路由基线。普通 clone 会带
`origin/archive/electron-20261206`；单分支浅克隆需要先执行：

```sh
git fetch origin archive/electron-20261206:refs/remotes/origin/archive/electron-20261206
```

## 打包

在 Windows PowerShell 中运行 `./rust/package.ps1`，生成
`out/rust/HotPE_Client.7z`。软件渲染版本使用
`./rust/package.ps1 -Renderer Software`。

## 文档

- [Rust 客户端说明](rust/README.md)
- [Rust 迁移与验收](docs/RUST-MIGRATION.md)
- [旧版界面截图夹具](rust/visual/legacy/README.md)

## 目录

| 路径 | 内容 |
|---|---|
| `rust/src/` | Rust 控制器、下载、配置和 Windows 平台操作 |
| `rust/ui/` | Slint 原生界面 |
| `rust/help/` | 内置离线帮助和搜索索引 |
| `rust/visual/` | 固定状态渲染和旧版截图对照 |
| `docs/` | 迁移验收规范和静态对照脚本 |
| `resources/tools/` | 随客户端分发的便携工具 |

`resources/config.json`、`resources/files/`、`resources/temp/` 和 `out/` 是用户数据或
构建产物，不进入 Git。

## 许可证

HotPE Client 的自编代码基于 Apache 2.0 许可证开源。
