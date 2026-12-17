//! Pure standard-library helper shared via `#[path]` by `build.rs` and `ui-prototype/build.rs`
//! to embed `logo/platform/windows/LADON_Explorer.ico` into Windows binaries (`WP20`).

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

/// Resource compiler flavor discovered on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompilerKind {
    WindowsRc,
    Windres,
}

/// Discovered Windows resource compiler executable and invocation mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredCompiler {
    pub kind: CompilerKind,
    pub path: PathBuf,
}

/// Relative workspace path to the multi-resolution Windows Explorer icon.
pub const ICON_REL_PATH: &str = "logo/platform/windows/LADON_Explorer.ico";

/// Parses a dotted SDK directory name (for example `10.0.26100.0`) into comparable integer segments.
pub fn parse_sdk_version(name: &str) -> Option<(u64, u64, u64, u64)> {
    let mut parts = name.split('.');
    let a = parts.next()?.parse::<u64>().ok()?;
    let b = parts.next()?.parse::<u64>().ok()?;
    let c = parts.next()?.parse::<u64>().ok()?;
    let d = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((a, b, c, d))
}

fn classify_compiler_name(path: &Path) -> CompilerKind {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.contains("windres") {
        CompilerKind::Windres
    } else {
        CompilerKind::WindowsRc
    }
}

fn find_in_path(path_var: &str, names: &[&str]) -> Option<PathBuf> {
    for dir in env::split_paths(path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_windows_kits_rc(pf86: &str) -> Option<PathBuf> {
    let bin_root = Path::new(pf86).join("Windows Kits").join("10").join("bin");
    let entries = fs::read_dir(&bin_root).ok()?;
    let mut versions: Vec<((u64, u64, u64, u64), PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let dir_name = entry.file_name();
        if let Some(ver) = parse_sdk_version(&dir_name.to_string_lossy()) {
            let rc_path = p.join("x64").join("rc.exe");
            if rc_path.is_file() {
                versions.push((ver, rc_path));
            }
        }
    }
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().next().map(|(_, p)| p)
}

/// Discovers a Windows resource compiler using deterministic precedence:
/// 1. `RC` environment override
/// 2. `rc.exe` on `PATH`
/// 3. Highest `<ProgramFiles(x86)>\Windows Kits\10\bin\<ver>\x64\rc.exe`
/// 4. `windres`, `llvm-windres`, or `x86_64-w64-mingw32-windres` on `PATH`
pub fn find_resource_compiler(
    target_os: &str,
    _target_env: &str,
    rc_env: Option<&str>,
    path_env: Option<&str>,
    pf86_env: Option<&str>,
) -> Option<DiscoveredCompiler> {
    if target_os != "windows" {
        return None;
    }

    if let Some(raw_rc) = rc_env {
        let trimmed = raw_rc.trim();
        if !trimmed.is_empty() {
            let rc_path = PathBuf::from(trimmed);
            if rc_path.is_file() {
                return Some(DiscoveredCompiler {
                    kind: classify_compiler_name(&rc_path),
                    path: rc_path,
                });
            }
            if let Some(pv) = path_env {
                if let Some(found) = find_in_path(pv, &[trimmed]) {
                    return Some(DiscoveredCompiler {
                        kind: classify_compiler_name(&found),
                        path: found,
                    });
                }
            }
        }
    }

    if let Some(pv) = path_env {
        if let Some(rc_exe) = find_in_path(pv, &["rc.exe", "rc"]) {
            return Some(DiscoveredCompiler {
                kind: CompilerKind::WindowsRc,
                path: rc_exe,
            });
        }
    }

    if let Some(pf86) = pf86_env {
        let trimmed = pf86.trim();
        if !trimmed.is_empty() {
            if let Some(kit_rc) = find_windows_kits_rc(trimmed) {
                return Some(DiscoveredCompiler {
                    kind: CompilerKind::WindowsRc,
                    path: kit_rc,
                });
            }
        }
    }

    if let Some(pv) = path_env {
        let windres_names = [
            "windres.exe",
            "windres",
            "llvm-windres.exe",
            "llvm-windres",
            "x86_64-w64-mingw32-windres.exe",
            "x86_64-w64-mingw32-windres",
        ];
        if let Some(wr) = find_in_path(pv, &windres_names) {
            return Some(DiscoveredCompiler {
                kind: CompilerKind::Windres,
                path: wr,
            });
        }
    }

    None
}

/// Locates `logo/platform/windows/LADON_Explorer.ico` starting from `manifest_dir`
/// (supports both the workspace root `build.rs` and `ui-prototype/build.rs`).
pub fn resolve_icon_path(manifest_dir: &Path) -> Option<PathBuf> {
    let direct = manifest_dir.join(ICON_REL_PATH);
    if direct.is_file() {
        return Some(direct);
    }
    if let Some(parent) = manifest_dir.parent() {
        let up = parent.join(ICON_REL_PATH);
        if up.is_file() {
            return Some(up);
        }
    }
    None
}

/// Strips Windows `\\?\` verbatim prefix and normalizes separators for `.rc` syntax.
pub fn normalize_rc_icon_path(ico_path: &Path) -> io::Result<String> {
    let abs = fs::canonicalize(ico_path).unwrap_or_else(|_| ico_path.to_path_buf());
    let raw = abs.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    if stripped.contains('"') || stripped.contains('\r') || stripped.contains('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "icon path contains characters disallowed inside .rc scripts",
        ));
    }
    Ok(stripped.replace('\\', "/"))
}

