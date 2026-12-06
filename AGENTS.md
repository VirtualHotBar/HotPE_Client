# AGENTS.md

## Project

HotPE_Client is the aggregate client for HotPE. The active implementation is
the native Rust/Slint client under `rust/`. The Electron/TypeScript tree under
`src/` is the legacy parity reference; do not add new Electron features.

The acceptance baseline for the migration is the old Electron main at
`86bc29c` (also archived as `archive/electron-20261206`). Behaviour, routes,
user data and Windows operations are specified in
[`docs/RUST-MIGRATION.md`](docs/RUST-MIGRATION.md).

## Commands

Run from the repository root unless noted.

```sh
# Rust build and fixture run
cargo build --locked --manifest-path rust/Cargo.toml
cargo run --locked --manifest-path rust/Cargo.toml -- --fixture

# Format and tests
cargo fmt --manifest-path rust/Cargo.toml -- --check
cargo test --locked --manifest-path rust/Cargo.toml
cargo test --locked --manifest-path rust/Cargo.toml \
  --no-default-features --features winit-software

# Static parity check
python3 docs/check-rust-parity.py

# Windows portable package (PowerShell)
./rust/package.ps1
```

The default native build uses Slint with the Skia CPU renderer. The
`winit-software` feature builds the Slint software renderer only. Windows
packaging requires an x64 MSVC Rust toolchain, Windows SDK and WebView2; see
[`rust/README.md`](rust/README.md) and [`rust/package.ps1`](rust/package.ps1).

Legacy Electron commands are kept only for visual and behavioural comparison:

```sh
bun run start
bun run make
```

## Layout

| Path | Content |
|---|---|
| `rust/src/` | Rust controller, local state, online updates, Windows platform operations |
| `rust/ui/` | Slint native UI |
| `rust/help/` | Embedded offline help content and search index |
| `rust/visual/` | Fixture rendering and legacy screenshot comparison |
| `docs/` | Rust migration acceptance spec and parity checker |
| `src/` | Legacy Electron/React implementation (reference only) |
| `resources/tools/` | Shipped portable tools; keep versions and architecture consistent |

## Rules

- Preserve compatibility with the old portable directory: `resources/config.json`,
  `resources/files/pe`, `resources/files/client`, `resources/temp` and
  `HotProgMods/*.HPM`. User data and caches stay gitignored.
- Keep Rust behaviour aligned with the old Electron flows in
  `docs/RUST-MIGRATION.md`; when they differ, record the decision there or in
  `MEMORY.md`.
- Do not commit `resources/config.json`, `resources/files/`, `resources/temp`,
  `out/`, `node_modules/` or `.env` files.
- Never commit credentials, tokens or signing material. The client reads
  server settings from the user's portable config at runtime.
- Validate Windows filesystem, disk, BCD and USB changes in a disposable VM or
  physical test disk. Do not test destructive operations on the host system.
- Keep code, comments and commit messages in English unless the file is
  user-facing Chinese content.
