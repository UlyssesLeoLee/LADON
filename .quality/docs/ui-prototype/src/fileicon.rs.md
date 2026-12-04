# Technical Design: `ui-prototype/src/fileicon.rs`

Source: `ui-prototype/src/fileicon.rs`

Source-SHA256: `db431ac9348ba3d1667dd091d1e2d7ce597643a7df24762c3b92c6b9ec41f997`

## Responsibility

`fileicon.rs` provides per-session Windows Shell icon lookup for GUI file-list rows (`WP20`) using pure std types (`IconPixels { width, height, rgba }`, `IconKey`, `IconCache`) and `extern "system"` FFI (`SHGetFileInfoW` with `SHGFI_USEFILEATTRIBUTES`, `GetIconInfo`, `GetDIBits`, BGRA-to-straight-RGBA conversion including monochrome `hbm_mask` fallback), avoiding disk access, link traversal, or Slint compile-time coupling. Non-Windows targets compile a clean `None` stub.
