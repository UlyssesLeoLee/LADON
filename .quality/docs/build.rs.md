# Technical Design: `build.rs`

Source: `build.rs`

Source-SHA256: `4559c2a813aff08e1383aefd328c440c73313331d05e3f48414e31dcacbfb1e7`

## Responsibility

`build.rs` compiles `native/shell_menu.cpp` into `ladon_shell_bridge` with UTF-8 source/execution encoding (`/utf-8` on MSVC) and Windows libraries (`shell32`, `ole32`, `user32`, `uuid`), and invokes `rc_tool::compile_icon_if_windows()` so `ladon.exe` embeds `logo/platform/windows/LADON_Explorer.ico`. The native bridge is compiled and the libraries are linked only when `CARGO_CFG_TARGET_OS` is `windows` (the target, not the host that runs the script), matching `rc_tool::compile_icon_with_env`. The script always prints `cargo:rerun-if-changed` for `build.rs`, `build/rc_tool.rs` and `native/shell_menu.cpp`; because declared inputs replace Cargo's default package scan, these lines make an edit to the C++ bridge rebuild it.

## Dependencies

- `cc` build-dependency (`Cargo.toml`)
- `#[path = "build/rc_tool.rs"] mod rc_tool;` (std-only)
