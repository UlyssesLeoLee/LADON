# Test Design: `ui-prototype/build.rs`

Source: `ui-prototype/build.rs`

Source-SHA256: `667cf8062e010df419776ac70e6c8eb30265a35f3d1248e6c1ef088971781e53`

## Test Strategy

`ui-prototype/build.rs` delegates all logic to `build/rc_tool.rs` (`tests/it_build_rc_tool.rs`). Packaged `ladon-gui.exe` icon presence (`RT_GROUP_ICON` & `RT_ICON`) is verified during release packaging and checked manually under `ST-089`.