/// Formats the `.rc` resource definition embedding icon resource id `1`.
pub fn format_rc_content(ico_path: &Path) -> io::Result<String> {
    let clean = normalize_rc_icon_path(ico_path)?;
    Ok(format!("1 ICON \"{clean}\"\n"))
}

/// Writes `ladon_icon.rc` and compiles it to `.res` (`rc.exe`) or COFF `.o` (`windres`).
pub fn compile_icon_resource(
    ico_path: &Path,
    out_dir: &Path,
    compiler: &DiscoveredCompiler,
) -> io::Result<PathBuf> {
    fs::create_dir_all(out_dir)?;
    let rc_file = out_dir.join("ladon_icon.rc");
    let rc_content = format_rc_content(ico_path)?;
    fs::write(&rc_file, rc_content.as_bytes())?;

    let (artifact, mut cmd) = match compiler.kind {
        CompilerKind::WindowsRc => {
            let res_file = out_dir.join("ladon_icon.res");
            let mut c = Command::new(&compiler.path);
            c.arg("/nologo").arg("/fo").arg(&res_file).arg(&rc_file);
            (res_file, c)
        }
        CompilerKind::Windres => {
            let obj_file = out_dir.join("ladon_icon.o");
            let mut c = Command::new(&compiler.path);
            c.arg("-O")
                .arg("coff")
                .arg("-i")
                .arg(&rc_file)
                .arg("-o")
                .arg(&obj_file);
            (obj_file, c)
        }
    };

    let output = cmd.output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "resource compiler {} failed (status {:?}): {} {}",
                compiler.path.display(),
                output.status.code(),
                stdout.trim(),
                stderr.trim()
            ),
        ));
    }
    if !artifact.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "resource compiler did not produce expected artifact {}",
                artifact.display()
            ),
        ));
    }
    Ok(artifact)
}

/// Computes all `cargo:*` lines to emit for a build; falls back to `cargo:warning` if no resource
/// compiler or compilation fails so unsupported dev hosts can still compile.
pub fn build_cargo_directives(
    target_os: &str,
    manifest_dir: &Path,
    out_dir: &Path,
    compiler: Option<&DiscoveredCompiler>,
) -> Vec<String> {
    if target_os != "windows" {
        return Vec::new();
    }
    let mut lines = vec!["cargo:rerun-if-env-changed=RC".to_string()];
    let Some(ico) = resolve_icon_path(manifest_dir) else {
        lines.push(format!(
            "cargo:warning=LADON icon not found relative to {}; executable will have no embedded icon",
            manifest_dir.display()
        ));
        return lines;
    };
    lines.push(format!("cargo:rerun-if-changed={}", ico.display()));

    let Some(comp) = compiler else {
        lines.push(
            "cargo:warning=No Windows resource compiler (rc.exe or windres) found; executable will have no embedded icon"
                .to_string(),
        );
        return lines;
    };

    match compile_icon_resource(&ico, out_dir, comp) {
        Ok(artifact) => {
            lines.push(format!("cargo:rustc-link-arg-bins={}", artifact.display()));
        }
        Err(err) => {
            lines.push(format!(
                "cargo:warning=Windows icon resource compilation skipped ({err}); executable will have no embedded icon"
            ));
        }
    }
    lines
}

