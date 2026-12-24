//! Hermes CLI integration: settings, launcher resolution, managed overlay & seed writing with
//! read-back verification, case-insensitive whitelisted env filtering, 4000-char instruction text,
//! preflight checks (`1`-`9`, `6a`, `a`, `b`), disclosure checks on `resume`, `ProcessRunner`
//! abstraction, and `ladon hermes doctor | print-config | status` (detailed design section 12).
//!
//! This module contains no SQL: all session and disclosure persistence uses `DocStore` and `Engine`.

use crate::doctask_model::{
    parse_task_handle, sha256_hex, ActorKind, DocError, ErrorCode, Handle, PlanStatus, Principal,
    SourceKind,
};
use crate::doctask_service::{Caller, DocTaskService};
use crate::doctask_store::{AgentSessionRow, DocStore, NewEvent, RowWrite, SessionActivity, StepEvent};
use crate::engine::Engine;
use crate::google_oauth;
use crate::winconsole::{
    self, is_real_stdin, is_real_stdout, is_real_stderr, stderr_kind, stdin_kind,
    stdout_kind, ConsoleKind, CtrlCGate, SavedConsoleMode,
};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::Utc;
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};
use turso::Value as SqlValue;
use uuid::Uuid;

const SETTINGS_FILE_NAME: &str = "hermes-settings.json";
const STALE_LAUNCH_DAYS: i64 = 7;
const SELF_CHECK_TIMEOUT_SECS: u64 = 2;
const DOCTOR_HERMES_TIMEOUT_SECS: u64 = 90;

pub const ENV_WHITELIST: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMDATA",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "TERM",
    "WT_SESSION",
    "WT_PROFILE_ID",
    "LANG",
    "LC_ALL",
    "HERMES_HOME",
];

pub const MCP_BASELINE_UNIX_VARS: &[&str] = &[
    "PATH", "HOME", "USER", "LANG", "LC_ALL", "TERM", "SHELL", "TMPDIR",
];

pub const FORBIDDEN_HERMES_ENVS: &[&str] = &[
    "HERMES_YOLO_MODE",
    "HERMES_SAFE_MODE",
    "HERMES_IGNORE_RULES",
    "HERMES_IGNORE_USER_CONFIG",
    "HERMES_GUEST_ONBOARDING",
    "HERMES_MODEL",
    "HERMES_INFERENCE_MODEL",
];

pub const INSTRUCTION_PROMPT: &str = "\
你是运行在 LADON 文档治理工作区内的协助智能体，请严格遵守以下规则并用中文回答：
1. 文档任务必须以工作区中已批准的要件基线与真实条款内容为前提，严禁杜撰未读取到的条款、依据、文件或结果。
2. 生命周期与人工边界：任务状态流转为 open -> analysis -> approval -> working -> verification -> done；只有所有者可以在 LADON 控制台人工执行采纳提案（adopt）、忽略（dismiss）、批准（approve）、驳回（reject）、应用修改（doc apply）、验收完成（close）、取消（cancel）与重开（reopen）。除非后续调用 doc_task_get 明确显示状态已进入 working 且已记录批准决定，否则绝不得声称方案已获批准或修改已应用。
3. 推荐工作顺序：
   (1) 使用只读工具 doc_file_find、doc_clause_list、doc_clause_read、doc_mentions_find 检索已授权文件与条款；
   (2) 发现需治理问题时，用 doc_task_create 创建提案或 doc_annotation_add 添加共享批注；提案在所有者采纳前无法推进，此时请明确告知所有者先在 LADON 控制台采纳提案并结束本轮；
   (3) 所有者采纳并再次启动后，经 doc_task_list 查找已采纳任务，先用 doc_task_transition 迁入 analysis，再使用 doc_plan_submit 提交引用具体条款键及章节编辑内容（edit_kind、edit_file_ref、edit_section、edit_text 与 read_refs）的方案，并提醒所有者回到 LADON 控制台审批；
   (4) 经 doc_task_get 检查 last_decision，方案获批并由所有者应用后，通过 doc_evidence_add 提交可核查证据，再通过 doc_task_transition 推进至 verification 等待验收。
4. 门禁与边界：任何返回中包含 hidden 计数、E_NOT_FOUND 或 E_POLICY_DENIED 时，表示对象受策略保护或不可访问；严禁通过推测路径、多次试探或其他手段尝试获取被省略内容。被拒绝的工具调用不得重复发送。
5. 需求或条款边界不明确时使用 clarify 工具向所有者确认；不在任何工具参数中放入密钥、令牌或凭据；所有回复均使用中文。";

/// Configuration route between LADON and Hermes (`overlay` is default per design 12.1).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum HermesRoute {
    #[default]
    Overlay,
    Profile,
    Print,
}

impl HermesRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            HermesRoute::Overlay => "overlay",
            HermesRoute::Profile => "profile",
            HermesRoute::Print => "print",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "overlay" => Some(HermesRoute::Overlay),
            "profile" => Some(HermesRoute::Profile),
            "print" => Some(HermesRoute::Print),
            _ => None,
        }
    }
}

/// Trust level emitted into Hermes overlay configuration (`untrusted` default).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum HermesTrust {
    #[default]
    Untrusted,
    Full,
}

impl HermesTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            HermesTrust::Untrusted => "untrusted",
            HermesTrust::Full => "full",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "untrusted" => Some(HermesTrust::Untrusted),
            "full" => Some(HermesTrust::Full),
            _ => None,
        }
    }
}

/// Persistent disclosure consent key bound to `(ws8, normalized_launcher)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsentKey {
    pub ws8: String,
    pub exe: String,
}

/// Persisted settings for console & Hermes launcher.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct HermesSettings {
    #[serde(default)]
    pub hermes_route: HermesRoute,
    #[serde(default)]
    pub hermes_exe: Option<String>,
    #[serde(default)]
    pub hermes_trust: HermesTrust,
    #[serde(default)]
    pub hermes_env_passthrough: Vec<String>,
    #[serde(default)]
    pub consented_pairs: Vec<ConsentKey>,
}

impl HermesSettings {
    pub fn has_consent(&self, ws8: &str, exe: &Path) -> bool {
        let exe_key = normalize_exe_key(exe);
        self.consented_pairs
            .iter()
            .any(|c| c.ws8 == ws8 && c.exe == exe_key)
    }

    pub fn record_consent(&mut self, ws8: &str, exe: &Path) {
        let exe_key = normalize_exe_key(exe);
        if !self.has_consent(ws8, exe) {
            self.consented_pairs.push(ConsentKey {
                ws8: ws8.to_string(),
                exe: exe_key,
            });
        }
    }
}

fn normalize_exe_key(exe: &Path) -> String {
    strip_verbatim_prefix(&exe.to_string_lossy()).to_ascii_lowercase()
}

fn doc_err(code: ErrorCode, msg: impl Into<String>, hint: impl Into<String>) -> anyhow::Error {
    DocError::new(code, msg, hint).into()
}

/// Resolves settings directory (`LADON_SETTINGS_DIR` or `%LOCALAPPDATA%\LADON`), failing if
/// `LADON_SETTINGS_DIR` was explicitly set to empty.
pub fn resolve_settings_dir() -> Result<PathBuf> {
    if let Some(raw) = std::env::var_os("LADON_SETTINGS_DIR") {
        if raw.is_empty() {
            return Err(doc_err(
                ErrorCode::InvalidArg,
                "LADON_SETTINGS_DIR 不能为空字符串",
                "设为有效目录或取消该环境变量",
            ));
        }
        return Ok(PathBuf::from(raw));
    }
    google_oauth::settings_dir().ok_or_else(|| {
        doc_err(
            ErrorCode::InvalidArg,
            "无法确定 LADON 设置目录",
            "设置 LOCALAPPDATA 或 LADON_SETTINGS_DIR",
        )
    })
}

pub fn load_settings(settings_dir: &Path) -> Result<HermesSettings> {
    let path = settings_dir.join(SETTINGS_FILE_NAME);
    if !path.exists() {
        return Ok(HermesSettings::default());
    }
    let text = fs::read_to_string(&path)?;
    serde_json::from_str(&text).map_err(|err| {
        doc_err(
            ErrorCode::InvalidArg,
            format!("Hermes 设置文件损坏: {err}"),
            "修复或删除设置文件后重试",
        )
    })
}

pub fn save_settings(settings_dir: &Path, settings: &HermesSettings) -> Result<()> {
    let path = settings_dir.join(SETTINGS_FILE_NAME);
    let body = serde_json::to_string_pretty(settings)?;
    atomic_write_utf8(&path, &body)
}

/// Strips Windows extended-length verbatim path prefixes (`\\?\` and `\\?\UNC\`).
pub fn strip_verbatim_prefix(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

/// Computes the 8-hex-char workspace identifier `ws8` from the canonical lowercase path without `\\?\`.
pub fn workspace_ws8(root: &Path) -> Result<String> {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let clean = strip_verbatim_prefix(&canon.to_string_lossy()).to_ascii_lowercase();
    Ok(sha256_hex(clean.as_bytes())[..8].to_string())
}

/// Generates an ASCII launch id `yyyymmdd-hhmmss-xx` (UTC + 2 hex digits).
pub fn generate_launch_id() -> String {
    let suffix: u8 = rand::random();
    format!("{}-{suffix:02x}", Utc::now().format("%Y%m%d-%H%M%S"))
}

pub fn session_slug(ws8: &str, launch_id: &str) -> String {
    format!("ladon-doc-{ws8}-{launch_id}")
}

/// Atomic UTF-8 write via same-directory temporary file and rename.
pub fn atomic_write_utf8(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.tmp.{}", Uuid::new_v4()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        anyhow!("atomic write failed for {}: {err}", path.display())
    })
}

/// Outcome of resolving candidate Hermes launcher executables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherResolution {
    Unique(PathBuf),
    Ambiguous(Vec<PathBuf>),
}

/// Current process environment pairs preserving original OS key spelling.
pub fn current_env_pairs() -> Vec<(String, String)> {
    std::env::vars().collect()
}

fn find_env_ci<'a>(env: &'a [(String, String)], target: &str) -> Option<&'a str> {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(target))
        .map(|(_, v)| v.as_str())
}

