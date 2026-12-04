# Test Design: `build/rc_tool.rs`

Source: `build/rc_tool.rs`

Source-SHA256: `40bd47a4713d5dd816eb12fb7084202d51c9df72d3142872dbef06d66ecc12b1`

## Test Strategy

Covers `WP20` resource compiler discovery, SDK version sorting, `.rc` path sanitization, missing-compiler warning fallback, and real `rc.exe` compilation of `logo/platform/windows/LADON_Explorer.ico` (`TC-1000`–`TC-1003`). Executed both inside `build/rc_tool.rs` unit tests (re-exported via `tests/it_build_rc_tool.rs` for llvm-cov) and standalone `rustc --test`.

| Case ID | Scope | Test Location |
| --- | --- | --- |
| TC-1000 | Discovery precedence and numeric Windows SDK sorting | `build/rc_tool.rs::tests::tc1000_discovery_precedence_and_sdk_version_order` |
| TC-1001 | Warning directives when compiler or icon is missing and non-Windows no-op | `build/rc_tool.rs::tests::tc1001_missing_compiler_emits_warning_without_failing` |
| TC-1002 | `.rc` path formatting, quote rejection, and error fallback | `build/rc_tool.rs::tests::tc1002_rc_formatting_and_mock_windres_execution` |
| TC-1003 | Real `rc.exe` icon compilation and `windres` CLI invocation | `build/rc_tool.rs::tests::tc1003_real_windows_rc_compiles_repo_icon_and_windres_batch` |
