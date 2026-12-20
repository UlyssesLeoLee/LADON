# Technical Design: `ui-prototype/build.rs`

Source: `ui-prototype/build.rs`

Source-SHA256: `667cf8062e010df419776ac70e6c8eb30265a35f3d1248e6c1ef088971781e53`

## Responsibility

`ui-prototype/build.rs` embeds `../logo/platform/windows/LADON_Explorer.ico` into `ladon-gui.exe` on Windows targets via `#[path = "../build/rc_tool.rs"] mod rc_tool;`.
