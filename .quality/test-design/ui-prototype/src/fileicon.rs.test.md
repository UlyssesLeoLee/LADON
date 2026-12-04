# Test Design: `ui-prototype/src/fileicon.rs`

Source: `ui-prototype/src/fileicon.rs`

Source-SHA256: `db431ac9348ba3d1667dd091d1e2d7ce597643a7df24762c3b92c6b9ec41f997`

## Test Strategy

Unit tests inside `ui-prototype/src/fileicon.rs` cover `TC-1004`–`TC-1008`: key normalization (directory, case-insensitive extension, extensionless), cache hits and negative-miss caching, BGRA-to-straight-RGBA conversion (straight alpha, premultiplied alpha, 1bpp AND-mask recovery), and real Windows `SHGetFileInfoW` lookups for folders, `.md`, `.txt`, `.exe`, and unknown extensions.
