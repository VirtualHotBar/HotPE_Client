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
  `winit-software` feature is the software-renderer build. The Electron tree
  under `src/` is retained for parity comparison only.
- User data stays outside Git: `resources/config.json`, `resources/files/`,
  `resources/temp/` and `out/`. The shipped tools in `resources/tools/` are
  tracked and must stay architecture-compatible (the set mixes x64 and x86
  binaries; verify before replacing one).
- Windows acceptance covers document window/WebView2 fallback, startup,
  writes, BCD and self-update. Final validation still needs a disposable
  Windows VM or test disk; no production signing key or credentials live in
  this repository.
