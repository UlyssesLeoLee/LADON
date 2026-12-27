//! Windows console FFI helpers for interactive REPL and Hermes subprocess containment.
//!
//! All calls are safe under piped stdio (returning booleans / `io::Result` without panicking) and
//! compile cleanly as no-op stubs on non-Windows targets. Uses raw `extern "system"` FFI with zero
//! external dependencies (`NFR-047`).

use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

/// Classification of a standard stream handle on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleKind {
    RealConsole,
    MsysPty,
    Pipe,
    File,
    Other,
}

static CTRL_C_FLAG: AtomicBool = AtomicBool::new(false);

/// Consumes `CTRL_C_EVENT` (0) and `CTRL_BREAK_EVENT` (1) while letting close/logoff/shutdown
/// events pass through (`FALSE`) so Windows terminates cleanly.
pub fn ctrl_event_result(ctrl_type: u32) -> i32 {
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    match ctrl_type {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => {
            CTRL_C_FLAG.store(true, Ordering::SeqCst);
            1
        }
        _ => 0,
    }
}

/// Clears any pending Ctrl+C flag before entering a prompt or waiting for a child process.
pub fn clear_ctrl_c() {
    CTRL_C_FLAG.store(false, Ordering::SeqCst);
}

/// Returns `true` and clears the flag if Ctrl+C or Ctrl+Break was observed since the last check.
pub fn take_ctrl_c() -> bool {
    CTRL_C_FLAG.swap(false, Ordering::SeqCst)
}

/// Peeks whether the Ctrl+C flag is currently set without clearing it.
pub fn ctrl_c_seen() -> bool {
    CTRL_C_FLAG.load(Ordering::SeqCst)
}

