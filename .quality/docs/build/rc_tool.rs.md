# Technical Design: `build/rc_tool.rs`

Source: `build/rc_tool.rs`

Source-SHA256: `40bd47a4713d5dd816eb12fb7084202d51c9df72d3142872dbef06d66ecc12b1`

## Responsibility

`build/rc_tool.rs` is the zero-dependency Windows icon resource compiler helper shared by `build.rs` and `ui-prototype/build.rs` via `#[path]`. On Windows targets it discovers a native resource compiler (`RC` -> `PATH rc.exe` -> highest `%ProgramFiles(x86)%\Windows Kits\10\bin\<ver>\x64\rc.exe` -> `windres`/`llvm-windres`/`x86_64-w64-mingw32-windres` on `PATH`), generates `ladon_icon.rc` pointing to `logo/platform/windows/LADON_Explorer.ico`, compiles it to `.res` or COFF `.o`, and emits `cargo:rustc-link-arg-bins` plus `cargo:rerun-if-changed`. When no compiler is present or compilation fails, it emits `cargo:warning` instead of breaking the build.

## Public Contract

- `CompilerKind` (`WindowsRc`, `Windres`) and `DiscoveredCompiler { kind, path }`.
- `find_resource_compiler`, `resolve_icon_path`, `parse_sdk_version`, `normalize_rc_icon_path`, `format_rc_content`, `compile_icon_resource`, `build_cargo_directives`, and `compile_icon_if_windows`.
