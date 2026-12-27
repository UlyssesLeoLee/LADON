# Test Design: `src/winconsole.rs`

Source: `src/winconsole.rs`

Source-SHA256: `c2c5b509733b891262b15902f6a2e65263b99c697a326aa78b706a0ccb83772f`

## Test Strategy

Pure logic (`is_pty_pipe_name`, `ctrl_event_result`) and FFI invariants (`JOBOBJECT_EXTENDED_LIMIT_INFORMATION` size == 144 bytes on 64-bit, `is_real_handle` returning false on anonymous pipe handles, `console_kind` returning `ConsoleKind::Pipe` / `ConsoleKind::File`, safe non-panicking return on piped stdio, `CtrlCGate` install/uninstall without `SetConsoleCtrlHandler(NULL, TRUE)`) run via unit tests inside `src/winconsole.rs` (`UT-161`, `TC-970`–`TC-974`).

## Test Cases

| Case ID | Input / Setup | Expected Outcome | Test Location |
|---|---|---|---|
| TC-970 (UT-161) | `size_of` of `JobObjectBasicLimitInformation`, `IoCounters`, `JobObjectExtendedLimitInformation`; `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` job creation | 64, 48, and 144 bytes on 64-bit Windows; job configuration succeeds cleanly without breakaway flags | `src/winconsole.rs::tests::tc970_job_struct_layout_and_creation` |
| TC-971 (UT-161) | `ctrl_event_result` on events 0, 1, 2, 5, 6; `CtrlCGate::install` + drop + `take_ctrl_c` | Events 0/1 set flag and return 1 (`TRUE`); 2/5/6 return 0 (`FALSE`); gate never hangs or calls NULL handler | `src/winconsole.rs::tests::tc971_ctrl_c_gate_return_values` |
| TC-971 (UT-161) | `ctrl_event_result(0)` after `clear_ctrl_c`, then `take_ctrl_c` | Flag is seen, `take_ctrl_c` returns `true` and clears it | `src/winconsole.rs::tests::tc971_ctrl_c_flag_take_clears` |
| TC-971 (UT-161) | `CtrlCGate::install` then drop | Neither step panics, whether or not the handler was installed | `src/winconsole.rs::tests::tc971_ctrl_c_gate_install_and_drop` |
| TC-972 (UT-161) | `SavedConsoleMode::capture`, `restore`, `enable_vt_and_utf8` under CI piped stdio | All return cleanly (`bool` / `io::Result`) with zero panics | `src/winconsole.rs::tests::tc972_pipe_safe_console_mode_and_vt` |
| TC-972 (UT-161) | Non-Windows stub: `prepare_console_output`, `is_real_stdin`, `is_real_stdout`, `is_real_stderr` | All return `true` (body compiled only on non-Windows targets) | `src/winconsole.rs::tests::tc972_prepare_console_output_non_windows_stub` |
| TC-973 (UT-161) | Anonymous pipe handle from `CreatePipe` / temp file handle passed to `is_real_handle` and `console_kind` | `is_real_handle` is `false`; `console_kind` returns `ConsoleKind::Pipe` and `ConsoleKind::File` | `src/winconsole.rs::tests::tc973_real_console_and_pipe_handle_detection` |
| TC-973 (UT-161) | All five `ConsoleKind` variants compared pairwise | Every pair is unequal | `src/winconsole.rs::tests::tc973_console_kind_variants_are_distinct` |
| TC-974 (UT-161) | `is_pty_pipe_name` over `\msys-dd50-pty0-from-master`, `\\.\pipe\cygwin-abc-pty1-to-master`, `\uv\pipe`, regular paths | Returns `true` for msys/cygwin pty pipe names and `false` otherwise | `src/winconsole.rs::tests::tc974_msys_and_cygwin_pipe_matching` |