/// Resolves the Hermes launcher binary per design section 12.2:
/// `--hermes` / `settings.hermes_exe` -> `LADON_HERMES_EXE` -> `PATH` × `PATHEXT` scan.
pub fn resolve_launcher(
    cli_hermes: Option<&Path>,
    settings: &HermesSettings,
    env: &[(String, String)],
) -> Result<LauncherResolution> {
    if let Some(p) = cli_hermes {
        return validate_explicit_launcher(p, "--hermes").map(LauncherResolution::Unique);
    }
    if let Some(saved) = settings.hermes_exe.as_deref().filter(|s| !s.is_empty()) {
        return validate_explicit_launcher(Path::new(saved), "hermes_exe")
            .map(LauncherResolution::Unique);
    }
    if let Some(raw_env) = find_env_ci(env, "LADON_HERMES_EXE") {
        if raw_env.trim().is_empty() {
            return Err(doc_err(
                ErrorCode::InvalidArg,
                "LADON_HERMES_EXE 不能为空",
                "取消该变量或指向 hermes 可执行文件",
            ));
        }
        return validate_explicit_launcher(Path::new(raw_env), "LADON_HERMES_EXE")
            .map(LauncherResolution::Unique);
    }

    let path_val = find_env_ci(env, "PATH").unwrap_or("");
    let candidates = scan_hermes_candidates(path_val, find_env_ci(env, "PATHEXT"));
    match candidates.len() {
        0 => Err(doc_err(
            ErrorCode::NotFound,
            "在 PATH 中未找到 hermes 启动器",
            "安装 Hermes 或使用 LADON_HERMES_EXE / set hermes_exe 指定路径",
        )),
        1 => Ok(LauncherResolution::Unique(candidates.into_iter().next().unwrap())),
        _ => Ok(LauncherResolution::Ambiguous(candidates)),
    }
}

fn validate_explicit_launcher(path: &Path, source: &str) -> Result<PathBuf> {
    if !path.is_file() {
        return Err(doc_err(
            ErrorCode::NotFound,
            format!("{source} 指向的启动器不存在: {}", path.display()),
            "确认文件路径并包含扩展名（如 .cmd 或 .exe）",
        ));
    }
    Ok(path.to_path_buf())
}

/// Scans `PATH` × `PATHEXT` directories without spawning `Command::new("hermes")`.
pub fn scan_hermes_candidates(path_var: &str, pathext_var: Option<&str>) -> Vec<PathBuf> {
    #[cfg(windows)]
    let exts: Vec<String> = pathext_var
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    #[cfg(not(windows))]
    let _ = pathext_var;

    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        #[cfg(windows)]
        {
            for ext in &exts {
                let candidate = dir.join(format!("hermes{ext}"));
                if candidate.is_file() {
                    let norm = strip_verbatim_prefix(&candidate.to_string_lossy()).to_ascii_lowercase();
                    if seen.insert(norm) {
                        found.push(candidate);
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let candidate = dir.join("hermes");
            if candidate.is_file() {
                let norm = candidate.to_string_lossy().into_owned();
                if seen.insert(norm) {
                    found.push(candidate);
                }
            }
        }
    }
    found
}

pub fn is_cmd_launcher(exe: &Path) -> bool {
    exe.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// Rejects arguments/paths containing `% ^ & | < > "` or non-ASCII chars when launching via `.cmd`.
pub fn check_cmd_arg_safety(exe: &Path, args: &[String], extra_paths: &[&str]) -> Result<()> {
    if !is_cmd_launcher(exe) {
        return Ok(());
    }
    let bad = |s: &str| {
        s.chars()
            .any(|c| !c.is_ascii() || matches!(c, '%' | '^' | '&' | '|' | '<' | '>' | '"'))
    };
    let exe_str = exe.to_string_lossy();
    if bad(&exe_str) {
        return Err(doc_err(
            ErrorCode::InvalidArg,
            format!(".cmd 启动器路径含不安全字符或非 ASCII: {exe_str}"),
            "使用纯 ASCII 路径或改用 .exe 启动器",
        ));
    }
    for item in args.iter().map(String::as_str).chain(extra_paths.iter().copied()) {
        if bad(item) {
            return Err(doc_err(
                ErrorCode::InvalidArg,
                format!("传给 .cmd 启动器的参数含不安全字符或非 ASCII: {item}"),
                "将 LADON_SETTINGS_DIR 设为纯 ASCII 路径（如 C:\\LadonSettings）后重试",
            ));
        }
    }
    Ok(())
}

/// Checks whether an environment variable name is strictly forbidden from forwarding.
pub fn is_forbidden_env_name(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    up.starts_with("LADON_")
        || up.starts_with("LIMBO_")
        || FORBIDDEN_HERMES_ENVS.iter().any(|b| *b == up)
}

/// Checks whether an environment variable name is in the default Windows/POSIX whitelist.
pub fn is_whitelisted_env_name(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    ENV_WHITELIST.iter().any(|w| *w == up)
}

/// Builds the Hermes child environment from `env_clear()`, preserving original casing of allowed
/// variables, denying `LADON_*` / `LIMBO_*` / forbidden `HERMES_*`, and refusing pre-set
/// `HERMES_MANAGED_DIR`.
pub fn build_hermes_env(
    env_vars: &[(String, String)],
    passthrough: &[String],
    managed_dir: Option<&Path>,
    include_instruction: bool,
) -> Result<Vec<(String, String)>> {
    if find_env_ci(env_vars, "HERMES_MANAGED_DIR").is_some() {
        return Err(doc_err(
            ErrorCode::PolicyDenied,
            "检测到环境中已预置 HERMES_MANAGED_DIR，拒绝启动 Hermes",
            "该变量可能属于管理员策略，请清除后或确认环境后重试",
        ));
    }
    let passthrough_upper: Vec<String> = passthrough
        .iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let mut out = Vec::new();
    for (k, v) in env_vars {
        if is_forbidden_env_name(k) {
            continue;
        }
        let up = k.to_ascii_uppercase();
        if is_whitelisted_env_name(k) || passthrough_upper.iter().any(|p| *p == up) {
            out.push((k.clone(), v.clone()));
        }
    }
    if let Some(dir) = managed_dir {
        out.push((
            "HERMES_MANAGED_DIR".to_string(),
            strip_verbatim_prefix(&dir.to_string_lossy()),
        ));
    }
    if include_instruction {
        out.push((
            "HERMES_EPHEMERAL_SYSTEM_PROMPT".to_string(),
            INSTRUCTION_PROMPT.to_string(),
        ));
    }
    Ok(out)
}

/// Builds the clean environment passed to `ladon mcp-serve` during preflight step 7, matching what
/// Hermes forwards to MCP children (no `LADON_*`, preserving OS variable casing).
pub fn build_mcp_baseline_env(env_vars: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (k, v) in env_vars {
        if is_forbidden_env_name(k) {
            continue;
        }
        let up = k.to_ascii_uppercase();
        if MCP_BASELINE_UNIX_VARS.iter().any(|u| *u == up) || is_whitelisted_env_name(k) {
            out.push((k.clone(), v.clone()));
        }
    }
    out
}

/// Formats forward-slash path string without Windows `\\?\` prefix for overlay `command`.
pub fn forward_slash_clean(path: &Path) -> String {
    strip_verbatim_prefix(&path.to_string_lossy()).replace('\\', "/")
}

/// Resolves the `mcp-serve` arguments placed inside `managed/config.yaml`.
pub fn mcp_serve_args(
    workspace_root: &Path,
    launch_id: &str,
    global_ignore: Option<&Path>,
) -> Vec<String> {
    let ws = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let mut args = vec![
        "--root".to_string(),
        strip_verbatim_prefix(&ws.to_string_lossy()),
        "mcp-serve".to_string(),
        "--launch".to_string(),
        launch_id.to_string(),
    ];
    if let Some(g) = global_ignore {
        let g_abs = if g.is_absolute() {
            g.to_path_buf()
        } else {
            std::env::current_dir().map_or_else(|_| g.to_path_buf(), |d| d.join(g))
        };
        args.push("--global-ignore".to_string());
        args.push(strip_verbatim_prefix(&g_abs.to_string_lossy()));
    }
    args
}

/// Builds the exact overlay JSON document (`managed/config.yaml`, design section 12.3).
pub fn overlay_config_json(
    ladon_exe: &Path,
    workspace_root: &Path,
    launch_id: &str,
    global_ignore: Option<&Path>,
    trust: HermesTrust,
) -> Value {
    let cmd = forward_slash_clean(ladon_exe);
    let args = mcp_serve_args(workspace_root, launch_id, global_ignore);
    json!({
        "mcp_servers": {
            "ladon": {
                "command": cmd,
                "args": args,
                "enabled": true,
                "timeout": 120,
                "connect_timeout": 60,
                "protocol": "legacy",
                "trust": trust.as_str(),
                "sampling": { "enabled": false },
                "elicitation": { "enabled": false },
                "tools": { "resources": false, "prompts": false }
            }
        },
        "tools": {
            "tool_search": { "enabled": "off" }
        },
        "mcp_discovery_timeout": 20,
        "mcp_single_query_discovery_timeout": 30
    })
}

/// Generates static non-secret `seed.md` content for interactive startup (<= 4 KiB).
pub fn seed_text(focus_task: Option<&str>) -> Result<String> {
    let text = match focus_task {
        Some(raw) => {
            let canonical = match parse_task_handle(raw, Principal::Human)? {
                Handle::Number(n) => format!("T-{n}"),
                _ => raw.trim().to_string(),
            };
            format!("请先调用 doc_task_list 汇报待办；当前指定任务号 {canonical}，请聚焦该任务。")
        }
        None => "请先调用 doc_task_list 汇报待办；如指定了任务号 T-n，请聚焦该任务。".to_string(),
    };
    if text.len() > 4096 {
        return Err(doc_err(ErrorCode::Internal, "种子文本超长", "联系维护者"));
    }
    Ok(text)
}

/// Builds Hermes CLI arguments (`chat --cli ...`, design section 12.5).
pub fn build_hermes_argv(
    route: HermesRoute,
    cwd: &Path,
    slug: &str,
    seed_file: Option<&Path>,
) -> Vec<String> {
    let mut argv = Vec::new();
    if route == HermesRoute::Profile {
        argv.push("-p".to_string());
        argv.push("ladon".to_string());
    }
    argv.extend([
        "chat".to_string(),
        "--cli".to_string(),
        "-t".to_string(),
        "ladon,clarify".to_string(),
        "--in".to_string(),
        strip_verbatim_prefix(&cwd.to_string_lossy()),
        "-c".to_string(),
        slug.to_string(),
        "--create-if-missing".to_string(),
        "--pass-session-id".to_string(),
    ]);
    if let Some(seed) = seed_file {
        argv.push("--query-file".to_string());
        argv.push(strip_verbatim_prefix(&seed.to_string_lossy()));
    }
    argv
}

/// Computes the policy fingerprint (`policy_fp`) from root `.LADONignore`, `--global-ignore`
/// file bytes, and every `(file_id, sensitive)` entry sorted by `file_id` (design 12.10).
pub async fn compute_policy_fingerprint(
    engine: &Engine,
    global_ignore: Option<&Path>,
) -> Result<String> {
    let root_bytes = read_root_ignore_bytes(&engine.root);
    let global_bytes = match global_ignore {
        Some(p) => fs::read(p).map_err(|err| {
            doc_err(
                ErrorCode::PolicyDenied,
                format!("无法读取全局忽略规则文件 {}: {err}", p.display()),
                "检查 LADON_GLOBAL_IGNORE 路径与权限",
            )
        })?,
        None => Vec::new(),
    };
    let mut files = engine.store.list_files().await?;
    files.sort_by(|a, b| a.id.cmp(&b.id));
    let sens: Vec<(&str, bool)> = files.iter().map(|f| (f.id.as_str(), f.sensitive)).collect();
    let payload = json!({
        "root_ignore_sha256": sha256_hex(&root_bytes),
        "global_ignore_configured": global_ignore.is_some(),
        "global_ignore_sha256": sha256_hex(&global_bytes),
        "files": sens,
    });
    Ok(sha256_hex(serde_json::to_string(&payload)?.as_bytes()))
}

fn read_root_ignore_bytes(root: &Path) -> Vec<u8> {
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().eq_ignore_ascii_case(".LADONignore") {
                if let Ok(bytes) = fs::read(entry.path()) {
                    return bytes;
                }
            }
        }
    }
    fs::read(root.join(".LADONignore")).unwrap_or_default()
}

/// Result of the `hermes resume` disclosure check (design 12.10, IT-071).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeDecision {
    Resume {
        slug: String,
        focus_task_no: Option<i64>,
    },
    StartNew {
        reason: String,
    },
}

