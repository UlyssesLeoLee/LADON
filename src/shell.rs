//! Windows Shell **classic** context menu bridge.
//! Always start in a dedicated child process because third-party in-proc COM
//! handlers cannot be made memory-safe by Rust and may crash or hang.
use anyhow::{anyhow, Context, Result};
use std::{path::Path, process::Command};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ShellResult { ExecutedOrDismissed, MarkSensitive, ViewHistory, DocumentTask, OpenExplorer }

#[cfg(windows)]
extern "C" { fn ladon_show_shell_menu(path: *const u16) -> i32; }

pub fn run_isolated_host(path: &Path) -> Result<ShellResult> {
    #[cfg(windows)] {
        use std::os::windows::ffi::OsStrExt;
        let wide:Vec<u16>=path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let result = unsafe { ladon_show_shell_menu(wide.as_ptr()) };
        return match result {
            0=>Ok(ShellResult::ExecutedOrDismissed),
            0x7001=>Ok(ShellResult::MarkSensitive),
            0x7002=>Ok(ShellResult::ViewHistory),
            0x7003=>Ok(ShellResult::DocumentTask),
            0x7004=>Ok(ShellResult::OpenExplorer),
            x=>Err(anyhow!("Windows classic Shell menu failed ({x}); Explorer fallback required")),
        };
    }
    #[cfg(not(windows))] {
        let _ = path;
        Err(anyhow!("Windows Shell bridge is available on Windows only"))
    }
}

pub fn spawn_shell_host(root:&Path,path:&Path) -> Result<i32> {
    let exe=std::env::current_exe().context("unable to find executable")?;
    let status=Command::new(exe).arg("--root").arg(root)
        .arg("shell-host-internal").arg(path).status()?;
    Ok(status.code().unwrap_or(1))
}

/// Removes the Win32 verbatim prefix that `canonicalize` adds: `\\?\UNC\server\share` becomes
/// `\\server\share` and `\\?\C:\x` becomes `C:\x`. Explorer does not accept the verbatim form.
#[cfg_attr(not(windows), allow(dead_code))]
fn strip_verbatim_prefix(path:&str)->String {
    if let Some(rest)=path.strip_prefix(r"\\?\UNC\") { return format!(r"\\{rest}"); }
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}

/// The exact command-line text for `explorer.exe /select,"<path>"`. It must be passed raw: the
/// standard argument quoting would turn the inner quotes into `\"`, which Explorer does not parse.
#[cfg_attr(not(windows), allow(dead_code))]
fn explorer_select_arg(path:&Path)->String {
    format!("/select,\"{}\"",strip_verbatim_prefix(&path.to_string_lossy()))
}

#[cfg(windows)]
pub fn open_in_explorer(path:&Path)->Result<()> {
    use std::os::windows::process::CommandExt;
    Command::new("explorer.exe").raw_arg(explorer_select_arg(path)).spawn()?;
    Ok(())
}
#[cfg(not(windows))]
pub fn open_in_explorer(_path:&Path)->Result<()> {Err(anyhow!("Windows only"))}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn ut_shell_result_distinct(){ assert_ne!(ShellResult::MarkSensitive, ShellResult::ViewHistory); }

    #[test]
    fn ut_shell_result_all_distinct() {
        let results = [
            ShellResult::ExecutedOrDismissed,
            ShellResult::MarkSensitive,
            ShellResult::ViewHistory,
            ShellResult::DocumentTask,
            ShellResult::OpenExplorer,
        ];
        for i in 0..results.len() {
            for j in (i+1)..results.len() {
                assert_ne!(results[i], results[j], "{:?} == {:?}", results[i], results[j]);
            }
        }
    }

    #[test]
    fn ut_shell_result_debug() {
        let result = ShellResult::ExecutedOrDismissed;
        let debug_str = format!("{:?}", result);
        assert!(debug_str.contains("ExecutedOrDismissed"));
    }

    #[test]
    fn ut_shell_explorer_select_arg_strips_verbatim_prefix() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\a b\c.txt"), r"C:\a b\c.txt");
        assert_eq!(strip_verbatim_prefix(r"\\?\UNC\server\share\x.txt"), r"\\server\share\x.txt");
        assert_eq!(strip_verbatim_prefix(r"C:\plain.txt"), r"C:\plain.txt");
        assert_eq!(strip_verbatim_prefix(r"\\server\share\x.txt"), r"\\server\share\x.txt");
        assert_eq!(explorer_select_arg(Path::new(r"\\?\C:\a b\c.txt")), "/select,\"C:\\a b\\c.txt\"");
        assert_eq!(explorer_select_arg(Path::new(r"\\?\UNC\srv\sh\d.md")), "/select,\"\\\\srv\\sh\\d.md\"");
    }

    #[cfg(not(windows))]
    #[test]
    fn ut_run_isolated_host_not_windows() {
        let err = run_isolated_host(Path::new("/tmp/test")).unwrap_err();
        assert!(err.to_string().contains("Windows only"));
    }

    #[cfg(not(windows))]
    #[test]
    fn ut_open_in_explorer_not_windows() {
        let err = open_in_explorer(Path::new("/tmp/test")).unwrap_err();
        assert!(err.to_string().contains("Windows only"));
    }
}
