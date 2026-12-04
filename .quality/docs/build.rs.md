# Technical Design: `build.rs`

Source: `build.rs`

Source-SHA256: `4559c2a813aff08e1383aefd328c440c73313331d05e3f48414e31dcacbfb1e7`

## Responsibility

`build.rs` compiles `native/shell_menu.cpp` into `ladon_shell_bridge` with UTF-8 source/execution encoding (`/utf-8` on MSVC) and Windows libraries (`shell32`, `ole32`, `user32`, `uuid`), and invokes `rc_tool::compile_icon_if_windows()` so `ladon.exe` embeds `logo/platform/windows/LADON_Explorer.ico`.

## Dependencies

- `cc` build-dependency (`Cargo.toml`)
- `#[path = "build/rc_tool.rs"] mod rc_tool;` (std-only)
