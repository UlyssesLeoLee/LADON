# Test Design: `build.rs`

Source: `build.rs`

Source-SHA256: `4559c2a813aff08e1383aefd328c440c73313331d05e3f48414e31dcacbfb1e7`

## Test Strategy

`build.rs` delegates all resource-compiler discovery and `.rc` compilation logic to `build/rc_tool.rs` (`tests/it_build_rc_tool.rs`, `TC-1000`–`TC-1003`). The linked Windows binary `ladon.exe` is verified end-to-end by `tests/it_exe_icon.rs` (`TC-1009`), which inspects `CARGO_BIN_EXE_ladon` PE resources for `RT_GROUP_ICON` and `RT_ICON`.
