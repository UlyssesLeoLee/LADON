# Technical Design: `src/winconsole.rs`

Source: `src/winconsole.rs`

Source-SHA256: `6f32632659dc8b8053859b95b6cacd33be386dc2342070ad42b3a032097464ff`

## Responsibility

`winconsole` encapsulates Windows console FFI without any external Win32 crate dependency (zero new dependencies). On non-Windows targets all OS operations compile cleanly as no-op stubs returning benign booleans or `Ok(())`; `is_real_stdin`, `is_real_stdout` and `is_real_stderr` return `true` there, so the Hermes console gate does not refuse every launch (TC-972).

It provides:
1. Console mode save/restore (`SavedConsoleMode`), virtual terminal enabling, and UTF-8 code-page configuration.
2. True-console detection via `GetConsoleMode` (`is_real_stdin`, `is_real_stdout`, `is_real_handle`) plus `ConsoleKind` pipe diagnostics (`msys-*` / `cygwin-*` PTY pipe matching vs plain pipes/files).
3. Ctrl+C interception gate (`CtrlCGate`) via `SetConsoleCtrlHandler(Some(handler), TRUE/FALSE)` consuming `CTRL_C_EVENT` / `CTRL_BREAK_EVENT` without ever calling `SetConsoleCtrlHandler(NULL, TRUE)`.
4. Process-tree containment via `CreateJobObjectW` + `SetInformationJobObject(JobObjectExtendedLimitInformation)` with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (no breakaway flags) kept in a process-global handle.

## Dependencies

- Standard library (`std::ffi::c_void`, `std::io`, `std::mem`, `std::ptr`, `std::sync::atomic`).
- Windows `kernel32` raw `extern "system"` FFI under `#[cfg(windows)]`.

## Public Contract

- `ConsoleKind`: `RealConsole | MsysPty | Pipe | File | Other`.
- `is_pty_pipe_name(name: &str) -> bool`: pure matcher recognizing `\msys-*-pty*` and `\cygwin-*-pty*` pipe names.
- `is_real_stdin() -> bool`, `is_real_stdout() -> bool`, `is_real_handle(handle: *mut c_void) -> bool`.
- `stdin_kind() -> ConsoleKind`, `stdout_kind() -> ConsoleKind`, `console_kind(handle: *mut c_void) -> ConsoleKind`.
- `SavedConsoleMode`: `capture() -> Self`, `restore(&self) -> bool` (plus `Drop`), `enable_vt_and_utf8() -> bool`.
- `CtrlCGate`: `install() -> bool` (RAII `Drop`), `take_ctrl_c() -> bool`, `ctrl_c_seen() -> bool`, `ctrl_event_result(ctrl_type: u32) -> i32`.
- `install_kill_on_close_job() -> io::Result<()>`: creates/configures a `KILL_ON_JOB_CLOSE` job object (with static 64-bit size assertions) and assigns the current process once per process.