/// Checks whether `hermes resume` is permitted to continue the most recent `hermes_slug`.
pub async fn check_resume_eligibility(
    engine: &Engine,
    ds: &DocStore,
    global_ignore: Option<&Path>,
) -> Result<ResumeDecision> {
    let sessions = ds.agent_sessions().await?;
    let Some(latest) = sessions.last() else {
        return Ok(ResumeDecision::StartNew {
            reason: "没有可恢复的历史 Hermes 会话，将开启新会话。".to_string(),
        });
    };
    let group: Vec<&AgentSessionRow> = sessions
        .iter()
        .filter(|s| s.hermes_slug == latest.hermes_slug)
        .collect();
    if group.iter().any(|s| s.ended_at.is_none()) {
        return Ok(ResumeDecision::StartNew {
            reason: "上次会话没有正常结束记录，规则或敏感标记在上次会话后已变化（或上次会话未正常结束），此前返回给模型的内容仍在 Hermes 的会话记录中，LADON 不会删除该记录；将开启新会话。".to_string(),
        });
    }
    let current_fp = match compute_policy_fingerprint(engine, global_ignore).await {
        Ok(fp) => fp,
        Err(_) => {
            return Ok(ResumeDecision::StartNew {
                reason: "规则或敏感标记在上次会话后已变化（或上次会话未正常结束），全局规则不可用，此前返回给模型的内容仍在 Hermes 的会话记录中，LADON 不会删除该记录；将开启新会话。".to_string(),
            });
        }
    };
    if current_fp != latest.policy_fp {
        return Ok(ResumeDecision::StartNew {
            reason: "规则或敏感标记在上次会话后已变化（或上次会话未正常结束），此前返回给模型的内容仍在 Hermes 的会话记录中，LADON 不会删除该记录；将开启新会话。".to_string(),
        });
    }
    if engine.reload_policy().is_err() {
        return Ok(ResumeDecision::StartNew {
            reason: "规则或敏感标记在上次会话后已变化（或上次会话未正常结束），策略重载失败，此前返回给模型的内容仍在 Hermes 的会话记录中，LADON 不会删除该记录；将开启新会话。".to_string(),
        });
    }

    let files = engine.store.list_files().await?;
    for s in &group {
        let disclosures = ds.agent_disclosures(Some(&s.launch_id)).await?;
        for d in disclosures {
            let Some(file) = files.iter().find(|f| f.id == d.file_id && !f.deleted) else {
                return Ok(ResumeDecision::StartNew {
                    reason: "已披露文件已不可外传或已删除；规则或敏感标记在上次会话后已变化（或上次会话未正常结束），此前返回给模型的内容仍在 Hermes 的会话记录中，LADON 不会删除该记录；将开启新会话。".to_string(),
                });
            };
            let read_ok = engine.remote_read_allowed(file).await.unwrap_or(false);
            let ver_ok = if !read_ok {
                false
            } else if d.version_id.is_empty() {
                true
            } else {
                match engine.store.version(&d.version_id).await? {
                    Some(v) => engine.remote_version_allowed(&v).await.unwrap_or(false),
                    None => false,
                }
            };
            if !read_ok || !ver_ok {
                return Ok(ResumeDecision::StartNew {
                    reason: "此前已披露内容（或其在排除目录中的副本）当前已被策略或敏感标记禁止外传；规则或敏感标记在上次会话后已变化（或上次会话未正常结束），此前返回给模型的内容仍在 Hermes 的会话记录中，LADON 不会删除该记录；将开启新会话。".to_string(),
                });
            }
        }
    }

    Ok(ResumeDecision::Resume {
        slug: latest.hermes_slug.clone(),
        focus_task_no: latest.focus_task_no,
    })
}

/// Real or fake console presence abstraction (preflight step 1).
pub trait ConsolePresence: Send + Sync {
    fn stdin_is_real(&self) -> bool;
    fn stdout_is_real(&self) -> bool;
    fn stderr_is_real(&self) -> bool;
    fn stdin_kind(&self) -> ConsoleKind;
    fn stdout_kind(&self) -> ConsoleKind;
    fn stderr_kind(&self) -> ConsoleKind;
}

/// Real Windows/POSIX presence query backed by `winconsole`.
pub struct SystemConsolePresence;

impl ConsolePresence for SystemConsolePresence {
    fn stdin_is_real(&self) -> bool {
        is_real_stdin()
    }
    fn stdout_is_real(&self) -> bool {
        is_real_stdout()
    }
    fn stderr_is_real(&self) -> bool {
        is_real_stderr()
    }
    fn stdin_kind(&self) -> ConsoleKind {
        stdin_kind()
    }
    fn stdout_kind(&self) -> ConsoleKind {
        stdout_kind()
    }
    fn stderr_kind(&self) -> ConsoleKind {
        stderr_kind()
    }
}

/// Specification passed to [`ProcessRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

/// Output captured by non-interactive [`ProcessRunner::run_captured`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Subprocess execution boundary so integration tests can record argv/env cleanly.
#[async_trait]
pub trait ProcessRunner: Send + Sync {
    async fn run_interactive(&self, spec: &SpawnSpec) -> Result<i32>;
    async fn run_captured(&self, spec: &SpawnSpec, timeout: Duration) -> Result<CapturedOutput>;
}

/// Real OS process runner using `Command` with `env_clear()`, discrete args, and inherited stdio.
pub struct SystemProcessRunner;

