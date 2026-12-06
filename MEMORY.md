# MEMORY

## 2026-12-06 — main switched from Electron to the Rust client

- The old Electron `main` was archived as `archive/electron-20261206` at
  `86bc29c659fa33d29bde27353896552e16ab8134`. That commit remains the parity
  baseline referenced by `docs/RUST-MIGRATION.md`.
- New `main` starts at root commit `26df54d` with the contents of
  `D:\Downloads\HotPE_Client-Rust-project.zip` (git archive
  `f0692abe8cedb25c2a9b747290b5e0b57eb7f277`). The archive's top-level
  `HotPE_Client-Rust/` directory was flattened into the repository root.
- The active client is Rust/Slint under `rust/`: edition 2024, minimum Rust
  1.95, Slint 1.19.1, default `native-ui` with the Skia CPU renderer; the
  `winit-software` feature is the software-renderer build.
- A cleanup commit removed the Electron/React tree (`src/`, `scripts/`), the
  Node build files (`package.json`, `bun.lock`, Forge/Vite/TS/ESLint configs)
  and the legacy `resources/tools/update/` script from `main`. The parity
  checker now reads `src/view/page/page.tsx` from
  `archive/electron-20261206` via `git show`; the legacy visual fixture takes
  `--source <archive checkout>`. `main` is Rust-only plus docs, resources and
  project instructions.
- Cross-build verified on 2026-12-06 with WSL cargo 1.98.0:
  `cargo build --locked --release --manifest-path rust/Cargo.toml
  --target x86_64-pc-windows-gnu --no-default-features --features
  winit-software`, with the mingw linker and `+crt-static`. That GNU build is
  superseded by the native MSVC build below.
- Native Windows build verified on 2026-12-06 with Rust 1.100.1 MSVC:
  `cargo build --release --manifest-path rust/Cargo.toml
  --no-default-features --features winit-software`. The software-renderer
  executable is 21,765,120 bytes sha256 `ef26f8ac…751c`; the packaged archive
  is `HotPE_Client.7z` 15,079,390 bytes sha256 `85a24a8d…1b29` with 42 verified
  members. The MSVC build dynamically links the Visual C++ runtime.
- Docs on Windows embed the system WebView2 as a child window over the client
  content area (`rust/src/docs/webview.rs`). Leaving the Docs page or showing a
  dialog/notification hides the child; returning restores the same page.
  WebView2 initialization failure opens the default browser through
  `rust/src/docs/browser.rs`; Linux opens the default browser on entering Docs.
  The separate `HotPE_Docs.exe`, the Linux WebKitGTK helper and the built-in
  offline docs page (articles, search index and native reader) were removed.
  WebView2 runs inside the elevated client, which Microsoft advises against for
  a WebView2 host; this remains a documented security limitation.
- User data stays outside Git: `resources/config.json`, `resources/files/`,
  `resources/temp/` and `out/`. The shipped tools in `resources/tools/` are
  tracked and must stay architecture-compatible (the set mixes x64 and x86
  binaries; verify before replacing one).
- Windows acceptance covers embedded WebView2, startup, writes, BCD and
  self-update. Final validation still needs a disposable Windows VM or test
  disk; no production signing key or credentials live in this repository.