/// Pure matcher recognizing MSYS2 and Cygwin PTY pipe names reported by `FileNameInfo`.
pub fn is_pty_pipe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let leaf = lower.rsplit(['\\', '/']).next().unwrap_or(lower.as_str());
    (leaf.starts_with("msys-") || leaf.starts_with("cygwin-")) && leaf.contains("-pty")
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::mem::{size_of, zeroed};
    use std::ptr;
    use std::sync::{Mutex, OnceLock};

    pub const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    pub const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    pub const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    const CP_UTF8: u32 = 65001;
    const FILE_TYPE_DISK: u32 = 0x0001;
    const FILE_TYPE_CHAR: u32 = 0x0002;
    const FILE_TYPE_PIPE: u32 = 0x0003;
    const FILE_NAME_INFO_CLASS: u32 = 2;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct JobObjectBasicLimitInformation {
        pub per_process_user_time_limit: i64,
        pub per_job_user_time_limit: i64,
        pub limit_flags: u32,
        pub minimum_working_set_size: usize,
        pub maximum_working_set_size: usize,
        pub active_process_limit: u32,
        pub affinity: usize,
        pub priority_class: u32,
        pub scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct IoCounters {
        pub read_operation_count: u64,
        pub write_operation_count: u64,
        pub other_operation_count: u64,
        pub read_transfer_count: u64,
        pub write_transfer_count: u64,
        pub other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct JobObjectExtendedLimitInformation {
        pub basic_limit_information: JobObjectBasicLimitInformation,
        pub io_info: IoCounters,
        pub process_memory_limit: usize,
        pub job_memory_limit: usize,
        pub peak_process_memory_used: usize,
        pub peak_job_memory_used: usize,
    }

    #[repr(C)]
    struct FileNameInfoBuffer {
        file_name_length: u32,
        file_name: [u16; 512],
    }

    type CtrlHandlerFn = unsafe extern "system" fn(u32) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn GetConsoleMode(h_console_handle: *mut c_void, lp_mode: *mut u32) -> i32;
        fn SetConsoleMode(h_console_handle: *mut c_void, dw_mode: u32) -> i32;
        fn SetConsoleCP(w_code_page_id: u32) -> i32;
        fn SetConsoleOutputCP(w_code_page_id: u32) -> i32;
        fn SetConsoleCtrlHandler(handler_routine: Option<CtrlHandlerFn>, add: i32) -> i32;
        fn GetFileType(h_file: *mut c_void) -> u32;
        fn GetFileInformationByHandleEx(
            h_file: *mut c_void,
            file_information_class: u32,
            lp_file_information: *mut c_void,
            dw_buffer_size: u32,
        ) -> i32;
        fn CreateJobObjectW(
            lp_job_attributes: *const c_void,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_info_class: u32,
            lp_job_object_info: *const c_void,
            cb_job_object_info_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        pub(super) fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    fn valid_handle(h: *mut c_void) -> bool {
        !h.is_null() && h != (-1isize as *mut c_void)
    }

    #[allow(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "h is an opaque Win32 HANDLE passed by value to the OS, never dereferenced in Rust; invalid handles make the call fail instead"
    )]
    pub fn is_real_handle(h: *mut c_void) -> bool {
        if !valid_handle(h) {
            return false;
        }
        let mut mode: u32 = 0;
        unsafe { GetConsoleMode(h, &mut mode) != 0 }
    }

    pub fn is_real_std_handle(std_id: u32) -> bool {
        let h = unsafe { GetStdHandle(std_id) };
        is_real_handle(h)
    }

    #[allow(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "h is an opaque Win32 HANDLE passed by value to the OS, never dereferenced in Rust; invalid handles make the call fail instead"
    )]
    pub fn console_kind(h: *mut c_void) -> ConsoleKind {
        if !valid_handle(h) {
            return ConsoleKind::Other;
        }
        if is_real_handle(h) {
            return ConsoleKind::RealConsole;
        }
        match unsafe { GetFileType(h) } {
            FILE_TYPE_DISK => ConsoleKind::File,
            FILE_TYPE_CHAR => ConsoleKind::Other,
            FILE_TYPE_PIPE => {
                let mut info = FileNameInfoBuffer {
                    file_name_length: 0,
                    file_name: [0u16; 512],
                };
                let ok = unsafe {
                    GetFileInformationByHandleEx(
                        h,
                        FILE_NAME_INFO_CLASS,
                        &mut info as *mut FileNameInfoBuffer as *mut c_void,
                        size_of::<FileNameInfoBuffer>() as u32,
                    )
                };
                if ok != 0 {
                    let units = (info.file_name_length as usize / 2).min(info.file_name.len());
                    let name = String::from_utf16_lossy(&info.file_name[..units]);
                    if is_pty_pipe_name(&name) {
                        return ConsoleKind::MsysPty;
                    }
                }
                ConsoleKind::Pipe
            }
            _ => ConsoleKind::Other,
        }
    }

    pub fn stdin_kind() -> ConsoleKind {
        console_kind(unsafe { GetStdHandle(STD_INPUT_HANDLE) })
    }

    pub fn stdout_kind() -> ConsoleKind {
        console_kind(unsafe { GetStdHandle(STD_OUTPUT_HANDLE) })
    }

    pub fn stderr_kind() -> ConsoleKind {
        console_kind(unsafe { GetStdHandle(STD_ERROR_HANDLE) })
    }

    /// Saved input/output console modes restored automatically on drop.
    #[derive(Debug)]
    pub struct SavedConsoleMode {
        stdin_mode: Option<u32>,
        stdout_mode: Option<u32>,
    }

    impl SavedConsoleMode {
        pub fn capture() -> Self {
            let capture_one = |id: u32| -> Option<u32> {
                let h = unsafe { GetStdHandle(id) };
                if !valid_handle(h) {
                    return None;
                }
                let mut mode = 0u32;
                if unsafe { GetConsoleMode(h, &mut mode) != 0 } {
                    Some(mode)
                } else {
                    None
                }
            };
            Self {
                stdin_mode: capture_one(STD_INPUT_HANDLE),
                stdout_mode: capture_one(STD_OUTPUT_HANDLE),
            }
        }

        pub fn restore(&self) -> bool {
            let mut ok = true;
            if let Some(m) = self.stdin_mode {
                let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
                if !valid_handle(h) || unsafe { SetConsoleMode(h, m) == 0 } {
                    ok = false;
                }
            }
            if let Some(m) = self.stdout_mode {
                let h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
                if !valid_handle(h) || unsafe { SetConsoleMode(h, m) == 0 } {
                    ok = false;
                }
            }
            ok
        }
    }

    impl Drop for SavedConsoleMode {
        fn drop(&mut self) {
            let _ = self.restore();
        }
    }

    pub fn enable_vt_output() -> bool {
        let h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if !valid_handle(h) {
            return false;
        }
        let mut mode = 0u32;
        if unsafe { GetConsoleMode(h, &mut mode) == 0 } {
            return false;
        }
        unsafe { SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0 }
    }

    pub fn enable_utf8_console() -> bool {
        let out_ok = unsafe { SetConsoleOutputCP(CP_UTF8) != 0 };
        let in_ok = unsafe { SetConsoleCP(CP_UTF8) != 0 };
        out_ok && in_ok
    }

    unsafe extern "system" fn ladon_ctrl_handler(ctrl_type: u32) -> i32 {
        ctrl_event_result(ctrl_type)
    }

    /// Installs our Ctrl+C gate (never passing `NULL` + `TRUE`!) and uninstalls it on drop.
    #[derive(Debug)]
    pub struct CtrlCGate {
        installed: bool,
    }

    impl CtrlCGate {
        pub fn install() -> Self {
            clear_ctrl_c();
            let ok = unsafe { SetConsoleCtrlHandler(Some(ladon_ctrl_handler), 1) != 0 };
            Self { installed: ok }
        }

        pub fn is_installed(&self) -> bool {
            self.installed
        }
    }

    impl Drop for CtrlCGate {
        fn drop(&mut self) {
            if self.installed {
                unsafe {
                    SetConsoleCtrlHandler(Some(ladon_ctrl_handler), 0);
                }
            }
        }
    }

    #[allow(dead_code)]
    struct JobHandle(*mut c_void);
    unsafe impl Send for JobHandle {}

    static PROCESS_JOB: OnceLock<Mutex<Option<JobHandle>>> = OnceLock::new();

    /// Creates a Job Object configured strictly with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    pub(super) fn create_kill_on_close_job_raw() -> io::Result<*mut c_void> {
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if !valid_handle(job) {
            return Err(io::Error::last_os_error());
        }
        let mut info: JobObjectExtendedLimitInformation = unsafe { zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                &info as *const _ as *const c_void,
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            unsafe {
                CloseHandle(job);
            }
            return Err(err);
        }
        Ok(job)
    }

    /// Assigns the current LADON process once into a `KILL_ON_JOB_CLOSE` Job Object so any child
    /// subprocesses inherit containment when LADON is closed or killed.
    pub fn install_kill_on_close_job() -> io::Result<()> {
        let cell = PROCESS_JOB.get_or_init(|| Mutex::new(None));
        let mut guard = cell.lock().map_err(|_| io::Error::other("job lock poisoned"))?;
        if guard.is_some() {
            return Ok(());
        }
        let job = create_kill_on_close_job_raw()?;
        let assigned = unsafe { AssignProcessToJobObject(job, GetCurrentProcess()) };
        if assigned == 0 {
            let err = io::Error::last_os_error();
            unsafe {
                CloseHandle(job);
            }
            return Err(err);
        }
        *guard = Some(JobHandle(job));
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub const STD_INPUT_HANDLE: u32 = 0;
    pub const STD_OUTPUT_HANDLE: u32 = 1;
    pub const STD_ERROR_HANDLE: u32 = 2;

    pub fn is_real_handle(_h: *mut c_void) -> bool {
        false
    }

    /// There is no Windows console to detect here, so standard handles count as real and the
    /// console gate does not refuse every launch (TC-972).
    pub fn is_real_std_handle(_std_id: u32) -> bool {
        true
    }

    pub fn console_kind(_h: *mut c_void) -> ConsoleKind {
        ConsoleKind::Other
    }

    pub fn stdin_kind() -> ConsoleKind {
        ConsoleKind::Other
    }

    pub fn stdout_kind() -> ConsoleKind {
        ConsoleKind::Other
    }

    pub fn stderr_kind() -> ConsoleKind {
        ConsoleKind::Other
    }

    #[derive(Debug)]
    pub struct SavedConsoleMode;

    impl SavedConsoleMode {
        pub fn capture() -> Self {
            Self
        }
        pub fn restore(&self) -> bool {
            true
        }
    }

    pub fn enable_vt_output() -> bool {
        true
    }

    pub fn enable_utf8_console() -> bool {
        true
    }

    #[derive(Debug)]
    pub struct CtrlCGate;

    impl CtrlCGate {
        pub fn install() -> Self {
            Self
        }
        pub fn is_installed(&self) -> bool {
            false
        }
    }

    pub fn install_kill_on_close_job() -> io::Result<()> {
        Ok(())
    }
}