/// Computes Cargo directives from an injectable environment lookup (`build.rs` entrypoint logic).
pub fn compile_icon_with_env<F>(get_env: F) -> Vec<String>
where
    F: Fn(&str) -> Option<String>,
{
    let target_os = get_env("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return Vec::new();
    }
    let target_env = get_env("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let Some(manifest_raw) = get_env("CARGO_MANIFEST_DIR") else {
        return Vec::new();
    };
    let Some(out_raw) = get_env("OUT_DIR") else {
        return Vec::new();
    };
    let manifest_dir = PathBuf::from(manifest_raw);
    let out_dir = PathBuf::from(out_raw);
    let rc_env = get_env("RC");
    let path_env = get_env("PATH");
    let pf86_env = get_env("ProgramFiles(x86)");
    let compiler = find_resource_compiler(
        &target_os,
        &target_env,
        rc_env.as_deref(),
        path_env.as_deref(),
        pf86_env.as_deref(),
    );
    build_cargo_directives(&target_os, &manifest_dir, &out_dir, compiler.as_ref())
}

/// Entrypoint called by `build.rs` and `ui-prototype/build.rs`.
pub fn compile_icon_if_windows() {
    for line in compile_icon_with_env(|k| env::var(k).ok()) {
        println!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = env::temp_dir().join(format!(
                "ladon_rc_tool_{tag}_{}_{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn tc1000_discovery_precedence_and_sdk_version_order() {
        let tmp = TempDirGuard::new("prec");
        let root = &tmp.0;

        // Non-windows target yields None regardless of env.
        assert!(find_resource_compiler("linux", "gnu", Some("rc.exe"), None, None).is_none());

        // Set up RC override, PATH rc.exe, multiple Windows Kits SDK versions, and windres.
        let rc_custom = root.join("custom_rc.exe");
        let path_dir = root.join("path_bin");
        let kit_root = root.join("pf86").join("Windows Kits").join("10").join("bin");
        let sdk_low = kit_root.join("10.0.19041.0").join("x64");
        let sdk_high = kit_root.join("10.0.26100.0").join("x64");
        let mingw_dir = root.join("mingw");
        for d in [&path_dir, &sdk_low, &sdk_high, &mingw_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(&rc_custom, b"").unwrap();
        let path_rc = path_dir.join("rc.exe");
        fs::write(&path_rc, b"").unwrap();
        fs::write(sdk_low.join("rc.exe"), b"").unwrap();
        let high_kit_rc = sdk_high.join("rc.exe");
        fs::write(&high_kit_rc, b"").unwrap();
        let windres_bin = mingw_dir.join("llvm-windres.exe");
        fs::write(&windres_bin, b"").unwrap();

        let path_joined = env::join_paths([&path_dir, &mingw_dir]).unwrap();
        let path_str = path_joined.to_string_lossy().to_string();
        let pf86_str = root.join("pf86").to_string_lossy().to_string();

        // 1. Explicit RC env wins over everything.
        let d1 = find_resource_compiler(
            "windows",
            "msvc",
            Some(rc_custom.to_str().unwrap()),
            Some(&path_str),
            Some(&pf86_str),
        )
        .unwrap();
        assert_eq!(d1.kind, CompilerKind::WindowsRc);
        assert_eq!(d1.path, rc_custom);

        // 2. Without RC env, PATH `rc.exe` beats Kits & windres.
        let d2 =
            find_resource_compiler("windows", "msvc", None, Some(&path_str), Some(&pf86_str))
                .unwrap();
        assert_eq!(d2.kind, CompilerKind::WindowsRc);
        assert_eq!(d2.path, path_rc);

        // 3. Without PATH `rc.exe`, highest SDK version (`10.0.26100.0`) beats windres.
        let mingw_only = mingw_dir.to_string_lossy().to_string();
        let d3 =
            find_resource_compiler("windows", "msvc", None, Some(&mingw_only), Some(&pf86_str))
                .unwrap();
        assert_eq!(d3.kind, CompilerKind::WindowsRc);
        assert_eq!(d3.path, high_kit_rc);

        // 4. Without SDK `rc.exe`, falls back to windres (`llvm-windres.exe`).
        let d4 = find_resource_compiler("windows", "gnullvm", None, Some(&mingw_only), None)
            .unwrap();
        assert_eq!(d4.kind, CompilerKind::Windres);
        assert_eq!(d4.path, windres_bin);

        assert!(parse_sdk_version("10.0.26100.0") > parse_sdk_version("10.0.9999.0"));
        assert!(parse_sdk_version("invalid").is_none());
        assert!(parse_sdk_version("1.2.3.4.5").is_none());
    }

    #[test]
    fn tc1001_missing_compiler_emits_warning_without_failing() {
        let tmp = TempDirGuard::new("missing");
        let root = &tmp.0;
        let ico = root.join(ICON_REL_PATH);
        fs::create_dir_all(ico.parent().unwrap()).unwrap();
        fs::write(&ico, b"ICO").unwrap();
        let sub_manifest = root.join("ui-prototype");
        fs::create_dir_all(&sub_manifest).unwrap();
        let out_dir = root.join("out");

        // `resolve_icon_path` works from both root and nested crate `ui-prototype`.
        assert_eq!(resolve_icon_path(root).as_deref(), Some(ico.as_path()));
        assert_eq!(
            resolve_icon_path(&sub_manifest).as_deref(),
            Some(ico.as_path())
        );

        let directives = build_cargo_directives("windows", &sub_manifest, &out_dir, None);
        assert!(directives.iter().any(|l| l == "cargo:rerun-if-env-changed=RC"));
        assert!(directives
            .iter()
            .any(|l| l.starts_with("cargo:rerun-if-changed=")));
        assert!(directives.iter().any(|l| l.starts_with("cargo:warning=")));
        assert!(!directives
            .iter()
            .any(|l| l.starts_with("cargo:rustc-link-arg-bins=")));

        // Non-Windows produces zero directives.
        assert!(build_cargo_directives("linux", root, &out_dir, None).is_empty());

        // Missing icon warns cleanly (isolated temp root without parent workspace icon).
        let empty_ws = TempDirGuard::new("no_icon");
        let missing_ico = build_cargo_directives("windows", &empty_ws.0, &out_dir, None);
        assert!(missing_ico
            .iter()
            .any(|l| l.contains("LADON icon not found")));
    }

    #[test]
    fn tc1002_rc_formatting_and_mock_windres_execution() {
        let tmp = TempDirGuard::new("mock");
        let root = &tmp.0;
        let ico = root.join("logo.ico");
        fs::write(&ico, b"fake").unwrap();

        let rc = format_rc_content(&ico).unwrap();
        assert!(rc.starts_with("1 ICON \""));
        assert!(rc.ends_with("\"\n"));
        assert!(!rc.contains("\\\\?\\"));
        assert!(!rc.contains('\\'));

        // Reject quoted path breaking `.rc` syntax.
        let bad = normalize_rc_icon_path(Path::new(r#"C:\bad"path\a.ico"#));
        assert!(bad.is_err());

        // Use a real script/batch on Windows (or failing stub) to exercise `compile_icon_resource` error path.
        let out_dir = root.join("out");
        let bogus_compiler = DiscoveredCompiler {
            kind: CompilerKind::Windres,
            path: root.join("does_not_exist_windres.exe"),
        };
        assert!(compile_icon_resource(&ico, &out_dir, &bogus_compiler).is_err());
        let repo_like = root.join("repo");
        fs::create_dir_all(repo_like.join("logo/platform/windows")).unwrap();
        fs::write(repo_like.join(ICON_REL_PATH), b"ico").unwrap();
        let lines =
            build_cargo_directives("windows", &repo_like, &out_dir, Some(&bogus_compiler));
        assert!(lines
            .iter()
            .any(|l| l.starts_with("cargo:warning=Windows icon resource compilation skipped")));
    }

    #[cfg(windows)]
    #[test]
    fn tc1003_real_windows_rc_compiles_repo_icon_and_windres_batch() {
        let tmp = TempDirGuard::new("real_rc");
        let out_dir = tmp.0.join("out");

        // Locate real workspace icon relative to CARGO_MANIFEST_DIR (if run via cargo) or D:\LADON.
        let candidates = [
            env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from),
            Some(PathBuf::from(r"D:\LADON")),
            env::current_dir().ok(),
        ];
        let manifest_dir = candidates
            .into_iter()
            .flatten()
            .find(|p| resolve_icon_path(p).is_some())
            .expect("locate LADON workspace holding logo/platform/windows/LADON_Explorer.ico");

        let rc_env = env::var("RC").ok();
        let path_env = env::var("PATH").ok();
        let pf86_env = env::var("ProgramFiles(x86)").ok();
        if let Some(comp) = find_resource_compiler(
            "windows",
            "msvc",
            rc_env.as_deref(),
            path_env.as_deref(),
            pf86_env.as_deref(),
        ) {
            let lines =
                build_cargo_directives("windows", &manifest_dir, &out_dir, Some(&comp));
            let arg_line = lines
                .iter()
                .find(|l| l.starts_with("cargo:rustc-link-arg-bins="))
                .expect("expected link-arg-bins directive");
            let artifact_path = PathBuf::from(
                arg_line
                    .strip_prefix("cargo:rustc-link-arg-bins=")
                    .unwrap(),
            );
            assert!(artifact_path.is_file());
            assert!(fs::metadata(&artifact_path).unwrap().len() > 0);
        }

        // Also test Windres branch with a tiny `.cmd` compiler shim writing `-o <artifact>`.
        let shim = tmp.0.join("fake_windres.cmd");
        fs::write(
            &shim,
            "@echo off\r\nrem consumes -O coff -i in -o out\r\necho COFF>%6\r\nexit /b 0\r\n",
        )
        .unwrap();
        let discovered = find_resource_compiler(
            "windows",
            "gnullvm",
            Some(shim.to_str().unwrap()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(discovered.kind, CompilerKind::Windres);
        let obj = compile_icon_resource(
            &resolve_icon_path(&manifest_dir).unwrap(),
            &tmp.0.join("wr_out"),
            &discovered,
        )
        .unwrap();
        assert_eq!(obj.file_name().unwrap(), "ladon_icon.o");

        // Also verify compile_icon_with_env branches (non-windows, missing env vars, valid windows).
        assert!(compile_icon_with_env(|_| None).is_empty());
        assert!(compile_icon_with_env(|k| match k {
            "CARGO_CFG_TARGET_OS" => Some("windows".into()),
            _ => None,
        })
        .is_empty());
        assert!(compile_icon_with_env(|k| match k {
            "CARGO_CFG_TARGET_OS" => Some("windows".into()),
            "CARGO_MANIFEST_DIR" => Some(manifest_dir.to_string_lossy().into_owned()),
            _ => None,
        })
        .is_empty());
        let ok_lines = compile_icon_with_env(|k| match k {
            "CARGO_CFG_TARGET_OS" => Some("windows".into()),
            "CARGO_CFG_TARGET_ENV" => Some("msvc".into()),
            "CARGO_MANIFEST_DIR" => Some(manifest_dir.to_string_lossy().into_owned()),
            "OUT_DIR" => Some(tmp.0.join("env_out").to_string_lossy().into_owned()),
            "RC" => Some(shim.to_string_lossy().into_owned()),
            _ => None,
        });
        assert!(ok_lines
            .iter()
            .any(|l| l.starts_with("cargo:rustc-link-arg-bins=")));
    }
}