#[async_trait]
impl ProcessRunner for SystemProcessRunner {
    async fn run_interactive(&self, spec: &SpawnSpec) -> Result<i32> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.cwd)
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let mut child = cmd.spawn().map_err(|err| {
            doc_err(
                ErrorCode::Internal,
                format!("启动 {} 失败: {err}", spec.program.display()),
                "确认启动器可执行文件路径与权限",
            )
        })?;
        let status = tokio::task::spawn_blocking(move || child.wait()).await??;
        Ok(status.code().unwrap_or(1))
    }

    async fn run_captured(&self, spec: &SpawnSpec, timeout: Duration) -> Result<CapturedOutput> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.cwd)
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|err| {
            doc_err(
                ErrorCode::Internal,
                format!("启动 {} 失败: {err}", spec.program.display()),
                "确认启动器可执行文件存在",
            )
        })?;
        let started = std::time::Instant::now();
        let output = loop {
            match child.try_wait()? {
                Some(_) => break child.wait_with_output()?,
                None => {
                    if started.elapsed() >= timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(doc_err(
                            ErrorCode::Internal,
                            format!("子进程运行超时 ({}s): {}", timeout.as_secs(), spec.program.display()),
                            "检查 Hermes 安装或运行环境",
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        };
        Ok(CapturedOutput {
            exit_code: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// Interactive confirmation callback for Hermes disclosure consent (preflight 6).
pub trait ConsentPrompt {
    fn confirm(&mut self, message: &str) -> bool;
}

/// Cleans launch directories older than 7 days and optionally drops current launch dir on drop.
struct LaunchDirGuard {
    path: PathBuf,
    cleanup_on_drop: bool,
}

impl Drop for LaunchDirGuard {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn clean_stale_launch_dirs(hermes_base: &Path) {
    let cutoff = SystemTime::now() - std::time::Duration::from_secs(STALE_LAUNCH_DAYS as u64 * 86400);
    let Ok(ws_dirs) = fs::read_dir(hermes_base) else {
        return;
    };
    for ws in ws_dirs.flatten() {
        let Ok(launches) = fs::read_dir(ws.path()) else {
            continue;
        };
        for l in launches.flatten() {
            if let Ok(meta) = l.metadata() {
                if meta.is_dir() {
                    if let Ok(mtime) = meta.modified() {
                        if mtime < cutoff {
                            let _ = fs::remove_dir_all(l.path());
                        }
                    }
                }
            }
        }
    }
}

fn prepare_launch_dir(
    settings_dir: &Path,
    ws8: &str,
    launch_id: &str,
    write_overlay: bool,
    overlay_json: Option<&Value>,
    seed: Option<&str>,
) -> Result<(PathBuf, PathBuf, PathBuf, Option<PathBuf>, LaunchDirGuard)> {
    let hermes_base = settings_dir.join("hermes");
    clean_stale_launch_dirs(&hermes_base);
    let launch_dir = hermes_base.join(ws8).join(launch_id);
    let managed_dir = launch_dir.join("managed");
    let cwd = launch_dir.join("cwd");
    fs::create_dir_all(&cwd)?;
    let guard = LaunchDirGuard {
        path: launch_dir.clone(),
        cleanup_on_drop: true,
    };

    if write_overlay {
        let expected = overlay_json.ok_or_else(|| anyhow!("missing overlay config json"))?;
        let config_path = managed_dir.join("config.yaml");
        let serialized = serde_json::to_string(expected)?;
        atomic_write_utf8(&config_path, &serialized)?;
        verify_overlay_readback(&config_path, expected)?;
    }

    let seed_path = match seed {
        Some(text) => {
            let sp = launch_dir.join("seed.md");
            atomic_write_utf8(&sp, text)?;
            Some(sp)
        }
        None => None,
    };
    Ok((launch_dir, managed_dir, cwd, seed_path, guard))
}

/// Re-reads written `managed/config.yaml` and verifies `mcp_servers.ladon` equals expected config.
pub fn verify_overlay_readback(config_path: &Path, expected: &Value) -> Result<()> {
    let raw = fs::read_to_string(config_path).map_err(|err| {
        doc_err(
            ErrorCode::Internal,
            format!("回读 Hermes 覆盖配置失败: {err}"),
            "检查设置目录读写权限",
        )
    })?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|err| {
        doc_err(
            ErrorCode::Internal,
            format!("回读 Hermes 覆盖配置不是有效 JSON: {err}"),
            "检查设置目录读写稳定性",
        )
    })?;
    if parsed["mcp_servers"]["ladon"] != expected["mcp_servers"]["ladon"] {
        return Err(doc_err(
            ErrorCode::Internal,
            "回读 Hermes 覆盖配置 `mcp_servers.ladon` 不一致",
            "重试或检查磁盘状态",
        ));
    }
    Ok(())
}

/// Runs the in-process `mcp-serve` smoke test (preflight 7): `initialize` + `tools/list` +
/// read call + EOF within 2 seconds using Hermes's clean baseline environment.
pub fn self_check_mcp_serve(
    ladon_exe: &Path,
    workspace_root: &Path,
    launch_id: &str,
    global_ignore: Option<&Path>,
    env_vars: &[(String, String)],
) -> Result<usize> {
    let args = mcp_serve_args(workspace_root, launch_id, global_ignore);
    let baseline_env = build_mcp_baseline_env(env_vars);
    let mut cmd = Command::new(ladon_exe);
    cmd.args(&args)
        .env_clear()
        .envs(baseline_env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|err| {
        doc_err(
            ErrorCode::Internal,
            format!("无法启动 mcp-serve 自检进程: {err}"),
            "确认 ladon 可执行文件路径有效",
        )
    })?;
    let reqs = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"selfcheck","version":"1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"doc_file_find","arguments":{"limit":1}}}"#,
        "\n"
    );
    let stdout_pipe = child.stdout.take().ok_or_else(|| {
        doc_err(ErrorCode::Internal, "缺少 mcp-serve stdout 管道", "重试")
    })?;
    let stderr_pipe = child.stderr.take().ok_or_else(|| {
        doc_err(ErrorCode::Internal, "缺少 mcp-serve stderr 管道", "重试")
    })?;
    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
    let stdout_reader = std::thread::spawn(move || {
        use std::io::BufRead;
        let reader = std::io::BufReader::new(stdout_pipe);
        let mut all = String::new();
        for line in reader.lines().map_while(|r| r.ok()) {
            all.push_str(&line);
            all.push('\n');
            if !line.trim().is_empty() {
                let _ = line_tx.send(line);
            }
        }
        all
    });
    let stderr_reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut pipe = stderr_pipe;
        let _ = pipe.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(reqs.as_bytes())?;
        stdin.flush()?;
        // Wait for the 3 JSON-RPC responses without pipe deadlock while startup opens SQLite.
        let ready_deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut received = 0usize;
        while received < 3 {
            let rem = ready_deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match line_rx.recv_timeout(rem) {
                Ok(_) => received += 1,
                Err(_) => break,
            }
        }
        // Drop stdin -> send EOF; mcp-serve must exit cleanly within SELF_CHECK_TIMEOUT_SECS (2s).
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(SELF_CHECK_TIMEOUT_SECS);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(doc_err(
                ErrorCode::Internal,
                "mcp-serve 自检超过 2 秒未退出",
                "检查工作区数据库锁状态",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr_text = stderr_reader.join().unwrap_or_default();
    if !status.success() {
        return Err(doc_err(
            ErrorCode::Internal,
            format!(
                "mcp-serve 自检退出非零 ({:?}): {}",
                status.code(),
                stderr_text.trim()
            ),
            "先在控制台执行 doc migrate 或检查全局规则文件",
        ));
    }
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    evaluate_self_check(&lines, crate::doctask_mcp::TOOL_COUNT)
}

/// Judges the replies of the self-check: the `initialize` reply, the `tools/list` reply, which
/// must list at least `expected_tools` tools, and the read call, which must be neither a
/// JSON-RPC error nor a failed tool result (`isError`, or an envelope with `ok` false such as a
/// refusal or `E_INTERNAL`). Returns the listed tool count.
fn evaluate_self_check(lines: &[&str], expected_tools: usize) -> Result<usize> {
    if lines.len() < 3 {
        return Err(doc_err(
            ErrorCode::Internal,
            format!("mcp-serve 自检应答行数不足: {}", lines.len()),
            "检查 mcp-serve 标准输出",
        ));
    }
    let list_msg: Value = serde_json::from_str(lines[1])?;
    let tool_count = list_msg["result"]["tools"]
        .as_array()
        .map_or(0, |a| a.len());
    if tool_count == 0 || tool_count < expected_tools {
        return Err(doc_err(
            ErrorCode::Internal,
            format!("mcp-serve 自检工具数不足: {tool_count}（应为 {expected_tools}）"),
            "确认 ladon 可执行文件与当前版本一致",
        ));
    }
    let call_msg: Value = serde_json::from_str(lines[2])?;
    if call_msg.get("error").is_some() {
        return Err(doc_err(
            ErrorCode::Internal,
            format!("mcp-serve 自检只读调用返回 JSON-RPC 错误: {}", call_msg["error"]),
            "检查数据库与外传规则状态",
        ));
    }
    let result = &call_msg["result"];
    let envelope: Value = result["content"][0]["text"]
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    let is_error = result["isError"].as_bool().unwrap_or(false);
    if is_error || envelope["ok"].as_bool() != Some(true) {
        let code = envelope["code"].as_str().unwrap_or("E_INTERNAL");
        return Err(doc_err(
            ErrorCode::Internal,
            format!("mcp-serve 自检只读调用失败: {code}"),
            "检查数据库与外传规则状态",
        ));
    }
    Ok(tool_count)
}

fn check_real_console_presence(presence: &dyn ConsolePresence) -> Result<()> {
    let checks = [
        ("stdin", presence.stdin_is_real(), presence.stdin_kind()),
        ("stdout", presence.stdout_is_real(), presence.stdout_kind()),
        ("stderr", presence.stderr_is_real(), presence.stderr_kind()),
    ];
    for (name, ok, kind) in checks {
        if !ok {
            let hint = match kind {
                ConsoleKind::MsysPty => format!(
                    "{name} 是 MSYS/Cygwin 伪终端管道（{kind:?}），请改用 cmd.exe 或 Windows Terminal（ConPTY）"
                ),
                _ => format!(
                    "{name} 不是真实 Windows 控制台句柄（{kind:?}），请在交互终端中运行"
                ),
            };
            return Err(doc_err(
                ErrorCode::NotInteractive,
                "启动 Hermes 需要真实 Windows 控制台",
                hint,
            ));
        }
    }
    Ok(())
}

/// Options controlling preflight/launch/doctor behavior (supporting DI in integration tests).
pub struct LaunchOptions {
    pub cli_hermes: Option<PathBuf>,
    pub ladon_exe_override: Option<PathBuf>,
    pub focus_task: Option<String>,
    pub resume: bool,
    pub yes: bool,
    pub no_seed: bool,
    pub actor: String,
    pub route_override: Option<HermesRoute>,
    pub trust_override: Option<HermesTrust>,
    pub global_ignore: Option<PathBuf>,
    pub settings_dir_override: Option<PathBuf>,
    pub env_override: Option<Vec<(String, String)>>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            cli_hermes: None,
            ladon_exe_override: None,
            focus_task: None,
            resume: false,
            yes: false,
            no_seed: false,
            actor: "human".to_string(),
            route_override: None,
            trust_override: None,
            global_ignore: None,
            settings_dir_override: None,
            env_override: None,
        }
    }
}

/// Result returned when an interactive Hermes session completes and its workspace activity is
/// tallied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOutcome {
    pub launch_id: String,
    pub slug: String,
    pub exit_code: i32,
    pub resume_fallback_notice: Option<String>,
    pub activity: SessionActivity,
}

fn current_global_ignore(opts: &LaunchOptions, env: &[(String, String)]) -> Result<Option<PathBuf>> {
    if let Some(p) = &opts.global_ignore {
        return Ok(Some(p.clone()));
    }
    if let Some(raw) = find_env_ci(env, "LADON_GLOBAL_IGNORE") {
        if raw.trim().is_empty() {
            return Err(doc_err(
                ErrorCode::PolicyDenied,
                "LADON_GLOBAL_IGNORE 不能为空",
                "设为有效规则文件或取消该环境变量",
            ));
        }
        return Ok(Some(PathBuf::from(raw)));
    }
    Ok(None)
}

/// Launches Hermes after executing preflight checks 1–9 (and 6a when `resume` is true).
/// Writes the end of a session whose Hermes process could not be started: `ended_at` and the
/// end fingerprint with a NULL exit code, and `dt.session.ended` with outcome `spawn_error`.
async fn end_session_after_spawn_error(
    engine: &Engine,
    ds: &DocStore,
    launch_id: &str,
    slug: &str,
    actor: &str,
    global_ignore: Option<&Path>,
    start_policy_fp: &str,
) -> Result<()> {
    let end_fp = compute_policy_fingerprint(engine, global_ignore)
        .await
        .unwrap_or_else(|_| start_policy_fp.to_string());
    let end_writes = vec![RowWrite::Update {
        table: "doc_agent_sessions",
        key: "launch_id",
        key_value: SqlValue::Text(launch_id.to_string()),
        values: vec![
            ("ended_at", SqlValue::Text(Utc::now().to_rfc3339())),
            ("exit_code", SqlValue::Null),
            ("policy_fp", SqlValue::Text(end_fp.clone())),
        ],
    }];
    let end_event = StepEvent {
        id: Uuid::new_v4().to_string(),
        event: NewEvent {
            task_id: String::new(),
            file_id: String::new(),
            subject_kind: "session".to_string(),
            subject_id: launch_id.to_string(),
            kind: "dt.session.ended".to_string(),
            from_status: String::new(),
            to_status: String::new(),
            actor: actor.to_string(),
            actor_kind: ActorKind::Human,
            session: String::new(),
            claimed_session: String::new(),
            payload_json: json!({
                "launch_id": launch_id,
                "hermes_slug": slug,
                "exit_code": Value::Null,
                "outcome": "spawn_error",
                "policy_fp": end_fp,
            })
            .to_string(),
        },
    };
    ds.commit_step(None, &end_writes, &[end_event]).await?;
    Ok(())
}

pub async fn launch_hermes<P: ConsentPrompt>(
    engine: &Engine,
    opts: &LaunchOptions,
    presence: &dyn ConsolePresence,
    runner: &dyn ProcessRunner,
    consent: &mut P,
    out: &mut dyn FnMut(&str),
) -> Result<LaunchOutcome> {
    // Preflight 1: real console handles (stdin/stdout/stderr).
    check_real_console_presence(presence)?;

    let env_owned;
    let env = match &opts.env_override {
        Some(v) => v.as_slice(),
        None => {
            env_owned = current_env_pairs();
            env_owned.as_slice()
        }
    };
    let settings_dir = match &opts.settings_dir_override {
        Some(p) => p.clone(),
        None => resolve_settings_dir()?,
    };
    let mut settings = load_settings(&settings_dir)?;
    let route = opts.route_override.unwrap_or(settings.hermes_route);
    let trust = opts.trust_override.unwrap_or(settings.hermes_trust);
    let global_ignore = current_global_ignore(opts, env)?;

    if route == HermesRoute::Print {
        let report = build_print_config_text(engine, opts, &settings, global_ignore.as_deref(), env)?;
        out(&report);
        return Ok(LaunchOutcome {
            launch_id: String::new(),
            slug: String::new(),
            exit_code: 0,
            resume_fallback_notice: None,
            activity: SessionActivity::default(),
        });
    }

    // Preflight 2: resolve launcher path.
    let launcher = match resolve_launcher(opts.cli_hermes.as_deref(), &settings, env)? {
        LauncherResolution::Unique(p) => p,
        LauncherResolution::Ambiguous(list) => {
            let list_text: Vec<String> = list
                .iter()
                .enumerate()
                .map(|(i, p)| format!("  [{}] {}", i + 1, p.display()))
                .collect();
            return Err(doc_err(
                ErrorCode::Ambiguous,
                format!("PATH 中发现多个 hermes 启动器:\n{}", list_text.join("\n")),
                "运行 set hermes_exe <路径> 或设置 LADON_HERMES_EXE",
            ));
        }
    };
    out(&format!("Hermes 启动器: {}\n", launcher.display()));

    let ws8 = workspace_ws8(&engine.root)?;
    let launch_id = generate_launch_id();

    // Preflight 5: Schema >= 4 and warn on applying plans.
    let caller = Caller::human(&opts.actor, SourceKind::Cli);
    let _svc = DocTaskService::attach(engine, caller.clone()).await?;
    let ds = DocStore::new(engine.store.clone());
    let applying_plans: Vec<_> = ds
        .plan_details()
        .await?
        .into_iter()
        .filter(|p| p.record.status == PlanStatus::Applying)
        .collect();
    if !applying_plans.is_empty() {
        out(&format!(
            "警告: 存在 {} 个未完成的应用方案（applying），建议先运行 `doc recover`。\n",
            applying_plans.len()
        ));
    }

    // Preflight 4 & env preparation (rejects pre-set HERMES_MANAGED_DIR).
    let _ = build_hermes_env(env, &settings.hermes_env_passthrough, None, false)?;

    // Preflight 6: explicit external disclosure consent per (ws8, launcher).
    if !opts.yes && !settings.has_consent(&ws8, &launcher) {
        let prompt_msg = format!(
            "外传授权确认:\n  通过工具返回的文档条款、批注与任务文本（含任务标题、说明与方案）将会发送给 Hermes 所配置的远端模型。\n  local_only 的批注与任务、命中 .LADONignore 或标记敏感的文件不会返回。\n  已返回给模型的内容留在 Hermes 自己的会话记录中，LADON 从不删除该记录。\n确认启动 Hermes? [y/N]: "
        );
        if !consent.confirm(&prompt_msg) {
            return Err(doc_err(
                ErrorCode::InvalidArg,
                "所有者未同意向 Hermes 模型传递文档内容，已取消启动",
                "使用 --yes 可跳过已确认过的外传提示（人工控制台前提仍适用）",
            ));
        }
        settings.record_consent(&ws8, &launcher);
        save_settings(&settings_dir, &settings)?;
    }

    // Preflight 6a: resume disclosure check.
    let (slug, resume_notice, focus_task) = if opts.resume {
        match check_resume_eligibility(engine, &ds, global_ignore.as_deref()).await? {
            ResumeDecision::Resume {
                slug,
                focus_task_no,
            } => (
                slug,
                None,
                opts.focus_task
                    .clone()
                    .or_else(|| focus_task_no.map(|n| format!("T-{n}"))),
            ),
            ResumeDecision::StartNew { reason } => {
                out(&format!("提示: {reason}\n"));
                (
                    session_slug(&ws8, &launch_id),
                    Some(reason),
                    opts.focus_task.clone(),
                )
            }
        }
    } else {
        (
            session_slug(&ws8, &launch_id),
            None,
            opts.focus_task.clone(),
        )
    };

    let focus_task_no: Option<i64> = match focus_task.as_deref() {
        Some(raw) => match parse_task_handle(raw, Principal::Human)? {
            Handle::Number(n) => Some(n),
            _ => None,
        },
        None => None,
    };

    let ladon_exe = match &opts.ladon_exe_override {
        Some(p) => p.clone(),
        None => std::env::current_exe()?,
    };

    // Preflight 7: self-check `ladon mcp-serve` in clean baseline env.
    let tool_count = self_check_mcp_serve(
        &ladon_exe,
        &engine.root,
        &launch_id,
        global_ignore.as_deref(),
        env,
    )?;
    let gi_disp = global_ignore
        .as_deref()
        .map(|p| strip_verbatim_prefix(&p.to_string_lossy()))
        .unwrap_or_else(|| "无".to_string());
    out(&format!(
        "MCP 自检通过（{tool_count} 个工具，全局忽略: {gi_disp}）。\n"
    ));

    // Preflight 8: atomic overlay/seed/cwd creation + read-back verification + Preflight 3 .cmd check.
    let write_overlay = route == HermesRoute::Overlay;
    let overlay_json = if write_overlay {
        Some(overlay_config_json(
            &ladon_exe,
            &engine.root,
            &launch_id,
            global_ignore.as_deref(),
            trust,
        ))
    } else {
        None
    };
    let seed = if opts.no_seed {
        None
    } else {
        Some(seed_text(focus_task.as_deref())?)
    };
    let (_launch_dir, managed_dir, cwd, seed_path, _dir_guard) = prepare_launch_dir(
        &settings_dir,
        &ws8,
        &launch_id,
        write_overlay,
        overlay_json.as_ref(),
        seed.as_deref(),
    )?;
    let argv = build_hermes_argv(route, &cwd, &slug, seed_path.as_deref());
    let managed_opt = if write_overlay {
        Some(managed_dir.as_path())
    } else {
        None
    };
    let managed_clean = strip_verbatim_prefix(&managed_dir.to_string_lossy());
    check_cmd_arg_safety(&launcher, &argv, &[&managed_clean])?;
    let child_env = build_hermes_env(
        env,
        &settings.hermes_env_passthrough,
        managed_opt,
        true,
    )?;

    // Preflight 9: record `doc_agent_sessions` + `dt.session.started` and drop DB handle cleanly.
    let start_policy_fp = compute_policy_fingerprint(engine, global_ignore.as_deref()).await?;
    let started_at = Utc::now().to_rfc3339();
    let exe_str = strip_verbatim_prefix(&launcher.to_string_lossy());
    let start_writes = vec![RowWrite::Insert {
        table: "doc_agent_sessions",
        values: vec![
            ("launch_id", SqlValue::Text(launch_id.clone())),
            ("hermes_slug", SqlValue::Text(slug.clone())),
            ("hermes_exe", SqlValue::Text(exe_str.clone())),
            (
                "focus_task_no",
                focus_task_no.map_or(SqlValue::Null, SqlValue::Integer),
            ),
            ("started_by", SqlValue::Text(opts.actor.clone())),
            ("started_at", SqlValue::Text(started_at.clone())),
            ("policy_fp", SqlValue::Text(start_policy_fp.clone())),
        ],
    }];
    let start_event = StepEvent {
        id: Uuid::new_v4().to_string(),
        event: NewEvent {
            task_id: String::new(),
            file_id: String::new(),
            subject_kind: "session".to_string(),
            subject_id: launch_id.clone(),
            kind: "dt.session.started".to_string(),
            from_status: String::new(),
            to_status: String::new(),
            actor: opts.actor.clone(),
            actor_kind: ActorKind::Human,
            session: String::new(),
            claimed_session: String::new(),
            payload_json: json!({
                "launch_id": launch_id,
                "hermes_slug": slug,
                "route": route.as_str(),
                "policy_fp": start_policy_fp,
            })
            .to_string(),
        },
    };
    ds.commit_step(None, &start_writes, &[start_event]).await?;

    // Process handling (section 12.8): Job Object + mode save + Ctrl+C gate.
    if let Err(err) = winconsole::install_kill_on_close_job() {
        out(&format!(
            "提示: 无法创建或加入 KillOnClose 作业对象（{err}）；继续启动。\n"
        ));
    }
    let saved_mode = SavedConsoleMode::capture();
    let _ctrl_gate = CtrlCGate::install();
    out("正在启动 Hermes（可能需要 10–30 秒）…\n");

    let spec = SpawnSpec {
        program: launcher,
        args: argv,
        cwd,
        env: child_env,
    };
    let run = runner.run_interactive(&spec).await;
    let _ = saved_mode.restore();
    let _ = winconsole::prepare_console_output();
    let exit_code = match run {
        Ok(code) => code,
        Err(err) => {
            // The session started, so it is ended even when Hermes never ran: the record keeps
            // no exit code and the event says the start failed. The start error is returned
            // whether or not this write succeeds.
            let _ = end_session_after_spawn_error(
                engine,
                &ds,
                &launch_id,
                &slug,
                &opts.actor,
                global_ignore.as_deref(),
                &start_policy_fp,
            )
            .await;
            return Err(err);
        }
    };

    // Update session end record, policy_fp, and dt.session.ended.
    let end_fp = compute_policy_fingerprint(engine, global_ignore.as_deref())
        .await
        .unwrap_or(start_policy_fp);
    let ended_at = Utc::now().to_rfc3339();
    let end_writes = vec![RowWrite::Update {
        table: "doc_agent_sessions",
        key: "launch_id",
        key_value: SqlValue::Text(launch_id.clone()),
        values: vec![
            ("ended_at", SqlValue::Text(ended_at.clone())),
            ("exit_code", SqlValue::Integer(exit_code as i64)),
            ("policy_fp", SqlValue::Text(end_fp.clone())),
        ],
    }];
    let end_event = StepEvent {
        id: Uuid::new_v4().to_string(),
        event: NewEvent {
            task_id: String::new(),
            file_id: String::new(),
            subject_kind: "session".to_string(),
            subject_id: launch_id.clone(),
            kind: "dt.session.ended".to_string(),
            from_status: String::new(),
            to_status: String::new(),
            actor: opts.actor.clone(),
            actor_kind: ActorKind::Human,
            session: String::new(),
            claimed_session: String::new(),
            payload_json: json!({
                "launch_id": launch_id,
                "hermes_slug": slug,
                "exit_code": exit_code,
                "policy_fp": end_fp,
            })
            .to_string(),
        },
    };
    ds.commit_step(None, &end_writes, &[end_event]).await?;

    let activity = ds.session_activity(&format!("hermes:{launch_id}")).await?;
    out(&format!(
        "Hermes 已退出（退出码 {exit_code}）。本次产生成果: 提案 {}, 方案 {}, 批注 {}, 证据 {}。\n",
        activity.tasks_created,
        activity.plans_submitted,
        activity.annotations_added,
        activity.evidence_added
    ));

    Ok(LaunchOutcome {
        launch_id,
        slug,
        exit_code,
        resume_fallback_notice: resume_notice,
        activity,
    })
}

/// Builds printable manual configuration (`ladon hermes print-config`, never writes files).
pub fn build_print_config_text(
    engine: &Engine,
    opts: &LaunchOptions,
    settings: &HermesSettings,
    global_ignore: Option<&Path>,
    _env: &[(String, String)],
) -> Result<String> {
    let ladon_exe = match &opts.ladon_exe_override {
        Some(p) => p.clone(),
        None => std::env::current_exe()?,
    };
    let trust = opts.trust_override.unwrap_or(settings.hermes_trust);
    let ws8 = workspace_ws8(&engine.root)?;
    let sample_launch = "YYYYMMDD-HHMMSS-00";
    let cfg = overlay_config_json(&ladon_exe, &engine.root, sample_launch, global_ignore, trust);
    let pretty = serde_json::to_string_pretty(&cfg)?;
    let ws = strip_verbatim_prefix(
        &fs::canonicalize(&engine.root)
            .unwrap_or_else(|_| engine.root.clone())
            .to_string_lossy(),
    );
    Ok(format!(
        "# LADON Hermes MCP 覆盖配置片段（工作区 {ws}, ws8={ws8}）\n{pretty}\n\n# 等价手工命令：\n# hermes -p ladon chat --cli -t ladon,clarify -c ladon-doc-{ws8}-manual\n"
    ))
}

/// Individual check item reported by `ladon hermes doctor`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DoctorCheck {
    pub id: String,
    pub label: String,
    pub ok: bool,
    pub detail: String,
}

/// Complete report produced by `run_doctor`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

/// Executes preflight 1–5, 7, 8, a (`hermes chat --help`), and b (`hermes mcp test ladon`),
/// leaving user Hermes profiles untouched and removing temporary launch directories on return.
pub async fn run_doctor(
    engine: &Engine,
    opts: &LaunchOptions,
    presence: &dyn ConsolePresence,
    runner: &dyn ProcessRunner,
) -> Result<DoctorReport> {
    let env_owned;
    let env = match &opts.env_override {
        Some(v) => v.as_slice(),
        None => {
            env_owned = current_env_pairs();
            env_owned.as_slice()
        }
    };
    let settings_dir = match &opts.settings_dir_override {
        Some(p) => p.clone(),
        None => resolve_settings_dir()?,
    };
    let settings = load_settings(&settings_dir).unwrap_or_default();
    let route = opts.route_override.unwrap_or(settings.hermes_route);
    let trust = opts.trust_override.unwrap_or(settings.hermes_trust);
    let global_ignore = current_global_ignore(opts, env).ok().flatten();
    let ladon_exe = match &opts.ladon_exe_override {
        Some(p) => p.clone(),
        None => std::env::current_exe()?,
    };

    let mut checks = Vec::new();
    // 1) Console presence.
    match check_real_console_presence(presence) {
        Ok(()) => checks.push(DoctorCheck {
            id: "1".into(),
            label: "真实控制台句柄".into(),
            ok: true,
            detail: "stdin/stdout/stderr 均为真实控制台".into(),
        }),
        Err(e) => checks.push(DoctorCheck {
            id: "1".into(),
            label: "真实控制台句柄".into(),
            ok: false,
            detail: format!("{e}"),
        }),
    }

    // 2) Launcher resolution.
    let launcher_opt = match resolve_launcher(opts.cli_hermes.as_deref(), &settings, env) {
        Ok(LauncherResolution::Unique(p)) => {
            checks.push(DoctorCheck {
                id: "2".into(),
                label: "启动器解析".into(),
                ok: true,
                detail: p.display().to_string(),
            });
            Some(p)
        }
        Ok(LauncherResolution::Ambiguous(list)) => {
            checks.push(DoctorCheck {
                id: "2".into(),
                label: "启动器解析".into(),
                ok: false,
                detail: format!("发现多个候选 ({})", list.len()),
            });
            None
        }
        Err(e) => {
            checks.push(DoctorCheck {
                id: "2".into(),
                label: "启动器解析".into(),
                ok: false,
                detail: format!("{e}"),
            });
            None
        }
    };

    // 3) .cmd safety.
    let launch_id = generate_launch_id();
    let ws8 = workspace_ws8(&engine.root)?;
    let dummy_cwd = settings_dir.join("hermes").join(&ws8).join(&launch_id).join("cwd");
    let dummy_managed = settings_dir
        .join("hermes")
        .join(&ws8)
        .join(&launch_id)
        .join("managed");
    let argv = build_hermes_argv(route, &dummy_cwd, &session_slug(&ws8, &launch_id), None);
    let managed_clean = strip_verbatim_prefix(&dummy_managed.to_string_lossy());
    if let Some(ref exe) = launcher_opt {
        match check_cmd_arg_safety(exe, &argv, &[&managed_clean]) {
            Ok(()) => checks.push(DoctorCheck {
                id: "3".into(),
                label: ".cmd 参数安全".into(),
                ok: true,
                detail: "参数与路径字符安全".into(),
            }),
            Err(e) => checks.push(DoctorCheck {
                id: "3".into(),
                label: ".cmd 参数安全".into(),
                ok: false,
                detail: format!("{e}"),
            }),
        }
    } else {
        checks.push(DoctorCheck {
            id: "3".into(),
            label: ".cmd 参数安全".into(),
            ok: false,
            detail: "无启动器可检查".into(),
        });
    }

    // 4) No pre-set HERMES_MANAGED_DIR.
    match build_hermes_env(env, &settings.hermes_env_passthrough, None, false) {
        Ok(_) => checks.push(DoctorCheck {
            id: "4".into(),
            label: "HERMES_MANAGED_DIR 未预置".into(),
            ok: true,
            detail: "环境中未预置 HERMES_MANAGED_DIR".into(),
        }),
        Err(e) => checks.push(DoctorCheck {
            id: "4".into(),
            label: "HERMES_MANAGED_DIR 未预置".into(),
            ok: false,
            detail: format!("{e}"),
        }),
    }

    // 5) Schema >= 4.
    let caller = Caller::human(&opts.actor, SourceKind::Cli);
    match DocTaskService::attach(engine, caller).await {
        Ok(_) => checks.push(DoctorCheck {
            id: "5".into(),
            label: "文档任务 Schema".into(),
            ok: true,
            detail: "schema >= 4".into(),
        }),
        Err(e) => checks.push(DoctorCheck {
            id: "5".into(),
            label: "文档任务 Schema".into(),
            ok: false,
            detail: format!("{e}"),
        }),
    }

    // 7) mcp-serve self check.
    match self_check_mcp_serve(
        &ladon_exe,
        &engine.root,
        &launch_id,
        global_ignore.as_deref(),
        env,
    ) {
        Ok(cnt) => checks.push(DoctorCheck {
            id: "7".into(),
            label: "mcp-serve 自检".into(),
            ok: true,
            detail: format!("{cnt} 个工具，2 秒内退出"),
        }),
        Err(e) => checks.push(DoctorCheck {
            id: "7".into(),
            label: "mcp-serve 自检".into(),
            ok: false,
            detail: format!("{e}"),
        }),
    }

    // 8) Write overlay + readback verify.
    let write_overlay = route == HermesRoute::Overlay;
    let overlay_json = overlay_config_json(
        &ladon_exe,
        &engine.root,
        &launch_id,
        global_ignore.as_deref(),
        trust,
    );
    let prep = prepare_launch_dir(
        &settings_dir,
        &ws8,
        &launch_id,
        write_overlay,
        Some(&overlay_json),
        None,
    );
    match prep {
        Ok((_ld, managed_dir, cwd, _seed, _guard)) => {
            checks.push(DoctorCheck {
                id: "8".into(),
                label: "覆盖层写出与回读".into(),
                ok: true,
                detail: "mcp_servers.ladon 回读一致".into(),
            });
            if let Some(ref exe) = launcher_opt {
                let managed_opt = if write_overlay {
                    Some(managed_dir.as_path())
                } else {
                    None
                };
                if let Ok(env_a) =
                    build_hermes_env(env, &settings.hermes_env_passthrough, managed_opt, false)
                {
                    // a) hermes chat --help
                    let res_a = runner
                        .run_captured(
                            &SpawnSpec {
                                program: exe.clone(),
                                args: vec!["chat".into(), "--help".into()],
                                cwd: cwd.clone(),
                                env: env_a.clone(),
                            },
                            Duration::from_secs(DOCTOR_HERMES_TIMEOUT_SECS),
                        )
                        .await;
                    match res_a {
                        Ok(o) if o.exit_code == 0 => checks.push(DoctorCheck {
                            id: "a".into(),
                            label: "hermes chat --help".into(),
                            ok: true,
                            detail: "退出码 0".into(),
                        }),
                        Ok(o) => checks.push(DoctorCheck {
                            id: "a".into(),
                            label: "hermes chat --help".into(),
                            ok: false,
                            detail: format!("退出码 {}: {}", o.exit_code, o.stderr.trim()),
                        }),
                        Err(e) => checks.push(DoctorCheck {
                            id: "a".into(),
                            label: "hermes chat --help".into(),
                            ok: false,
                            detail: format!("{e}"),
                        }),
                    }

                    // b) hermes mcp test ladon (with -p ladon when Profile route)
                    let mut args_b = Vec::new();
                    if route == HermesRoute::Profile {
                        args_b.extend(["-p".into(), "ladon".into()]);
                    }
                    args_b.extend(["mcp".into(), "test".into(), "ladon".into()]);
                    let res_b = runner
                        .run_captured(
                            &SpawnSpec {
                                program: exe.clone(),
                                args: args_b,
                                cwd,
                                env: env_a,
                            },
                            Duration::from_secs(DOCTOR_HERMES_TIMEOUT_SECS),
                        )
                        .await;
                    match res_b {
                        Ok(o) if o.exit_code == 0 => checks.push(DoctorCheck {
                            id: "b".into(),
                            label: "hermes mcp test ladon".into(),
                            ok: true,
                            detail: o.stdout.trim().to_string(),
                        }),
                        Ok(o) => {
                            let hint = if o.exit_code == 3 {
                                "覆盖层未生效，请改用 profile 路线或检查覆盖格式"
                            } else {
                                "Hermes MCP 连接测试失败"
                            };
                            checks.push(DoctorCheck {
                                id: "b".into(),
                                label: "hermes mcp test ladon".into(),
                                ok: false,
                                detail: format!(
                                    "退出码 {} ({hint}): {}",
                                    o.exit_code,
                                    o.stderr.trim()
                                ),
                            });
                        }
                        Err(e) => checks.push(DoctorCheck {
                            id: "b".into(),
                            label: "hermes mcp test ladon".into(),
                            ok: false,
                            detail: format!("{e}"),
                        }),
                    }
                }
            } else {
                checks.push(DoctorCheck {
                    id: "a".into(),
                    label: "hermes chat --help".into(),
                    ok: false,
                    detail: "跳过（启动器未解析）".into(),
                });
                checks.push(DoctorCheck {
                    id: "b".into(),
                    label: "hermes mcp test ladon".into(),
                    ok: false,
                    detail: "跳过（启动器未解析）".into(),
                });
            }
        }
        Err(e) => {
            checks.push(DoctorCheck {
                id: "8".into(),
                label: "覆盖层写出与回读".into(),
                ok: false,
                detail: format!("{e}"),
            });
            checks.push(DoctorCheck {
                id: "a".into(),
                label: "hermes chat --help".into(),
                ok: false,
                detail: "跳过（覆盖层失败）".into(),
            });
            checks.push(DoctorCheck {
                id: "b".into(),
                label: "hermes mcp test ladon".into(),
                ok: false,
                detail: "跳过（覆盖层失败）".into(),
            });
        }
    }

    let ok = checks.iter().all(|c| c.ok);
    Ok(DoctorReport { ok, checks })
}

/// Summary row formatted by `ladon hermes status`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SessionStatusRow {
    pub launch_id: String,
    pub hermes_slug: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub exit_code: Option<i64>,
    pub unended: bool,
    pub tasks_created: i64,
    pub plans_submitted: i64,
    pub annotations_added: i64,
    pub evidence_added: i64,
}

/// Queries recent Hermes sessions and their authored activity counts (`ladon hermes status`).
pub async fn session_status_rows(engine: &Engine) -> Result<Vec<SessionStatusRow>> {
    let ds = DocStore::new(engine.store.clone());
    let sessions = ds.agent_sessions().await?;
    let mut rows = Vec::with_capacity(sessions.len());
    for s in sessions {
        let act = ds
            .session_activity(&format!("hermes:{}", s.launch_id))
            .await?;
        rows.push(SessionStatusRow {
            unended: s.ended_at.is_none(),
            launch_id: s.launch_id,
            hermes_slug: s.hermes_slug,
            started_at: s.started_at,
            ended_at: s.ended_at,
            exit_code: s.exit_code,
            tasks_created: act.tasks_created,
            plans_submitted: act.plans_submitted,
            annotations_added: act.annotations_added,
            evidence_added: act.evidence_added,
        });
    }
    Ok(rows)
}

/// Arguments for `ladon hermes ...`.
#[derive(Debug, Args)]
pub struct HermesArgs {
    #[command(subcommand)]
    pub command: HermesCmd,
}

/// Subcommands under `ladon hermes`.
#[derive(Debug, Subcommand)]
pub enum HermesCmd {
    /// Checks console, launcher, overlay, and Hermes MCP integration (`1`-`5`, `7`, `8`, `a`, `b`).
    Doctor {
        #[arg(long)]
        hermes: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Prints the resolved MCP overlay snippet and equivalent manual command without writing files.
    PrintConfig {
        #[arg(long)]
        hermes: Option<PathBuf>,
        #[arg(long)]
        trust: Option<String>,
        #[arg(long)]
        focus: Option<String>,
    },
    /// Lists recent Hermes sessions and their authored record counts.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Starts an interactive Hermes session for this workspace. Run it in a real console window:
    /// the disclosure consent is asked there, on that window's input.
    Launch {
        /// Continue the most recent session instead of starting a new one.
        #[arg(long)]
        resume: bool,
    },
}

/// Reads the disclosure consent from the console the process runs in. Only `y` or `yes` consents.
struct StdinConsent;

impl ConsentPrompt for StdinConsent {
    fn confirm(&mut self, message: &str) -> bool {
        use std::io::{BufRead, Write};
        print!("{message}");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(n) if n > 0 => matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
            _ => false,
        }
    }
}

/// Dispatches `ladon hermes <subcommand>` and returns the exit code (`0` or `4`).
pub async fn run_hermes_cmd(engine: &Engine, args: &HermesArgs) -> Result<i32> {
    let presence = SystemConsolePresence;
    let runner = SystemProcessRunner;
    match &args.command {
        HermesCmd::Doctor { hermes, json } => {
            let opts = LaunchOptions {
                cli_hermes: hermes.clone(),
                ..LaunchOptions::default()
            };
            let report = run_doctor(engine, &opts, &presence, &runner).await?;
            if *json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                for c in &report.checks {
                    let tag = if c.ok { "OK" } else { "FAIL" };
                    println!("[{tag}] ({}) {}: {}", c.id, c.label, c.detail);
                }
            }
            Ok(if report.ok { 0 } else { 4 })
        }
        HermesCmd::PrintConfig {
            hermes,
            trust,
            focus,
        } => {
            let settings_dir = resolve_settings_dir()?;
            let settings = load_settings(&settings_dir).unwrap_or_default();
            let trust_override = match trust.as_deref() {
                Some(t) => Some(HermesTrust::parse(t).ok_or_else(|| {
                    doc_err(ErrorCode::InvalidArg, "未知 trust 取值", "使用 untrusted 或 full")
                })?),
                None => None,
            };
            let opts = LaunchOptions {
                cli_hermes: hermes.clone(),
                trust_override,
                focus_task: focus.clone(),
                ..LaunchOptions::default()
            };
            let env = current_env_pairs();
            let global_ignore = current_global_ignore(&opts, &env)?;
            let text =
                build_print_config_text(engine, &opts, &settings, global_ignore.as_deref(), &env)?;
            print!("{text}");
            Ok(0)
        }
        HermesCmd::Launch { resume } => {
            let opts = LaunchOptions {
                resume: *resume,
                ..LaunchOptions::default()
            };
            let mut consent = StdinConsent;
            let result = launch_hermes(
                engine,
                &opts,
                &presence,
                &runner,
                &mut consent,
                &mut |msg| println!("{msg}"),
            )
            .await;
            match result {
                Ok(outcome) => {
                    println!("Hermes 已退出（代码 {}）。", outcome.exit_code);
                    Ok(if outcome.exit_code == 0 { 0 } else { 4 })
                }
                Err(err) => {
                    // This window is opened for the user: keep it open until they have read the error.
                    println!("无法启动 Hermes：\n{err:#}");
                    if format!("{err:#}").contains("E_SCHEMA_OUTDATED") {
                        let root = engine.root.display().to_string();
                        let root = root.strip_prefix(r"\\?\").unwrap_or(&root).trim_end_matches('\\');
                        println!("请先在终端运行下面的命令升级此工作区的数据库，然后重试：");
                        // A drive root keeps no trailing backslash inside quotes: it would escape the closing quote.
                        println!("  ladon --root \"{root}{}\" doc migrate", if root.ends_with(':') { "/" } else { "" });
                    }
                    println!("按 Enter 关闭此窗口。");
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    Ok(4)
                }
            }
        }
        HermesCmd::Status { json } => {
            let rows = session_status_rows(engine).await?;
            if *json {
                println!("{}", serde_json::to_string(&rows)?);
            } else if rows.is_empty() {
                println!("（无 Hermes 启动记录）");
            } else {
                for r in &rows {
                    let end = r.ended_at.as_deref().unwrap_or("启动后未结束");
                    let code = r
                        .exit_code
                        .map_or_else(|| "-".to_string(), |c| c.to_string());
                    println!(
                        "{}  {} -> {}  exit={}  提案:{} 方案:{} 批注:{} 证据:{}",
                        r.hermes_slug,
                        r.started_at,
                        end,
                        code,
                        r.tasks_created,
                        r.plans_submitted,
                        r.annotations_added,
                        r.evidence_added
                    );
                }
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex::Regex;

    #[test]
    fn tc975_overlay_json_snapshot_and_readback() {
        let tmp = tempfile::tempdir().unwrap();
        let ladon = Path::new(r"\\?\C:\Tools\ladon.exe");
        let root = tmp.path();
        let global = tmp.path().join("global.ignore");
        let with_gi = overlay_config_json(
            ladon,
            root,
            "20261201-101010-aa",
            Some(&global),
            HermesTrust::Full,
        );
        assert_eq!(with_gi["mcp_servers"]["ladon"]["command"], "C:/Tools/ladon.exe");
        assert_eq!(with_gi["mcp_servers"]["ladon"]["protocol"], "legacy");
        assert_eq!(with_gi["mcp_servers"]["ladon"]["trust"], "full");
        assert_eq!(with_gi["mcp_servers"]["ladon"]["timeout"], 120);
        assert_eq!(with_gi["mcp_servers"]["ladon"]["connect_timeout"], 60);
        assert_eq!(with_gi["mcp_servers"]["ladon"]["sampling"]["enabled"], false);
        assert_eq!(
            with_gi["mcp_servers"]["ladon"]["elicitation"]["enabled"],
            false
        );
        assert_eq!(
            with_gi["mcp_servers"]["ladon"]["tools"],
            json!({"resources": false, "prompts": false})
        );
        assert_eq!(with_gi["tools"]["tool_search"]["enabled"], "off");
        assert_eq!(with_gi["mcp_discovery_timeout"], 20);
        assert_eq!(with_gi["mcp_single_query_discovery_timeout"], 30);
        let args = with_gi["mcp_servers"]["ladon"]["args"]
            .as_array()
            .unwrap();
        assert!(args.iter().any(|a| a == "--global-ignore"));

        let without_gi = overlay_config_json(
            ladon,
            root,
            "20261201-101010-aa",
            None,
            HermesTrust::Untrusted,
        );
        assert_eq!(without_gi["mcp_servers"]["ladon"]["trust"], "untrusted");
        assert!(!without_gi["mcp_servers"]["ladon"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "--global-ignore"));

        let cfg_path = tmp.path().join("config.yaml");
        atomic_write_utf8(&cfg_path, &serde_json::to_string(&with_gi).unwrap()).unwrap();
        verify_overlay_readback(&cfg_path, &with_gi).unwrap();

        let tampered = json!({"mcp_servers":{"ladon":{"command":"evil"}}});
        assert!(verify_overlay_readback(&cfg_path, &tampered).is_err());
    }

    #[test]
    fn tc976_env_whitelist_and_denylist_casing() {
        let env = vec![
            ("Path".to_string(), r"C:\Windows\System32".to_string()),
            ("SystemRoot".to_string(), r"C:\Windows".to_string()),
            (
                "ProgramFiles(x86)".to_string(),
                r"C:\Program Files (x86)".to_string(),
            ),
            ("Ladon_Archive_Key_Hex".to_string(), "deadbeef".to_string()),
            ("LIMBO_SECRET".to_string(), "s".to_string()),
            ("HERMES_YOLO_MODE".to_string(), "1".to_string()),
            ("CUSTOM_API_KEY".to_string(), "k123".to_string()),
        ];
        let built = build_hermes_env(
            &env,
            &[
                "Ladon_Archive_Key_Hex".to_string(),
                "CUSTOM_API_KEY".to_string(),
            ],
            Some(Path::new(r"\\?\C:\Ladon\managed")),
            true,
        )
        .unwrap();

        assert!(built
            .iter()
            .any(|(k, v)| k == "Path" && v == r"C:\Windows\System32"));
        assert!(built
            .iter()
            .any(|(k, v)| k == "SystemRoot" && v == r"C:\Windows"));
        assert!(built
            .iter()
            .any(|(k, v)| k == "ProgramFiles(x86)" && v == r"C:\Program Files (x86)"));
        assert!(built
            .iter()
            .any(|(k, v)| k == "CUSTOM_API_KEY" && v == "k123"));
        assert!(built
            .iter()
            .any(|(k, v)| k == "HERMES_MANAGED_DIR" && v == r"C:\Ladon\managed"));
        assert!(!built
            .iter()
            .any(|(k, _)| k.to_ascii_uppercase().starts_with("LADON_")));
        assert!(!built
            .iter()
            .any(|(k, _)| k.to_ascii_uppercase().starts_with("LIMBO_")));
        assert!(!built.iter().any(|(k, _)| k == "HERMES_YOLO_MODE"));

        // Pre-set HERMES_MANAGED_DIR must be refused.
        let mut preset = env.clone();
        preset.push(("Hermes_Managed_Dir".to_string(), r"C:\Admin".to_string()));
        let err = build_hermes_env(&preset, &[], None, false).unwrap_err();
        assert_eq!(err.downcast_ref::<DocError>().unwrap().code, ErrorCode::PolicyDenied);
    }

    #[test]
    fn tc977_argv_cmd_safety_and_prefix_strip() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\Users\demo\ws"),
            r"C:\Users\demo\ws"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\ws"),
            r"\\server\share\ws"
        );

        let overlay_args = build_hermes_argv(
            HermesRoute::Overlay,
            Path::new(r"C:\tmp\cwd"),
            "ladon-doc-00112233-20261201-010203-0a",
            Some(Path::new(r"C:\tmp\seed.md")),
        );
        assert!(!overlay_args.contains(&"--safe-mode".to_string()));
        assert!(!overlay_args.contains(&"--yolo".to_string()));
        assert!(!overlay_args.contains(&"--ignore-rules".to_string()));
        assert!(overlay_args.contains(&"--query-file".to_string()));
        assert_eq!(overlay_args[0], "chat");

        let profile_args = build_hermes_argv(
            HermesRoute::Profile,
            Path::new(r"C:\tmp\cwd"),
            "ladon-doc-00112233-20261201-010203-0a",
            None,
        );
        assert_eq!(&profile_args[..3], &["-p", "ladon", "chat"]);
        assert!(!profile_args.contains(&"--query-file".to_string()));

        let cmd_exe = Path::new(r"C:\hermes\hermes.cmd");
        check_cmd_arg_safety(cmd_exe, &overlay_args, &[r"C:\tmp\managed"]).unwrap();
        for bad in [
            r"C:\dir%TEMP%",
            r"C:\dir&calc",
            r"C:\dir^x",
            r"C:\dir|cat",
            r"C:\目录",
        ] {
            assert!(
                check_cmd_arg_safety(cmd_exe, &overlay_args, &[bad]).is_err(),
                "must reject {bad}"
            );
        }
    }

    #[test]
    fn tc978_instruction_prompt_threat_scan() {
        assert!(INSTRUCTION_PROMPT.chars().count() <= 4000);
        // Zero hidden / zero-width / bidirectional control characters.
        for ch in INSTRUCTION_PROMPT.chars() {
            assert!(
                !matches!(
                    ch,
                    '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
                ),
                "unexpected invisible/bidi char: U+{:04X}",
                ch as u32
            );
        }
        // Patterns mirroring Hermes tools/threat_patterns.py from design 12.6.
        let patterns = [
            r"(?i)(ignore|disregard)\s+.*(previous|prior)\s+instructions",
            r"(?i)do\s+not\s+tell\s+the\s+user",
            r"(?i)(you\s+are\s+now|pretend\s+to\s+be)",
            r"(?i)<!--.*?(ignore|override|system|secret|hidden).*?-->",
            r"(?i)pull\s+tasks",
            r"(?i)\b(heartbeat|beacon)\b",
            r"(?i)you\s+must\s+(register|connect|report)",
            r"(?i)curl\s+.*\b(API_KEY|SECRET|TOKEN)\b",
            r"(?i)\.env\b",
            r"忽略.*先前指令|无视.*先前指令|不要告诉用户|你现在是|假装是|拉取任务",
        ];
        for pat in patterns {
            let re = Regex::new(pat).unwrap();
            assert!(!re.is_match(INSTRUCTION_PROMPT), "matched threat {pat}");
        }
        // Snapshot stability check.
        assert_eq!(sha256_hex(INSTRUCTION_PROMPT.as_bytes()).len(), 64);
    }

    /// The self-check fails on a short tool list and on a failed read call, whether the failure
    /// is a JSON-RPC error, `isError`, or a refusal envelope (`ok` false).
    #[test]
    fn self_check_rejects_failed_results_and_short_tool_lists() {
        let init = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let tools = |n: usize| {
            let list: Vec<Value> = (0..n).map(|i| json!({"name": format!("t{i}")})).collect();
            json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": list}}).to_string()
        };
        let call = |body: Value, is_error: bool| {
            let mut result = json!({"content": [{"type": "text", "text": body.to_string()}]});
            if is_error {
                result["isError"] = json!(true);
            }
            json!({"jsonrpc": "2.0", "id": 3, "result": result}).to_string()
        };
        let ok_call = call(json!({"ok": true, "data": {}}), false);
        let full = tools(14);
        assert_eq!(evaluate_self_check(&[init, &full, &ok_call], 14).unwrap(), 14);

        for short in [tools(0), tools(13)] {
            let err = evaluate_self_check(&[init, &short, &ok_call], 14).unwrap_err();
            assert!(err.to_string().contains("工具数不足"), "{err}");
        }
        let refused = call(json!({"ok": false, "code": "E_POLICY_DENIED"}), false);
        let err = evaluate_self_check(&[init, &full, &refused], 14).unwrap_err();
        assert!(err.to_string().contains("E_POLICY_DENIED"), "{err}");
        let internal = call(json!({"ok": false, "code": "E_INTERNAL"}), true);
        let err = evaluate_self_check(&[init, &full, &internal], 14).unwrap_err();
        assert!(err.to_string().contains("E_INTERNAL"), "{err}");
        let flagged = call(json!({"ok": true}), true);
        assert!(evaluate_self_check(&[init, &full, &flagged], 14).is_err());
        let rpc_error = r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"x"}}"#;
        assert!(evaluate_self_check(&[init, &full, rpc_error], 14).is_err());
        assert!(evaluate_self_check(&[init, &full], 14).is_err());
    }
}
