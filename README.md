# kaa

A tiny macOS-style top bar, dock and Control Centre for Windows 11.

Native Rust on Direct2D + DirectComposition with DWM acrylic blur. No webview, no
Electron, no runtime. Target: under 40 MB RAM, about 0% CPU when idle.

*kaa* is Swahili for crab: like a hermit crab, it lives on top of Windows.

## Build

```
rustup default stable-x86_64-pc-windows-gnu
cargo build --release
target\release\kaa.exe
```

Config: `%APPDATA%\kaa\config.toml` (created on first run).

See `docs/ARCHITECTURE.md`.