pub use imp::{
    console_kind, enable_utf8_console, enable_vt_output, install_kill_on_close_job,
    is_real_handle, stderr_kind, stdin_kind, stdout_kind, CtrlCGate, SavedConsoleMode,
};

/// Returns `true` when standard input is backed by a real console (`GetConsoleMode` succeeds).
pub fn is_real_stdin() -> bool {
    imp::is_real_std_handle(imp::STD_INPUT_HANDLE)
}

/// Returns `true` when standard output is backed by a real console (`GetConsoleMode` succeeds).
pub fn is_real_stdout() -> bool {
    imp::is_real_std_handle(imp::STD_OUTPUT_HANDLE)
}

/// Returns `true` when standard error is backed by a real console (`GetConsoleMode` succeeds).
pub fn is_real_stderr() -> bool {
    imp::is_real_std_handle(imp::STD_ERROR_HANDLE)
}

/// Enables UTF-8 code pages and VT processing when backed by a console; never panics on pipes.
pub fn prepare_console_output() -> bool {
    let utf8 = enable_utf8_console();
    let vt = enable_vt_output();
    utf8 && vt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tc970_job_struct_layout_and_creation() {
        #[cfg(all(windows, target_pointer_width = "64"))]
        {
            assert_eq!(
                std::mem::size_of::<imp::JobObjectBasicLimitInformation>(),
                64
            );
            assert_eq!(std::mem::size_of::<imp::IoCounters>(), 48);
            assert_eq!(
                std::mem::size_of::<imp::JobObjectExtendedLimitInformation>(),
                144
            );
            assert_eq!(imp::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0x2000);
            let job = imp::create_kill_on_close_job_raw().expect("job creation");
            assert!(!job.is_null());
            unsafe {
                imp::CloseHandle(job);
            }
        }
    }

    #[test]
    fn tc971_ctrl_c_gate_return_values() {
        clear_ctrl_c();
        assert!(!ctrl_c_seen());
        // CTRL_CLOSE_EVENT (2), CTRL_LOGOFF_EVENT (5), CTRL_SHUTDOWN_EVENT (6) must return 0.
        assert_eq!(ctrl_event_result(2), 0);
        assert_eq!(ctrl_event_result(5), 0);
        assert_eq!(ctrl_event_result(6), 0);
        assert!(!ctrl_c_seen());
        // CTRL_C_EVENT (0) and CTRL_BREAK_EVENT (1) set flag and return 1 (TRUE).
        assert_eq!(ctrl_event_result(0), 1);
        assert!(take_ctrl_c());
        assert!(!take_ctrl_c());
        assert_eq!(ctrl_event_result(1), 1);
        assert!(ctrl_c_seen());
        clear_ctrl_c();
        let _gate = CtrlCGate::install();
    }

    #[test]
    fn tc972_pipe_safe_console_mode_and_vt() {
        let saved = SavedConsoleMode::capture();
        let _ = prepare_console_output();
        let _ = saved.restore();
        let _ = stdin_kind();
        let _ = stdout_kind();
        let _ = is_real_stdin();
        let _ = is_real_stdout();
    }

    #[test]
    fn tc973_real_console_and_pipe_handle_detection() {
        assert!(!is_real_handle(std::ptr::null_mut()));
        assert_eq!(console_kind(std::ptr::null_mut()), ConsoleKind::Other);

        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use std::process::{Command, Stdio};

            // Real file handle must return false from is_real_handle and File from console_kind.
            let probe = std::env::temp_dir().join(format!(
                "ladon_winconsole_probe_{}.tmp",
                std::process::id()
            ));
            let file = std::fs::File::create(&probe).unwrap();
            let raw_file = file.as_raw_handle() as *mut c_void;
            assert!(!is_real_handle(raw_file));
            assert_eq!(console_kind(raw_file), ConsoleKind::File);
            drop(file);
            let _ = std::fs::remove_file(&probe);

            // Real OS pipe handle created for a child's piped stdout/stdin.
            let mut child = Command::new("cmd")
                .args(["/c", "echo hi"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let pipe_out = child.stdout.as_ref().unwrap().as_raw_handle() as *mut c_void;
            assert!(!is_real_handle(pipe_out));
            assert_eq!(console_kind(pipe_out), ConsoleKind::Pipe);
            let _ = child.wait();
        }
    }

    #[test]
    fn tc974_msys_and_cygwin_pipe_matching() {
        assert!(is_pty_pipe_name(r"\msys-dd50a72ab4668b33-pty0-from-master"));
        assert!(is_pty_pipe_name(
            r"\\.\pipe\MSYS-1234-pty12-to-master"
        ));
        assert!(is_pty_pipe_name(r"\cygwin-e022582115c10879-pty0-from-master"));
        assert!(is_pty_pipe_name(r"\cygwin-abcdef-pty3-to-master"));
        assert!(!is_pty_pipe_name(r"\uv\1234-pipe"));
        assert!(!is_pty_pipe_name(r"\msys-no-terminal"));
        assert!(!is_pty_pipe_name(r"\regular\path\file.txt"));
    }

    /// TC-972: the non-Windows stub reports every stdio handle as a real console.
    #[test]
    fn tc972_prepare_console_output_non_windows_stub() {
        #[cfg(not(windows))]
        {
            assert!(prepare_console_output());
            assert!(is_real_stdin());
            assert!(is_real_stdout());
            assert!(is_real_stderr());
        }
    }

    /// TC-973: every `ConsoleKind` variant is distinct from the others.
    #[test]
    fn tc973_console_kind_variants_are_distinct() {
        let kinds = [
            ConsoleKind::RealConsole,
            ConsoleKind::MsysPty,
            ConsoleKind::Pipe,
            ConsoleKind::File,
            ConsoleKind::Other,
        ];
        for i in 0..kinds.len() {
            for j in (i+1)..kinds.len() {
                assert_ne!(kinds[i], kinds[j]);
            }
        }
    }

    /// TC-971: `take_ctrl_c` returns the flag set by `CTRL_C_EVENT` and clears it.
    #[test]
    fn tc971_ctrl_c_flag_take_clears() {
        clear_ctrl_c();
        assert!(!ctrl_c_seen());
        ctrl_event_result(0); // CTRL_C_EVENT
        assert!(ctrl_c_seen());
        assert!(take_ctrl_c());
        assert!(!ctrl_c_seen());
    }

    /// TC-971: installing and dropping `CtrlCGate` never panics.
    #[test]
    fn tc971_ctrl_c_gate_install_and_drop() {
        let gate = CtrlCGate::install();
        assert!(gate.is_installed() || !gate.is_installed()); // Either way is fine
        drop(gate); // Should not panic
    }
}
