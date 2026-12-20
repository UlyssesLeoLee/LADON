//! Interactive and scripted LADON console (`ladon console`) implementation (`WP17`, `WP18`).
//!
//! Shares command definitions, alias resolution, human-only classification, and `clap` parsing
//! with `doctask_cli` as a single source of truth; holds no persistent database handle across
//! prompt waits so external terminals and `ladon mcp-serve` can write safely.

use crate::{
    doctask_cli::{
        self, is_human_only_cmd, resolve_console_alias, run_doc, try_parse_doc, DocArgs, DocCmd,
        DocIo, DOC_COMMANDS,
    },
    doctask_flow::{DocFlow, TaskBrief},
    doctask_model::{
        evidence_hash, parse_task_handle, ActorKind, AnchorState, DocError, ErrorCode,
        EvidenceKind, EvidenceResult, EvidenceSource, Handle, Principal, SourceKind, TaskState,
    },
    doctask_outline::outline,
    doctask_plan::{build_approval_screen, inspect_applying, DocEditSupport},
    doctask_reconcile::Reconciler,
    doctask_render::{
        cell, detect_mode, fill, render_approval, render_error, render_outline, short_hash,
        BaselineView, Lang, Mode, OutlineRow, OutlineScreen,
    },
    doctask_service::{task_content_hash, Caller, DocTaskService},
    doctask_store::{DocStore, EvidenceDetail},
    engine::Engine,
    hermes::{
        build_print_config_text, current_env_pairs, launch_hermes, load_settings,
        resolve_settings_dir, run_doctor, save_settings, session_status_rows, ConsentPrompt,
        ConsolePresence, HermesRoute, HermesTrust, LaunchOptions, ProcessRunner,
        SystemConsolePresence, SystemProcessRunner, FORBIDDEN_HERMES_ENVS,
    },
    winconsole::{self, CtrlCGate, SavedConsoleMode},
};
use anyhow::Result;
use clap::Args;
use std::{
    collections::BTreeSet,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

/// Command-line arguments for `ladon console`.
#[derive(Debug, Clone, Args, Default)]
pub struct ConsoleArgs {
    /// Console message language (`zh` or `en`). Defaults to `LADON_LANG=en` -> `en`, else `zh`.
    #[arg(long, value_parser = ["zh", "en"])]
    pub lang: Option<String>,
    /// Optional path to the `hermes` executable or `.cmd` wrapper.
    #[arg(long)]
    pub hermes: Option<PathBuf>,
    /// File to focus (`use <file>`) and print its clause outline immediately at startup (`WP18`).
    #[arg(long)]
    pub open: Option<PathBuf>,
    /// Human actor name stored in governance chain events.
    #[arg(long, default_value = "human")]
    pub actor: String,
}

/// Optional test/runtime dependency overrides for `Console`.
#[derive(Debug, Clone, Default)]
pub struct ConsoleOptions {
    pub lang: Lang,
    pub mode: Mode,
    pub actor: String,
    pub cli_hermes: Option<PathBuf>,
    pub open_file: Option<PathBuf>,
    pub settings_dir_override: Option<PathBuf>,
    pub ladon_exe_override: Option<PathBuf>,
    pub global_ignore: Option<PathBuf>,
    pub env_override: Option<Vec<(String, String)>>,
    pub hermes_yes: bool,
    pub no_color: bool,
}

impl Default for Lang {
    fn default() -> Self {
        Lang::Zh
    }
}

impl Default for Mode {
    fn default() -> Self {
        Mode::Plain
    }
}

const ZH_CATALOG: &[(&str, &str)] = &[
    ("banner.title", "LADON 文档任务控制台 · 工作区: {workspace} · 已跟踪文件: {files}"),
    ("banner.actor", "当前主体: {actor} (human) · 事件链状态: {chain}"),
    ("banner.chain_ok", "完整（{events} 条事件）"),
    ("banner.chain_bad", "存在异常或中断（请运行 校验 / verify）"),
    ("banner.pending_header", "待你处理:"),
    ("banner.pending_empty", "  当前没有待处理的审批、验收、提案或锚点迁移事项。"),
    ("banner.item_approvals", "  - 待批准方案: {count} 项 -> 审批 {sample}（或 输入 待办 / inbox）"),
    ("banner.item_verifications", "  - 待验收任务: {count} 项 -> 验收 {sample}（或 输入 待办 / inbox）"),
    ("banner.item_proposals", "  - 待采纳 Agent 提案: {count} 项 -> 采纳 {sample}（或 输入 待办 / inbox）"),
    ("banner.item_anchors", "  - 需人工确认锚点: {count} 项 -> 确认条款 {sample}"),
    ("banner.item_lineage", "  - 疑似文件移动谱系: {count} 项 -> 谱系 list"),
    ("banner.item_applying", "  - 中断的应用方案（applying）: {count} 项 -> 恢复 / recover"),
    ("banner.hermes_note", "提示: Hermes 弹出“是否允许调用某工具”仅授权记录提案，不构成 LADON 批准。"),
    ("prompt.plain", "ladon[{workspace}]› "),
    ("prompt.focus", "ladon[{workspace}·{focus}]› "),
    ("context.use_set", "已设置当前文件: {file}"),
    ("context.use_cleared", "已清除当前文件。"),
    ("context.focus_set", "已设置焦点任务: {handle}"),
    ("context.focus_cleared", "已清除焦点任务。"),
    ("cmd.help_header", "控制台命令（支持不带 doc 前缀，支持中文别名；input help <命令> 查看详述）:"),
    ("cmd.help_builtins", "  内置: help [命令] | use <文件|-> | focus <T-n|-> | hermes [T-n|resume|doctor|config|status] | set <键> <值> | cls | exit"),
    ("cmd.unknown", "未知命令 `{cmd}`。{suggest}"),
    ("cmd.did_you_mean", " 你是不是想输入: `{candidate}`？"),
    ("cmd.parse_err", "命令参数有误: {detail}"),
    ("cmd.quote_err", "命令行分词失败（引号未闭合或转义结尾）。输入 help 查看用法。"),
    ("set.usage", "可用设置键: hermes_exe | hermes_route (overlay|profile|print) | hermes_trust (untrusted|full) | hermes_env_passthrough (逗号分隔变量名) | actor"),
    ("set.saved", "设置已保存: {key} = {value}"),
    ("set.invalid_key", "禁止设置非白名单键 `{key}`；控制台设置不保存任何密钥或令牌。"),
    ("set.forbidden_env", "环境变量 `{name}` 禁止透传给 Hermes 子进程。"),
    ("open.missing", "文件 `{file}` 尚未捕获或不在已跟踪工作区中；可先运行 ladon capture 后使用大纲。"),
    ("inbox.empty", "收件箱为空，没有待处理项目。"),
    ("inbox.item_header", "\n=== [{idx}/{total}] {kind} · {handle} ({file} {clause}) ==="),
    ("inbox.kind_approval", "待批准方案"),
    ("inbox.kind_verification", "待验收任务"),
    ("inbox.kind_proposal", "待采纳 Agent 提案"),
    ("inbox.title", "标题: {title}"),
    ("inbox.hash", "展示绑定哈希: {hash}"),
    ("inbox.clause_header", "条款正文:"),
    ("inbox.clause_more", "  ...（已省略 {rem} 行，按 m 展开全文）"),
    ("inbox.plan_summary", "方案摘要: {summary}"),
    ("inbox.evidence_header", "证据:"),
    ("inbox.evidence_none", "  （无证据）"),
    ("inbox.evidence_agent_tag", "[hermes 报告，未核验]"),
    ("inbox.evidence_human_tag", "[人工证据]"),
    ("inbox.agent_only_warn", "注意: 当前仅存在 Agent 报告的通过证据；按规则只能选择 [e]接受 Agent 证据后验收 或 [w]书面豁免后验收。"),
    ("inbox.actions_approval", "操作: [a]批准 [r]驳回 [s]跳过 [m]展开条款 [q]退出收件箱: "),
    ("inbox.actions_verification_human", "操作: [a]验收完成 [w]书面豁免后验收 [s]跳过 [m]展开条款 [q]退出收件箱: "),
    ("inbox.actions_verification_agent", "操作: [e]接受 Agent 证据后验收 [w]书面豁免后验收 [s]跳过 [m]展开条款 [q]退出收件箱: "),
    ("inbox.actions_proposal", "操作: [p]采纳提案 [r]忽略提案 [s]跳过 [m]展开条款 [q]退出收件箱: "),
    ("inbox.confirm_handle", "请输入任务号 {handle} 以确认批准（其他输入放弃）: "),
    ("inbox.ask_reason", "请输入理由/批注（必填，留空取消）: "),
    ("inbox.stale_refresh", "提示: 对象内容自展示后已发生变化，正在刷新重新展示…"),
    ("inbox.done_msg", "完成: {msg}"),
    ("inbox.aborted", "已放弃该操作。"),
    ("approve.choice", "批准请输入任务号 {handle} 并回车；驳回请输入 n 再说明原因；直接回车跳过: "),
    ("hermes.exited", "Hermes 已退出（代码 {code}）。本次会话: 新提议 {tasks} · 方案 {plans} · 批注 {notes} · 证据 {ev}。"),
    ("hermes.pending", "有 {count} 项等你处理 -> {hint}"),
    ("hermes.script_refused", "非交互模式下不能启动交互式 Hermes 会话，请先使用真实控制台窗口。"),
    ("hermes.usage", "用法: hermes [T-n | resume | doctor | config | status]"),
    ("bye", "已退出 LADON 控制台。"),
];

const EN_CATALOG: &[(&str, &str)] = &[
    ("banner.title", "LADON Document-Task Console · Workspace: {workspace} · Tracked files: {files}"),
    ("banner.actor", "Actor: {actor} (human) · Audit chain: {chain}"),
    ("banner.chain_ok", "VALID ({events} events)"),
    ("banner.chain_bad", "ISSUE DETECTED (run `verify`)"),
    ("banner.pending_header", "Waiting for your decision:"),
    ("banner.pending_empty", "  No pending approvals, verifications, proposals, or anchor actions."),
    ("banner.item_approvals", "  - Pending approvals: {count} -> approve {sample} (or `inbox`)"),
    ("banner.item_verifications", "  - Pending verifications: {count} -> close {sample} (or `inbox`)"),
    ("banner.item_proposals", "  - Proposed Agent tasks: {count} -> adopt {sample} (or `inbox`)"),
    ("banner.item_anchors", "  - Anchors needing review: {count} -> ack {sample}"),
    ("banner.item_lineage", "  - File move lineage candidates: {count} -> lineage list"),
    ("banner.item_applying", "  - Interrupted applying plans: {count} -> recover"),
    ("banner.hermes_note", "Note: Tool confirmation prompts in Hermes only authorize recording a proposal; they are NOT LADON approvals."),
    ("prompt.plain", "ladon[{workspace}]› "),
    ("prompt.focus", "ladon[{workspace}·{focus}]› "),
    ("context.use_set", "Current file set to: {file}"),
    ("context.use_cleared", "Current file cleared."),
    ("context.focus_set", "Focused task set to: {handle}"),
    ("context.focus_cleared", "Focused task cleared."),
    ("cmd.help_header", "Console commands (omit `doc` prefix; Chinese aliases supported; `help <cmd>` for details):"),
    ("cmd.help_builtins", "  Built-ins: help [cmd] | use <file|-> | focus <T-n|-> | hermes [T-n|resume|doctor|config|status] | set <key> <val> | cls | exit"),
    ("cmd.unknown", "Unknown command `{cmd}`.{suggest}"),
    ("cmd.did_you_mean", " Did you mean `{candidate}`?"),
    ("cmd.parse_err", "Invalid command arguments: {detail}"),
    ("cmd.quote_err", "Failed to tokenize line (unclosed quote or trailing escape). Type `help` for usage."),
    ("set.usage", "Allowed keys: hermes_exe | hermes_route (overlay|profile|print) | hermes_trust (untrusted|full) | hermes_env_passthrough (comma-separated names) | actor"),
    ("set.saved", "Saved setting: {key} = {value}"),
    ("set.invalid_key", "Setting key `{key}` is not allowlisted; console settings never store secrets."),
    ("set.forbidden_env", "Environment variable `{name}` cannot be forwarded to Hermes."),
    ("open.missing", "File `{file}` is not tracked yet; run `ladon capture` first then `outline`."),
    ("inbox.empty", "Inbox is empty; nothing awaiting review."),
    ("inbox.item_header", "\n=== [{idx}/{total}] {kind} · {handle} ({file} {clause}) ==="),
    ("inbox.kind_approval", "Pending Approval"),
    ("inbox.kind_verification", "Pending Verification"),
    ("inbox.kind_proposal", "Proposed Agent Task"),
    ("inbox.title", "Title: {title}"),
    ("inbox.hash", "Bound subject hash: {hash}"),
    ("inbox.clause_header", "Clause text:"),
    ("inbox.clause_more", "  ...({rem} more lines; press `m` to expand)"),
    ("inbox.plan_summary", "Plan summary: {summary}"),
    ("inbox.evidence_header", "Evidence:"),
    ("inbox.evidence_none", "  (none)"),
    ("inbox.evidence_agent_tag", "[reported by hermes, unverified]"),
    ("inbox.evidence_human_tag", "[human evidence]"),
    ("inbox.agent_only_warn", "Notice: Only Agent-reported passing evidence exists; only [e] accept agent evidence or [w] written waiver is permitted."),
    ("inbox.actions_approval", "Action: [a]pprove [r]eject [s]kip [m]ore [q]uit: "),
    ("inbox.actions_verification_human", "Action: [a]ccept close [w]aive [s]kip [m]ore [q]uit: "),
    ("inbox.actions_verification_agent", "Action: [e] accept agent evidence [w]aive [s]kip [m]ore [q]uit: "),
    ("inbox.actions_proposal", "Action: [p] adopt proposal [r] dismiss [s]kip [m]ore [q]uit: "),
    ("inbox.confirm_handle", "Type {handle} to confirm approval (anything else abandons): "),
    ("inbox.ask_reason", "Enter reason/comment (required, blank cancels): "),
    ("inbox.stale_refresh", "Notice: Subject changed since display; refreshing view..."),
    ("inbox.done_msg", "Done: {msg}"),
    ("inbox.aborted", "Operation cancelled."),
    ("approve.choice", "Type {handle} to approve, `n` to reject with reason, or press Enter to skip: "),
    ("hermes.exited", "Hermes exited (code {code}). Session output: proposals {tasks} · plans {plans} · notes {notes} · evidence {ev}."),
    ("hermes.pending", "{count} item(s) waiting for your decision -> {hint}"),
    ("hermes.script_refused", "Cannot launch interactive Hermes in non-interactive mode; run in a real console window."),
    ("hermes.usage", "Usage: hermes [T-n | resume | doctor | config | status]"),
    ("bye", "Exited LADON console."),
];

/// Returns the catalog slice for the requested UI language (`UT-158` asserts Zh/En parity).
pub fn console_catalog(lang: Lang) -> &'static [(&'static str, &'static str)] {
    match lang {
        Lang::Zh => ZH_CATALOG,
        Lang::En => EN_CATALOG,
    }
}

fn ctext(lang: Lang, key: &'static str) -> &'static str {
    console_catalog(lang)
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .unwrap_or(key)
}

fn cmsg(lang: Lang, key: &'static str, slots: &[(&str, &str)]) -> String {
    fill(ctext(lang, key), slots)
}

/// Tokenization error when quotes are unclosed or backslash dangles at end-of-line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenizeError {
    UnclosedQuote,
    TrailingEscape,
}

/// Tokenizes one REPL command line supporting ASCII quotes, Chinese quotes `“…”`/`‘…’`, and
/// selective backslash escapes (`\"`, `\'`, `\ `, `\\`, `\“`, `\”`, `\‘`, `\’`) so Windows paths
/// like `docs\a.md` keep their backslash intact.
pub fn tokenize_line(input: &str) -> std::result::Result<Vec<String>, TokenizeError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote_close: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match quote_close {
            Some(q) => {
                if c == q {
                    quote_close = None;
                } else if c == '\\' {
                    match chars.peek().copied() {
                        Some(next)
                            if matches!(next, '\\' | '"' | '\'' | '“' | '”' | '‘' | '’') =>
                        {
                            current.push(chars.next().unwrap());
                        }
                        Some(_) => current.push('\\'),
                        None => return Err(TokenizeError::TrailingEscape),
                    }
                } else {
                    current.push(c);
                }
            }
            None => match c {
                ' ' | '\t' | '\r' | '\n' => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                '"' | '\'' | '“' | '‘' => {
                    in_token = true;
                    quote_close = Some(match c {
                        '“' => '”',
                        '‘' => '’',
                        other => other,
                    });
                }
                '\\' => {
                    in_token = true;
                    match chars.peek().copied() {
                        Some(next)
                            if matches!(
                                next,
                                ' ' | '\t' | '\\' | '"' | '\'' | '“' | '”' | '‘' | '’'
                            ) =>
                        {
                            current.push(chars.next().unwrap());
                        }
                        Some(_) => current.push('\\'),
                        None => return Err(TokenizeError::TrailingEscape),
                    }
                }
                other => {
                    in_token = true;
                    current.push(other);
                }
            },
        }
    }

    if quote_close.is_some() {
        return Err(TokenizeError::UnclosedQuote);
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Computes Levenshtein edit distance for unknown-command suggestions.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.is_empty() {
        return bc.len();
    }
    if bc.is_empty() {
        return ac.len();
    }
    let mut prev: Vec<usize> = (0..=bc.len()).collect();
    let mut curr = vec![0; bc.len() + 1];
    for (i, &ca) in ac.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in bc.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[bc.len()]
}

/// Suggests the closest English or Chinese command name (edit distance <= 2).
pub fn suggest_command(input: &str) -> Option<&'static str> {
    let needle = input.strip_prefix('/').unwrap_or(input).to_ascii_lowercase();
    let builtins = ["help", "帮助", "use", "focus", "焦点", "hermes", "set", "设置", "cls", "exit", "quit"];
    let mut best: Option<(usize, &'static str)> = None;
    let mut consider = |cand: &'static str| {
        let d = levenshtein(&needle, &cand.to_ascii_lowercase());
        if d <= 2 {
            if best.map_or(true, |(bd, _)| d < bd) {
                best = Some((d, cand));
            }
        }
    };
    for &b in &builtins {
        consider(b);
    }
    for spec in DOC_COMMANDS {
        consider(spec.name);
        if let Some(zh) = spec.zh_alias {
            consider(zh);
        }
    }
    best.map(|(_, c)| c)
}

fn looks_like_task_handle(tok: &str) -> bool {
    let trimmed = tok.trim();
    let upper = trimmed.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("T-") {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    !trimmed.is_empty()
        && (trimmed.chars().all(|c| c.is_ascii_digit())
            || (trimmed.len() >= 8 && trimmed.chars().all(|c| c.is_ascii_hexdigit() || c == '-')))
}

fn count_leading_positionals(args: &[String]) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            break;
        }
        if a.starts_with('-') && a.len() > 1 {
            break;
        }
        count += 1;
        i += 1;
    }
    count
}

/// Rewrites one console command (resolving optional `doc` prefix, Chinese alias, contextual
/// `current_file`/`focus_task`, and global `--lang`/`--actor`/`--no-color` flags) into argv for
/// `doctask_cli::try_parse_doc`.
pub fn rewrite_doc_argv(
    tokens: &[String],
    current_file: Option<&str>,
    focus_task: Option<&str>,
    lang: Lang,
    actor: &str,
    no_color: bool,
) -> Vec<String> {
    let mut idx = 0;
    let raw_cmd = tokens
        .get(idx)
        .map(|s| s.strip_prefix('/').unwrap_or(s.as_str()))
        .unwrap_or("");
    if raw_cmd.eq_ignore_ascii_case("doc") {
        idx += 1;
    }
    let sub_raw = tokens
        .get(idx)
        .map(|s| s.strip_prefix('/').unwrap_or(s.as_str()))
        .unwrap_or("");
    let canonical = resolve_console_alias(sub_raw);
    let mut rest: Vec<String> = tokens.iter().skip(idx + 1).cloned().collect();

    // Inject contextual `use <file>` / `focus <T-n>` only when omitted positionals match cleanly.
    let pos_count = count_leading_positionals(&rest);
    match canonical {
        "outline" if pos_count == 0 => {
            if let Some(f) = current_file {
                rest.insert(0, f.to_string());
            }
        }
        "clause" if pos_count == 1 => {
            if let Some(f) = current_file {
                rest.insert(0, f.to_string());
            }
        }
        "note" | "new" if pos_count == 2 => {
            if let Some(f) = current_file {
                rest.insert(0, f.to_string());
            }
        }
        "trace" => {
            if pos_count == 0 {
                if let Some(t) = focus_task {
                    rest.insert(0, t.to_string());
                }
            } else if pos_count == 1 && !looks_like_task_handle(&rest[0]) {
                if let Some(f) = current_file {
                    rest.insert(0, f.to_string());
                }
            }
        }
        "show" | "approve" | "reject" | "apply" | "close" | "cancel" | "reopen" | "adopt"
        | "dismiss" | "ack" | "rebase" | "edit" | "history" | "verify" => {
            if pos_count == 0 {
                if let Some(t) = focus_task {
                    rest.insert(0, t.to_string());
                }
            }
        }
        "relocate" if pos_count == 1 => {
            if let Some(t) = focus_task {
                rest.insert(0, t.to_string());
            }
        }
        "plan" | "dep" | "link" | "evidence" if !rest.is_empty() => {
            let sub2 = rest[0].as_str();
            let needs_handle_at_2 = match (canonical, sub2) {
                ("plan", "new" | "show")
                | ("dep", "list")
                | ("link", "list" | "add")
                | ("evidence", "list" | "add") => true,
                _ => false,
            };
            if needs_handle_at_2 && count_leading_positionals(&rest[1..]) == 0 {
                if let Some(t) = focus_task {
                    rest.insert(1, t.to_string());
                }
            }
        }
        _ => {}
    }

    let mut out = vec![
        "doc".to_string(),
        "--lang".to_string(),
        lang.as_str().to_string(),
        "--actor".to_string(),
        actor.to_string(),
    ];
    if no_color {
        out.push("--no-color".to_string());
    }
    out.push(canonical.to_string());
    out.extend(rest);
    out
}

/// `DocIo` implementation bridged directly to the console's injected reader/writer without
/// background threads (`read_line` runs directly on caller's thread per design 11.1).
struct ConsoleDocIo<'a, R: BufRead, W: Write> {
    reader: &'a mut R,
    writer: &'a mut W,
    presence: &'a dyn ConsolePresence,
    interrupted: &'a mut bool,
}

impl<R: BufRead, W: Write> DocIo for ConsoleDocIo<'_, R, W> {
    fn stdin_is_console(&self) -> bool {
        self.presence.stdin_is_real()
    }

    fn stdout_is_console(&self) -> bool {
        self.presence.stdout_is_real()
    }

    fn read_line(&mut self) -> Option<String> {
        let mut buf = String::new();
        match self.reader.read_line(&mut buf) {
            Ok(0) => {
                if winconsole::take_ctrl_c() {
                    *self.interrupted = true;
                }
                None
            }
            Ok(_) => {
                while buf.ends_with(['\n', '\r']) {
                    buf.pop();
                }
                Some(buf)
            }
            Err(_) => {
                if winconsole::take_ctrl_c() {
                    *self.interrupted = true;
                }
                None
            }
        }
    }

    fn out(&mut self, text: &str) {
        let _ = writeln!(self.writer, "{text}");
        let _ = self.writer.flush();
    }

    fn err(&mut self, text: &str) {
        let _ = write!(self.writer, "{text}");
        if !text.ends_with('\n') && !text.ends_with(' ') && !text.ends_with('：') && !text.ends_with(':') {
            let _ = writeln!(self.writer);
        }
        let _ = self.writer.flush();
    }

    fn wait_refresh(&mut self) -> bool {
        false
    }
}

struct ConsoleConsentPrompt<'a, R: BufRead, W: Write> {
    reader: &'a mut R,
    writer: &'a mut W,
}

impl<R: BufRead, W: Write> ConsentPrompt for ConsoleConsentPrompt<'_, R, W> {
    fn confirm(&mut self, message: &str) -> bool {
        let _ = write!(self.writer, "{message}");
        let _ = self.writer.flush();
        let mut buf = String::new();
        match self.reader.read_line(&mut buf) {
            Ok(n) if n > 0 => {
                let ans = buf.trim().to_ascii_lowercase();
                ans == "y" || ans == "yes"
            }
            _ => false,
        }
    }
}

/// Interactive and scripted console controller. Holds no persistent DB connection across waits.
pub struct Console<'a, R: BufRead, W: Write> {
    engine: &'a Engine,
    reader: R,
    writer: W,
    presence: &'a dyn ConsolePresence,
    runner: &'a dyn ProcessRunner,
    opts: ConsoleOptions,
    current_file: Option<String>,
    focus_task: Option<String>,
    actor: String,
    worst_script_exit: i32,
}

impl<'a, R: BufRead, W: Write> Console<'a, R, W> {
    pub fn new(
        engine: &'a Engine,
        reader: R,
        writer: W,
        presence: &'a dyn ConsolePresence,
        runner: &'a dyn ProcessRunner,
        opts: ConsoleOptions,
    ) -> Self {
        let actor = if opts.actor.trim().is_empty() {
            "human".to_string()
        } else {
            opts.actor.clone()
        };
        Self {
            engine,
            reader,
            writer,
            presence,
            runner,
            opts,
            current_file: None,
            focus_task: None,
            actor,
            worst_script_exit: 0,
        }
    }

    pub fn current_file(&self) -> Option<&str> {
        self.current_file.as_deref()
    }

    pub fn focus_task(&self) -> Option<&str> {
        self.focus_task.as_deref()
    }

    fn is_interactive(&self) -> bool {
        self.presence.stdin_is_real() && self.presence.stdout_is_real()
    }

    fn mode(&self) -> Mode {
        detect_mode(
            self.presence.stdout_is_real(),
            self.opts.no_color || std::env::var_os("NO_COLOR").is_some(),
        )
    }

    fn write_line(&mut self, line: &str) {
        let _ = writeln!(self.writer, "{line}");
        let _ = self.writer.flush();
    }

    fn write_raw(&mut self, text: &str) {
        let _ = write!(self.writer, "{text}");
        let _ = self.writer.flush();
    }

    fn read_prompt_line(&mut self, prompt: &str) -> Option<(String, bool)> {
        self.write_raw(prompt);
        let mut buf = String::new();
        match self.reader.read_line(&mut buf) {
            Ok(0) => {
                let interrupted = winconsole::take_ctrl_c();
                Some((String::new(), interrupted))
                    .filter(|(_, ctrl_c)| *ctrl_c)
                    .or(None)
            }
            Ok(_) => {
                while buf.ends_with(['\n', '\r']) {
                    buf.pop();
                }
                let interrupted = winconsole::take_ctrl_c();
                Some((buf, interrupted))
            }
            Err(_) => {
                if winconsole::take_ctrl_c() {
                    Some((String::new(), true))
                } else {
                    None
                }
            }
        }
    }

    fn workspace_label(&self) -> String {
        self.engine
            .root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "ladon".to_string())
    }

    fn prompt_text(&self) -> String {
        let ws = self.workspace_label();
        match &self.focus_task {
            Some(f) => cmsg(
                self.opts.lang,
                "prompt.focus",
                &[("workspace", &ws), ("focus", f)],
            ),
            None => cmsg(self.opts.lang, "prompt.plain", &[("workspace", &ws)]),
        }
    }

    /// Executes startup reconciliation (unfinished anchors only), inspecting applying plans,
    /// rendering the startup banner, and optionally opening `--open <file>` (`NFR-044`, `WP18`).
    pub async fn startup(&mut self) -> Result<()> {
        let caller = Caller::human(&self.actor, SourceKind::Console);
        {
            // Fast path on warm schema >= 4 workspaces: attach without write transaction; fall back
            // to `open()` only if migration/backfill is still needed.
            if DocTaskService::attach(self.engine, caller.clone()).await.is_err() {
                let _svc = DocTaskService::open(self.engine, caller.clone()).await?;
            }
            let ds = DocStore::new(self.engine.store.clone());
            let tasks = ds.tasks().await?;
            let mut target_files = BTreeSet::new();
            for t in &tasks {
                let done_or_cancelled = t.status == TaskState::Done.as_str()
                    || t.status == TaskState::Cancelled.as_str();
                if done_or_cancelled {
                    continue;
                }
                let settled = matches!(t.anchor_state.as_deref(), Some("valid" | "acknowledged" | "baseline_bound"));
                if !settled && !t.file_id.is_empty() {
                    target_files.insert(t.file_id.clone());
                }
            }
            if !target_files.is_empty() {
                let rec = Reconciler::open(self.engine, caller.clone()).await?;
                for fid in target_files {
                    let _ = rec.reconcile_file(&fid).await;
                }
            }
        }
        // Print startup banner (all DB handles dropped cleanly before wait).
        self.print_banner().await?;

        if let Some(open_path) = self.opts.open_file.clone() {
            self.focus_and_outline(&open_path).await?;
        }
        Ok(())
    }

    async fn focus_and_outline(&mut self, target: &Path) -> Result<()> {
        let candidate = if target.is_absolute() {
            target.to_path_buf()
        } else {
            self.engine.root.join(target)
        };
        let rel = match self.engine.relative_for_input(&candidate) {
            Ok(r) => r,
            Err(_) => target.to_string_lossy().replace('\\', "/"),
        };
        self.current_file = Some(rel.clone());
        let file_rec = match self.engine.store.find_path(&rel).await? {
            Some(f) if !f.deleted => f,
            _ => {
                self.write_line(&cmsg(
                    self.opts.lang,
                    "open.missing",
                    &[("file", &rel)],
                ));
                return Ok(());
            }
        };
        let latest = match self.engine.store.latest_version(&file_rec.id).await? {
            Some(v) => v,
            None => {
                self.write_line(&cmsg(
                    self.opts.lang,
                    "open.missing",
                    &[("file", &rel)],
                ));
                return Ok(());
            }
        };
        let ds = DocStore::new(self.engine.store.clone());
        let baselines = ds.baselines(Some(&file_rec.id)).await?;
        let active_base = baselines.into_iter().find(|b| b.revoked_at.is_none());
        let baseline_view = active_base.as_ref().map(|b| BaselineView {
            version: b.version_no,
            approved_at: b.created_at.clone(),
            approved_by: b.approver.clone(),
        });
        let baseline_matches = active_base
            .as_ref()
            .map(|b| b.version_no == latest.number)
            .unwrap_or(false);
        let bytes = self.engine.load_version(&latest.id, None).await?;
        let ext = Path::new(&file_rec.relative_path)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let parsed = outline(&bytes, ext);
        let notes = ds.annotations().await?;
        let tasks = ds.tasks().await?;
        let rows: Vec<OutlineRow> = parsed
            .clauses()
            .enumerate()
            .map(|(i, c)| {
                let n_cnt = notes
                    .iter()
                    .filter(|n| n.file_id == file_rec.id && n.section_key == c.key)
                    .count();
                let t_cnt = tasks
                    .iter()
                    .filter(|t| t.file_id == file_rec.id && t.anchor_section == c.key)
                    .count();
                OutlineRow {
                    ordinal: i + 1,
                    clause: c
                        .number
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| c.key.clone()),
                    title: c.title.clone(),
                    first_line: c.first_line,
                    last_line: c.last_line,
                    notes: n_cnt,
                    tasks: t_cnt,
                }
            })
            .collect();
        let next_step = match rows.first() {
            Some(r) => format!("批注 {} {} \"...\"   或   新建 {} {} \"...\"", rel, r.clause, rel, r.clause),
            None => format!("ladon doc new {} #1 \"...\"", rel),
        };
        let screen = OutlineScreen {
            file: rel,
            baseline: baseline_view,
            current_version: latest.number,
            baseline_matches,
            rows,
            next_step,
        };
        self.write_line(&render_outline(&screen, self.opts.lang, self.mode()));
        Ok(())
    }

    async fn print_banner(&mut self) -> Result<()> {
        let tracked = self.engine.store.list_files().await?.len().to_string();
        let ws = self.workspace_label();
        self.write_line(&cmsg(
            self.opts.lang,
            "banner.title",
            &[("workspace", &ws), ("files", &tracked)],
        ));

        let ds = DocStore::new(self.engine.store.clone());
        let events = ds.events().await?;
        let chain_break = ds.verify_chain().await?;
        let ev_count = events.len().to_string();
        let chain_label = if chain_break.is_none() {
            cmsg(self.opts.lang, "banner.chain_ok", &[("events", &ev_count)])
        } else {
            cmsg(self.opts.lang, "banner.chain_bad", &[])
        };
        self.write_line(&cmsg(
            self.opts.lang,
            "banner.actor",
            &[("actor", &self.actor), ("chain", &chain_label)],
        ));

        let summary = self.collect_pending_counts(&ds).await?;
        self.write_line(&cmsg(self.opts.lang, "banner.pending_header", &[]));
        if summary.total() == 0 {
            self.write_line(&cmsg(self.opts.lang, "banner.pending_empty", &[]));
        } else {
            if !summary.approvals.is_empty() {
                let c = summary.approvals.len().to_string();
                self.write_line(&cmsg(
                    self.opts.lang,
                    "banner.item_approvals",
                    &[("count", &c), ("sample", &summary.approvals[0].handle)],
                ));
            }
            if !summary.verifications.is_empty() {
                let c = summary.verifications.len().to_string();
                self.write_line(&cmsg(
                    self.opts.lang,
                    "banner.item_verifications",
                    &[("count", &c), ("sample", &summary.verifications[0].handle)],
                ));
            }
            if !summary.proposals.is_empty() {
                let c = summary.proposals.len().to_string();
                self.write_line(&cmsg(
                    self.opts.lang,
                    "banner.item_proposals",
                    &[("count", &c), ("sample", &summary.proposals[0].handle)],
                ));
            }
            if !summary.unconfirmed_anchors.is_empty() {
                let c = summary.unconfirmed_anchors.len().to_string();
                self.write_line(&cmsg(
                    self.opts.lang,
                    "banner.item_anchors",
                    &[("count", &c), ("sample", &summary.unconfirmed_anchors[0])],
                ));
            }
            if summary.lineage_candidates > 0 {
                let c = summary.lineage_candidates.to_string();
                self.write_line(&cmsg(
                    self.opts.lang,
                    "banner.item_lineage",
                    &[("count", &c)],
                ));
            }
            if summary.applying_plans > 0 {
                let c = summary.applying_plans.to_string();
                self.write_line(&cmsg(
                    self.opts.lang,
                    "banner.item_applying",
                    &[("count", &c)],
                ));
            }
        }
        self.write_line(&cmsg(self.opts.lang, "banner.hermes_note", &[]));
        Ok(())
    }

    async fn collect_pending_counts(&self, ds: &DocStore) -> Result<PendingSummary> {
        let caller = Caller::human(&self.actor, SourceKind::Console);
        let flow = DocFlow::attach(self.engine, caller)
            .await?
            .with_edit_support(Box::new(DocEditSupport::new(self.engine)));
        let inbox = flow.inbox().await?;
        let tasks = ds.tasks().await?;
        let anchors = ds.anchors().await?;
        let lineage = ds.lineage().await?;
        let has_applying = ds
            .plans()
            .await?
            .iter()
            .any(|p| p.status == crate::doctask_model::PlanStatus::Applying);
        let applying_count = if has_applying {
            inspect_applying(self.engine, ds).await?.len()
        } else {
            0
        };

        let mut unconfirmed_anchors = Vec::new();
        for t in &tasks {
            let active = t.status != TaskState::Done.as_str()
                && t.status != TaskState::Cancelled.as_str();
            if !active {
                continue;
            }
            if let Some(a) = anchors.iter().find(|a| a.id == t.anchor_id) {
                if matches!(
                    AnchorState::parse(&a.state),
                    Some(
                        AnchorState::NeedsReview
                            | AnchorState::Relocated
                            | AnchorState::Orphaned
                            | AnchorState::Ambiguous
                            | AnchorState::Unknown
                    )
                ) {
                    unconfirmed_anchors.push(format!("T-{}", t.task_no));
                }
            }
        }
        let lineage_candidates = lineage.iter().filter(|l| l.state == "proposed").count();

        Ok(PendingSummary {
            approvals: inbox.approvals,
            verifications: inbox.verifications,
            proposals: inbox.proposals,
            unconfirmed_anchors,
            lineage_candidates,
            applying_plans: applying_count,
        })
    }

    /// Runs the REPL (interactive mode) or batch line executor (script mode), returning process exit
    /// code (`0` on normal interactive exit, worst exit code across script commands).
    pub async fn run(&mut self) -> Result<i32> {
        self.startup().await?;
        loop {
            let prompt = if self.is_interactive() {
                self.prompt_text()
            } else {
                String::new()
            };
            let Some((line, ctrl_c_on_line)) = self.read_prompt_line(&prompt) else {
                if self.is_interactive() {
                    self.write_line(&cmsg(self.opts.lang, "bye", &[]));
                }
                return Ok(if self.is_interactive() {
                    0
                } else {
                    self.worst_script_exit
                });
            };
            if ctrl_c_on_line {
                self.write_line("");
                continue;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(exit) = self.dispatch_line(trimmed).await? {
                return Ok(exit);
            }
        }
    }

    fn record_code(&mut self, code: i32) {
        if code != 0 && self.worst_script_exit == 0 {
            self.worst_script_exit = code;
        } else if code > self.worst_script_exit {
            self.worst_script_exit = code;
        }
    }

    fn print_doc_error(&mut self, err: &DocError) {
        self.write_line(&render_error(err, self.opts.lang, self.mode()));
    }

    fn print_anyhow_error(&mut self, err: &anyhow::Error) -> i32 {
        if let Some(doc_err) = err.downcast_ref::<DocError>() {
            self.print_doc_error(doc_err);
            return doctask_cli::exit_code(doc_err.code);
        }
        self.write_line(&format!("{err:#}"));
        1
    }

    async fn dispatch_line(&mut self, line: &str) -> Result<Option<i32>> {
        let tokens = match tokenize_line(line) {
            Ok(t) => t,
            Err(_) => {
                self.write_line(&cmsg(self.opts.lang, "cmd.quote_err", &[]));
                self.record_code(2);
                return Ok(None);
            }
        };
        if tokens.is_empty() {
            return Ok(None);
        }
        let head = tokens[0].strip_prefix('/').unwrap_or(tokens[0].as_str());
        match head.to_ascii_lowercase().as_str() {
            "exit" | "quit" | "退出" => {
                if self.is_interactive() {
                    self.write_line(&cmsg(self.opts.lang, "bye", &[]));
                    return Ok(Some(0));
                }
                return Ok(Some(self.worst_script_exit));
            }
            "cls" | "clear" | "清屏" => {
                if self.mode() == Mode::Color {
                    self.write_raw("\x1b[2J\x1b[H");
                }
                return Ok(None);
            }
            "help" | "帮助" => {
                self.show_help(tokens.get(1).map(String::as_str));
                return Ok(None);
            }
            "use" | "使用" => {
                self.cmd_use(tokens.get(1).map(String::as_str)).await?;
                return Ok(None);
            }
            "focus" | "焦点" => {
                self.cmd_focus(tokens.get(1).map(String::as_str)).await;
                return Ok(None);
            }
            "set" | "设置" => {
                self.cmd_set(&tokens[1..]);
                return Ok(None);
            }
            "hermes" => {
                let code = self.cmd_hermes(&tokens[1..]).await?;
                self.record_code(code);
                return Ok(None);
            }
            _ => {}
        }

        // Delegate to `doctask_cli::DocArgs` (`DOC_COMMANDS` + Chinese aliases).
        let rewritten = rewrite_doc_argv(
            &tokens,
            self.current_file.as_deref(),
            self.focus_task.as_deref(),
            self.opts.lang,
            &self.actor,
            self.mode() == Mode::Plain,
        );
        let doc_args = match try_parse_doc(&rewritten) {
            Ok(parsed) => parsed,
            Err(clap_err) => {
                let first_cmd = tokens[0].strip_prefix('/').unwrap_or(tokens[0].as_str());
                let resolved = resolve_console_alias(first_cmd);
                let known = DOC_COMMANDS.iter().any(|c| c.name == resolved);
                if !known {
                    let suggest = match suggest_command(first_cmd) {
                        Some(cand) => {
                            cmsg(self.opts.lang, "cmd.did_you_mean", &[("candidate", cand)])
                        }
                        None => String::new(),
                    };
                    self.write_line(&cmsg(
                        self.opts.lang,
                        "cmd.unknown",
                        &[("cmd", first_cmd), ("suggest", &suggest)],
                    ));
                } else {
                    let detail = clap_err.to_string();
                    self.write_line(&cmsg(
                        self.opts.lang,
                        "cmd.parse_err",
                        &[("detail", detail.trim())],
                    ));
                }
                self.record_code(2);
                return Ok(None);
            }
        };

        // Script-mode rejection of human-only operations (`exit 5`, §11.6).
        if !self.is_interactive() && is_human_only_cmd(&doc_args.cmd) {
            let err = DocError::new(
                ErrorCode::NotInteractive,
                "非交互控制台不能执行人工专属操作",
                "请在真实交互控制台窗口中运行该命令",
            );
            self.print_doc_error(&err);
            self.record_code(doctask_cli::exit_code(ErrorCode::NotInteractive));
            return Ok(None);
        }

        // Interactive inbox & interactive approve screens provide hash-bound console loops.
        if self.is_interactive() && !doc_args.json {
            match &doc_args.cmd {
                DocCmd::Inbox { watch: false } => {
                    self.run_interactive_inbox().await?;
                    return Ok(None);
                }
                DocCmd::Approve {
                    handle,
                    option,
                    comment,
                } => {
                    let code = self
                        .run_interactive_approve(handle, *option, comment.as_deref())
                        .await;
                    self.record_code(code);
                    return Ok(None);
                }
                _ => {}
            }
        }

        let code = self.exec_doc_cmd(&doc_args).await;
        self.record_code(code);
        Ok(None)
    }

    async fn exec_doc_cmd(&mut self, args: &DocArgs) -> i32 {
        let mut interrupted = false;
        let outcome = {
            let mut io_adapter = ConsoleDocIo {
                reader: &mut self.reader,
                writer: &mut self.writer,
                presence: self.presence,
                interrupted: &mut interrupted,
            };
            run_doc(self.engine, args, &mut io_adapter).await
        };
        match outcome {
            Ok(code) => code,
            Err(err) => self.print_anyhow_error(&err),
        }
    }

    fn show_help(&mut self, topic: Option<&str>) {
        if let Some(t) = topic {
            let target = resolve_console_alias(t.strip_prefix('/').unwrap_or(t));
            if let Some(spec) = DOC_COMMANDS.iter().find(|c| c.name == target) {
                let usage = match self.opts.lang {
                    Lang::Zh => spec.usage_zh,
                    Lang::En => spec.usage_en,
                };
                let alias = spec.zh_alias.unwrap_or("-");
                let h = if spec.human_only { " [H]" } else { "" };
                self.write_line(&format!("{} ({}){}: {}", spec.name, alias, h, usage));
                return;
            }
        }
        self.write_line(&cmsg(self.opts.lang, "cmd.help_header", &[]));
        self.write_line(&cmsg(self.opts.lang, "cmd.help_builtins", &[]));
        let mut current_group = "";
        for spec in DOC_COMMANDS {
            let g = match self.opts.lang {
                Lang::Zh => spec.group_zh,
                Lang::En => spec.group_en,
            };
            if g != current_group {
                current_group = g;
                self.write_line(&format!("\n[{g}]"));
            }
            let alias = spec
                .zh_alias
                .map(|a| format!(" / {a}"))
                .unwrap_or_default();
            let h = if spec.human_only { " [H]" } else { "" };
            let usage = match self.opts.lang {
                Lang::Zh => spec.usage_zh,
                Lang::En => spec.usage_en,
            };
            self.write_line(&format!("  {}{}{}: {}", spec.name, alias, h, usage));
        }
    }

    async fn cmd_use(&mut self, arg: Option<&str>) -> Result<()> {
        match arg {
            None | Some("-") => {
                self.current_file = None;
                self.write_line(&cmsg(self.opts.lang, "context.use_cleared", &[]));
            }
            Some(raw) => {
                let p = Path::new(raw);
                let rel = if p.is_absolute() {
                    self.engine
                        .relative_for_input(p)
                        .unwrap_or_else(|_| raw.replace('\\', "/"))
                } else {
                    raw.replace('\\', "/")
                };
                self.current_file = Some(rel.clone());
                self.write_line(&cmsg(
                    self.opts.lang,
                    "context.use_set",
                    &[("file", &rel)],
                ));
            }
        }
        Ok(())
    }

    async fn cmd_focus(&mut self, arg: Option<&str>) {
        match arg {
            None | Some("-") => {
                self.focus_task = None;
                self.write_line(&cmsg(self.opts.lang, "context.focus_cleared", &[]));
            }
            Some(raw) => match parse_task_handle(raw, Principal::Human) {
                Ok(Handle::Number(n)) => {
                    let h = format!("T-{n}");
                    self.focus_task = Some(h.clone());
                    self.write_line(&cmsg(
                        self.opts.lang,
                        "context.focus_set",
                        &[("handle", &h)],
                    ));
                }
                _ => {
                    let s = raw.to_string();
                    self.focus_task = Some(s.clone());
                    self.write_line(&cmsg(
                        self.opts.lang,
                        "context.focus_set",
                        &[("handle", &s)],
                    ));
                }
            },
        }
    }

    fn cmd_set(&mut self, args: &[String]) {
        if args.len() < 2 {
            self.write_line(&cmsg(self.opts.lang, "set.usage", &[]));
            self.record_code(2);
            return;
        }
        let key = args[0].as_str();
        let val = args[1..].join(" ");
        if key == "actor" {
            if val.trim().is_empty() {
                self.write_line(&cmsg(self.opts.lang, "set.usage", &[]));
                self.record_code(2);
                return;
            }
            self.actor = val.trim().to_string();
            self.write_line(&cmsg(
                self.opts.lang,
                "set.saved",
                &[("key", key), ("value", &self.actor.clone())],
            ));
            return;
        }
        let settings_dir = match &self.opts.settings_dir_override {
            Some(p) => p.clone(),
            None => match resolve_settings_dir() {
                Ok(p) => p,
                Err(e) => {
                    let c = self.print_anyhow_error(&e);
                    self.record_code(c);
                    return;
                }
            },
        };
        let mut settings = match load_settings(&settings_dir) {
            Ok(s) => s,
            Err(e) => {
                let c = self.print_anyhow_error(&e);
                self.record_code(c);
                return;
            }
        };
        match key {
            "hermes_exe" => {
                settings.hermes_exe = if val.trim().is_empty() || val.trim() == "-" {
                    None
                } else {
                    Some(val.trim().to_string())
                };
            }
            "hermes_route" => match HermesRoute::parse(&val) {
                Some(r) => settings.hermes_route = r,
                None => {
                    self.write_line(&cmsg(self.opts.lang, "set.usage", &[]));
                    self.record_code(2);
                    return;
                }
            },
            "hermes_trust" => match HermesTrust::parse(&val) {
                Some(t) => settings.hermes_trust = t,
                None => {
                    self.write_line(&cmsg(self.opts.lang, "set.usage", &[]));
                    self.record_code(2);
                    return;
                }
            },
            "hermes_env_passthrough" => {
                let mut names = Vec::new();
                for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if part.contains('=') {
                        self.write_line(&cmsg(self.opts.lang, "set.usage", &[]));
                        self.record_code(2);
                        return;
                    }
                    let upper = part.to_ascii_uppercase();
                    if upper.starts_with("LADON_")
                        || upper.starts_with("LIMBO_")
                        || FORBIDDEN_HERMES_ENVS
                            .iter()
                            .any(|f| f.eq_ignore_ascii_case(part))
                    {
                        self.write_line(&cmsg(
                            self.opts.lang,
                            "set.forbidden_env",
                            &[("name", part)],
                        ));
                        self.record_code(8);
                        return;
                    }
                    names.push(part.to_string());
                }
                settings.hermes_env_passthrough = names;
            }
            other => {
                self.write_line(&cmsg(
                    self.opts.lang,
                    "set.invalid_key",
                    &[("key", other)],
                ));
                self.record_code(2);
                return;
            }
        }
        if let Err(e) = save_settings(&settings_dir, &settings) {
            let c = self.print_anyhow_error(&e);
            self.record_code(c);
            return;
        }
        self.write_line(&cmsg(
            self.opts.lang,
            "set.saved",
            &[("key", key), ("value", val.trim())],
        ));
    }

    async fn cmd_hermes(&mut self, args: &[String]) -> Result<i32> {
        let sub = args.first().map(String::as_str);
        match sub {
            Some("doctor") => {
                let opts = self.hermes_launch_opts(self.focus_task.clone(), false);
                match run_doctor(self.engine, &opts, self.presence, self.runner).await {
                    Ok(report) => {
                        for c in &report.checks {
                            let tag = if c.ok { "OK" } else { "FAIL" };
                            self.write_line(&format!("[{tag}] ({}) {}: {}", c.id, c.label, c.detail));
                        }
                        return Ok(if report.ok { 0 } else { 4 });
                    }
                    Err(e) => return Ok(self.print_anyhow_error(&e)),
                }
            }
            Some("config") | Some("print-config") => {
                let settings_dir = match &self.opts.settings_dir_override {
                    Some(p) => p.clone(),
                    None => resolve_settings_dir()?,
                };
                let settings = load_settings(&settings_dir).unwrap_or_default();
                let opts = self.hermes_launch_opts(self.focus_task.clone(), false);
                let env_owned;
                let env = match &self.opts.env_override {
                    Some(v) => v.as_slice(),
                    None => {
                        env_owned = current_env_pairs();
                        env_owned.as_slice()
                    }
                };
                let text = build_print_config_text(
                    self.engine,
                    &opts,
                    &settings,
                    self.opts.global_ignore.as_deref(),
                    env,
                )?;
                self.write_line(text.trim_end());
                return Ok(0);
            }
            Some("status") => {
                let rows = session_status_rows(self.engine).await?;
                if rows.is_empty() {
                    self.write_line("（无 Hermes 启动记录）");
                } else {
                    for r in &rows {
                        let end = r.ended_at.as_deref().unwrap_or("启动后未结束");
                        let code = r
                            .exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "-".to_string());
                        self.write_line(&format!(
                            "{}  slug={}  start={}  end={}  code={}  提案={} 方案={} 批注={} 证据={}",
                            r.launch_id,
                            r.hermes_slug,
                            r.started_at,
                            end,
                            code,
                            r.tasks_created,
                            r.plans_submitted,
                            r.annotations_added,
                            r.evidence_added
                        ));
                    }
                }
                return Ok(0);
            }
            _ => {}
        }

        if !self.is_interactive() {
            let err = DocError::new(
                ErrorCode::NotInteractive,
                cmsg(self.opts.lang, "hermes.script_refused", &[]),
                "在真实控制台窗口中运行 ladon console",
            );
            self.print_doc_error(&err);
            return Ok(doctask_cli::exit_code(ErrorCode::NotInteractive));
        }

        let (focus_task, resume) = match sub {
            None => (self.focus_task.clone(), false),
            Some("resume") => (self.focus_task.clone(), true),
            Some(tok) if looks_like_task_handle(tok) => (Some(tok.to_string()), false),
            Some(_) => {
                self.write_line(&cmsg(self.opts.lang, "hermes.usage", &[]));
                return Ok(2);
            }
        };

        let opts = self.hermes_launch_opts(focus_task, resume);
        let mut out_buf = Vec::new();
        let outcome = {
            let mut prompt = ConsoleConsentPrompt {
                reader: &mut self.reader,
                writer: &mut self.writer,
            };
            launch_hermes(
                self.engine,
                &opts,
                self.presence,
                self.runner,
                &mut prompt,
                &mut |msg| out_buf.push(msg.to_string()),
            )
            .await
        };
        for chunk in out_buf {
            self.write_raw(&chunk);
        }
        match outcome {
            Ok(res) => {
                let code_s = res.exit_code.to_string();
                let tasks_s = res.activity.tasks_created.to_string();
                let plans_s = res.activity.plans_submitted.to_string();
                let notes_s = res.activity.annotations_added.to_string();
                let ev_s = res.activity.evidence_added.to_string();
                self.write_line(&cmsg(
                    self.opts.lang,
                    "hermes.exited",
                    &[
                        ("code", &code_s),
                        ("tasks", &tasks_s),
                        ("plans", &plans_s),
                        ("notes", &notes_s),
                        ("ev", &ev_s),
                    ],
                ));
                let ds = DocStore::new(self.engine.store.clone());
                let summary = self.collect_pending_counts(&ds).await?;
                if summary.total() > 0 {
                    let count_s = summary.total().to_string();
                    let hint = summary.first_next_command();
                    self.write_line(&cmsg(
                        self.opts.lang,
                        "hermes.pending",
                        &[("count", &count_s), ("hint", &hint)],
                    ));
                    self.run_interactive_inbox().await?;
                }
                Ok(0)
            }
            Err(e) => Ok(self.print_anyhow_error(&e)),
        }
    }

    fn hermes_launch_opts(&self, focus_task: Option<String>, resume: bool) -> LaunchOptions {
        LaunchOptions {
            cli_hermes: self.opts.cli_hermes.clone(),
            ladon_exe_override: self.opts.ladon_exe_override.clone(),
            focus_task,
            resume,
            yes: self.opts.hermes_yes,
            no_seed: false,
            actor: self.actor.clone(),
            route_override: None,
            trust_override: None,
            global_ignore: self.opts.global_ignore.clone(),
            settings_dir_override: self.opts.settings_dir_override.clone(),
            env_override: self.opts.env_override.clone(),
        }
    }

    async fn run_interactive_approve(
        &mut self,
        handle: &str,
        option: Option<usize>,
        comment: Option<&str>,
    ) -> i32 {
        let caller = Caller::human(&self.actor, SourceKind::Console);
        let ds = DocStore::new(self.engine.store.clone());
        let flow = match DocFlow::open(self.engine, caller.clone()).await {
            Ok(f) => f.with_edit_support(Box::new(DocEditSupport::new(self.engine))),
            Err(e) => return self.print_anyhow_error(&e),
        };
        if let Err(e) = flow.expire_stale_plan(handle).await {
            return self.print_anyhow_error(&e);
        }
        let (screen, plan_detail) =
            match build_approval_screen(self.engine, &ds, &caller, handle).await {
                Ok(v) => v,
                Err(e) => return self.print_anyhow_error(&e),
            };
        let rendered = render_approval(&screen, self.opts.lang, self.mode());
        self.write_line(&rendered);

        let prompt = cmsg(
            self.opts.lang,
            "approve.choice",
            &[("handle", &screen.task)],
        );
        let Some((ans, _)) = self.read_prompt_line(&prompt) else {
            self.write_line(&cmsg(self.opts.lang, "inbox.aborted", &[]));
            return 0;
        };
        let trimmed = ans.trim();
        if trimmed == screen.task {
            match flow
                .approve(&screen.task, &plan_detail.record.plan_hash, option, comment.unwrap_or(""))
                .await
            {
                Ok(step) => {
                    self.write_line(&cmsg(
                        self.opts.lang,
                        "inbox.done_msg",
                        &[("msg", &format!("{}: {} -> {}", step.handle, step.from, step.to))],
                    ));
                    0
                }
                Err(e) => self.print_anyhow_error(&e),
            }
        } else if trimmed.eq_ignore_ascii_case("n") {
            let reason_prompt = cmsg(self.opts.lang, "inbox.ask_reason", &[]);
            let Some((reason, _)) = self.read_prompt_line(&reason_prompt) else {
                self.write_line(&cmsg(self.opts.lang, "inbox.aborted", &[]));
                return 0;
            };
            if reason.trim().is_empty() {
                self.write_line(&cmsg(self.opts.lang, "inbox.aborted", &[]));
                return 0;
            }
            match flow.reject(&screen.task, reason.trim()).await {
                Ok(step) => {
                    self.write_line(&cmsg(
                        self.opts.lang,
                        "inbox.done_msg",
                        &[("msg", &format!("{}: {} -> {}", step.handle, step.from, step.to))],
                    ));
                    0
                }
                Err(e) => self.print_anyhow_error(&e),
            }
        } else {
            self.write_line(&cmsg(self.opts.lang, "inbox.aborted", &[]));
            0
        }
    }

    async fn run_interactive_inbox(&mut self) -> Result<()> {
        let caller = Caller::human(&self.actor, SourceKind::Console);
        let flow = DocFlow::open(self.engine, caller.clone())
            .await?
            .with_edit_support(Box::new(DocEditSupport::new(self.engine)));
        let inbox = flow.inbox().await?;
        let mut queue: Vec<(InboxBucket, TaskBrief)> = Vec::new();
        for b in inbox.approvals {
            queue.push((InboxBucket::Approval, b));
        }
        for b in inbox.verifications {
            queue.push((InboxBucket::Verification, b));
        }
        for b in inbox.proposals {
            queue.push((InboxBucket::Proposal, b));
        }
        if queue.is_empty() {
            self.write_line(&cmsg(self.opts.lang, "inbox.empty", &[]));
            return Ok(());
        }

        let total = queue.len();
        let mut idx = 0usize;
        let mut expand_clause = false;

        while idx < total {
            let (bucket, ref brief) = queue[idx];
            let card = match self.load_inbox_card(bucket, &brief.handle).await {
                Ok(Some(c)) => c,
                Ok(None) => {
                    idx += 1;
                    expand_clause = false;
                    continue;
                }
                Err(e) => {
                    let _ = self.print_anyhow_error(&e);
                    idx += 1;
                    expand_clause = false;
                    continue;
                }
            };
            self.display_inbox_card(idx + 1, total, &card, expand_clause)
                .await;

            let prompt_key = match bucket {
                InboxBucket::Approval => "inbox.actions_approval",
                InboxBucket::Proposal => "inbox.actions_proposal",
                InboxBucket::Verification => {
                    if card.agent_only_pass {
                        "inbox.actions_verification_agent"
                    } else {
                        "inbox.actions_verification_human"
                    }
                }
            };
            let prompt = cmsg(self.opts.lang, prompt_key, &[]);
            let Some((choice, _)) = self.read_prompt_line(&prompt) else {
                break;
            };
            let key = choice.trim().to_ascii_lowercase();
            match key.as_str() {
                "q" | "quit" => break,
                "s" | "" => {
                    idx += 1;
                    expand_clause = false;
                    continue;
                }
                "m" => {
                    expand_clause = true;
                    continue;
                }
                "a" if bucket == InboxBucket::Approval => {
                    let cp = cmsg(
                        self.opts.lang,
                        "inbox.confirm_handle",
                        &[("handle", &card.handle)],
                    );
                    let Some((typed, _)) = self.read_prompt_line(&cp) else {
                        break;
                    };
                    if typed.trim() != card.handle {
                        self.write_line(&cmsg(self.opts.lang, "inbox.aborted", &[]));
                        continue;
                    }
                    let flow = DocFlow::open(self.engine, caller.clone())
                        .await?
                        .with_edit_support(Box::new(DocEditSupport::new(self.engine)));
                    match flow
                        .approve(&card.handle, &card.shown_hash, None, "")
                        .await
                    {
                        Ok(step) => {
                            self.write_line(&cmsg(
                                self.opts.lang,
                                "inbox.done_msg",
                                &[("msg", &format!("{} -> {}", step.handle, step.to))],
                            ));
                            idx += 1;
                            expand_clause = false;
                        }
                        Err(e) => {
                            if let Some(de) = e.downcast_ref::<DocError>() {
                                self.print_doc_error(de);
                                if matches!(
                                    de.code,
                                    ErrorCode::StaleSubject | ErrorCode::StalePlan
                                ) {
                                    self.write_line(&cmsg(
                                        self.opts.lang,
                                        "inbox.stale_refresh",
                                        &[],
                                    ));
                                    continue;
                                }
                            } else {
                                let _ = self.print_anyhow_error(&e);
                            }
                            idx += 1;
                            expand_clause = false;
                        }
                    }
                }
                "a" if bucket == InboxBucket::Verification => {
                    if card.agent_only_pass {
                        let err = DocError::new(
                            ErrorCode::GuardFailed,
                            "当前只有 Agent 报告的通过证据，不能直接用 [a] 验收",
                            "请使用 [e] 接受 Agent 证据或 [w] 书面豁免后验收",
                        );
                        self.print_doc_error(&err);
                        continue;
                    }
                    let flow = DocFlow::open(self.engine, caller.clone()).await?;
                    match flow
                        .close_with_comment(&card.handle, &card.shown_hash, &[], None, None)
                        .await
                    {
                        Ok(step) => {
                            self.write_line(&cmsg(
                                self.opts.lang,
                                "inbox.done_msg",
                                &[("msg", &format!("{} -> {}", step.handle, step.to))],
                            ));
                            idx += 1;
                            expand_clause = false;
                        }
                        Err(e) => {
                            if let Some(de) = e.downcast_ref::<DocError>() {
                                self.print_doc_error(de);
                                if de.code == ErrorCode::StaleSubject {
                                    self.write_line(&cmsg(
                                        self.opts.lang,
                                        "inbox.stale_refresh",
                                        &[],
                                    ));
                                    continue;
                                }
                            } else {
                                let _ = self.print_anyhow_error(&e);
                            }
                            idx += 1;
                            expand_clause = false;
                        }
                    }
                }
                "e" if bucket == InboxBucket::Verification => {
                    if card.agent_pass_ids.is_empty() {
                        let err = DocError::new(
                            ErrorCode::GuardFailed,
                            "任务没有可接受的 Agent 通过证据",
                            "使用 [a] 或 [w] 完成验收",
                        );
                        self.print_doc_error(&err);
                        continue;
                    }
                    let flow = DocFlow::open(self.engine, caller.clone()).await?;
                    match flow
                        .close_with_comment(
                            &card.handle,
                            &card.shown_hash,
                            &card.agent_pass_ids,
                            None,
                            None,
                        )
                        .await
                    {
                        Ok(step) => {
                            self.write_line(&cmsg(
                                self.opts.lang,
                                "inbox.done_msg",
                                &[("msg", &format!("{} -> {}", step.handle, step.to))],
                            ));
                            idx += 1;
                            expand_clause = false;
                        }
                        Err(e) => {
                            if let Some(de) = e.downcast_ref::<DocError>() {
                                self.print_doc_error(de);
                                if de.code == ErrorCode::StaleSubject {
                                    self.write_line(&cmsg(
                                        self.opts.lang,
                                        "inbox.stale_refresh",
                                        &[],
                                    ));
                                    continue;
                                }
                            } else {
                                let _ = self.print_anyhow_error(&e);
                            }
                        }
                    }
                }
                "w" if bucket == InboxBucket::Verification => {
                    let rp = cmsg(self.opts.lang, "inbox.ask_reason", &[]);
                    let Some((reason, _)) = self.read_prompt_line(&rp) else {
                        break;
                    };
                    if reason.trim().is_empty() {
                        self.write_line(&cmsg(self.opts.lang, "inbox.aborted", &[]));
                        continue;
                    }
                    let flow = DocFlow::open(self.engine, caller.clone()).await?;
                    match flow
                        .close_with_comment(
                            &card.handle,
                            &card.shown_hash,
                            &[],
                            Some(reason.trim()),
                            None,
                        )
                        .await
                    {
                        Ok(step) => {
                            self.write_line(&cmsg(
                                self.opts.lang,
                                "inbox.done_msg",
                                &[("msg", &format!("{} -> {}", step.handle, step.to))],
                            ));
                            idx += 1;
                            expand_clause = false;
                        }
                        Err(e) => {
                            if let Some(de) = e.downcast_ref::<DocError>() {
                                self.print_doc_error(de);
                                if de.code == ErrorCode::StaleSubject {
                                    self.write_line(&cmsg(
                                        self.opts.lang,
                                        "inbox.stale_refresh",
                                        &[],
                                    ));
                                    continue;
                                }
                            } else {
                                let _ = self.print_anyhow_error(&e);
                            }
                        }
                    }
                }
                "p" if bucket == InboxBucket::Proposal => {
                    // Check displayed `shown_hash` against current DB state before adopting so any
                    // concurrent edit produces explicit `E_STALE_SUBJECT` and re-displays.
                    let current = self.load_inbox_card(bucket, &card.handle).await?;
                    let live_hash = current.as_ref().map(|c| c.shown_hash.as_str()).unwrap_or("");
                    if live_hash != card.shown_hash {
                        let err = DocError::new(
                            ErrorCode::StaleSubject,
                            "提案内容自展示后已发生变化",
                            "将重新展示最新内容，请核对后再次采纳",
                        );
                        self.print_doc_error(&err);
                        self.write_line(&cmsg(self.opts.lang, "inbox.stale_refresh", &[]));
                        continue;
                    }
                    let flow = DocFlow::open(self.engine, caller.clone()).await?;
                    match flow.adopt(&card.handle).await {
                        Ok(step) => {
                            self.write_line(&cmsg(
                                self.opts.lang,
                                "inbox.done_msg",
                                &[("msg", &format!("{} adopted ({})", step.handle, step.to))],
                            ));
                            idx += 1;
                            expand_clause = false;
                        }
                        Err(e) => {
                            let _ = self.print_anyhow_error(&e);
                            idx += 1;
                            expand_clause = false;
                        }
                    }
                }
                "r" if matches!(bucket, InboxBucket::Approval | InboxBucket::Proposal) => {
                    let rp = cmsg(self.opts.lang, "inbox.ask_reason", &[]);
                    let Some((reason, _)) = self.read_prompt_line(&rp) else {
                        break;
                    };
                    if reason.trim().is_empty() {
                        self.write_line(&cmsg(self.opts.lang, "inbox.aborted", &[]));
                        continue;
                    }
                    let flow = DocFlow::open(self.engine, caller.clone()).await?;
                    let res = match bucket {
                        InboxBucket::Approval => flow.reject(&card.handle, reason.trim()).await,
                        InboxBucket::Proposal => flow.dismiss(&card.handle, reason.trim()).await,
                        _ => unreachable!(),
                    };
                    match res {
                        Ok(step) => {
                            self.write_line(&cmsg(
                                self.opts.lang,
                                "inbox.done_msg",
                                &[("msg", &format!("{} -> {}", step.handle, step.to))],
                            ));
                            idx += 1;
                            expand_clause = false;
                        }
                        Err(e) => {
                            let _ = self.print_anyhow_error(&e);
                        }
                    }
                }
                _ => {
                    self.write_line(&cmsg(self.opts.lang, "inbox.aborted", &[]));
                }
            }
        }
        Ok(())
    }

    async fn load_inbox_card(
        &self,
        bucket: InboxBucket,
        handle: &str,
    ) -> Result<Option<InboxCard>> {
        let caller = Caller::human(&self.actor, SourceKind::Console);
        let svc = DocTaskService::open(self.engine, caller.clone()).await?;
        let card = match svc.show_task(handle).await {
            Ok(c) => c,
            Err(_) => return Ok(None),
        };
        let ds = DocStore::new(self.engine.store.clone());
        let tasks = ds.tasks().await?;
        let Some(row) = tasks.iter().find(|t| t.id == card.task.id) else {
            return Ok(None);
        };
        let clause_text = self.read_clause_text(&card.task.file_ref, &card.task.base_version_id, &card.task.section).await;
        let plans = ds.plan_details().await?;
        let latest_plan = plans
            .into_iter()
            .filter(|p| p.record.task_id == card.task.id)
            .max_by_key(|p| p.record.plan_no);
        let evs: Vec<EvidenceDetail> = ds
            .evidence_details()
            .await?
            .into_iter()
            .filter(|e| e.record.task_id == card.task.id)
            .collect();

        // Check agent-only passing evidence status using same tail rule as guard 4.5.
        let mut has_human_pass = false;
        let mut agent_pass_ids = Vec::new();
        for ev in &evs {
            let is_verif_kind = matches!(
                ev.record.kind,
                EvidenceKind::TestRun | EvidenceKind::Report | EvidenceKind::Note
            );
            if !is_verif_kind {
                continue;
            }
            match ev.record.result {
                EvidenceResult::Fail => {
                    has_human_pass = false;
                    agent_pass_ids.clear();
                }
                EvidenceResult::Pass => {
                    let is_agent = ev.record.actor_kind == ActorKind::Agent
                        || ev.record.source != EvidenceSource::Ledger
                            && ev.record.actor_kind != ActorKind::Human;
                    if is_agent {
                        agent_pass_ids.push(ev.record.id.clone());
                    } else {
                        has_human_pass = true;
                    }
                }
                _ => {}
            }
        }
        let agent_only_pass = !has_human_pass && !agent_pass_ids.is_empty();

        let plan_hash = latest_plan
            .as_ref()
            .map(|p| p.record.plan_hash.clone())
            .unwrap_or_default();
        let shown_hash = match bucket {
            InboxBucket::Approval => plan_hash.clone(),
            InboxBucket::Verification => {
                let ids: Vec<String> = evs.iter().map(|e| e.record.id.clone()).collect();
                let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
                evidence_hash(&plan_hash, &refs)
            }
            InboxBucket::Proposal => {
                let deps = ds.dependency_edges().await?;
                let mut dep_ids: Vec<String> = deps
                    .into_iter()
                    .filter(|(t, _)| t == &row.id)
                    .map(|(_, d)| d)
                    .collect();
                dep_ids.sort();
                task_content_hash(
                    &row.title,
                    &row.description,
                    &row.anchor_id,
                    row.priority,
                    &dep_ids,
                )
            }
        };

        let approval_preview = if bucket == InboxBucket::Approval {
            build_approval_screen(self.engine, &ds, &caller, handle)
                .await
                .ok()
                .map(|(scr, _)| render_approval(&scr, self.opts.lang, self.mode()))
        } else {
            None
        };

        Ok(Some(InboxCard {
            bucket,
            handle: card.task.handle,
            file: card.task.path,
            clause: if card.task.clause_number.is_empty() {
                card.task.section
            } else {
                card.task.clause_number
            },
            title: card.task.title,
            clause_lines: clause_text.lines().map(str::to_string).collect(),
            plan_summary: latest_plan.map(|p| p.record.summary),
            approval_preview,
            evidence: evs,
            agent_pass_ids,
            agent_only_pass,
            shown_hash,
        }))
    }

    async fn read_clause_text(&self, file_id: &str, version_id: &str, section_key: &str) -> String {
        let Ok(file) = self.engine.store.file_by_id(file_id).await else {
            return String::new();
        };
        let Some(file) = file else {
            return String::new();
        };
        let Ok(bytes) = self.engine.load_version(version_id, None).await else {
            return String::new();
        };
        let ext = Path::new(&file.relative_path)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let out = outline(&bytes, ext);
        if let Some(c) = out.find_key(section_key) {
            if let Some(slice) = crate::doctask_outline::clause_bytes(&bytes, c) {
                return String::from_utf8_lossy(slice).into_owned();
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn display_inbox_card(&mut self, idx: usize, total: usize, card: &InboxCard, expand: bool) {
        let kind_key = match card.bucket {
            InboxBucket::Approval => "inbox.kind_approval",
            InboxBucket::Verification => "inbox.kind_verification",
            InboxBucket::Proposal => "inbox.kind_proposal",
        };
        let kind_label = ctext(self.opts.lang, kind_key);
        let idx_s = idx.to_string();
        let tot_s = total.to_string();
        self.write_line(&cmsg(
            self.opts.lang,
            "inbox.item_header",
            &[
                ("idx", &idx_s),
                ("total", &tot_s),
                ("kind", kind_label),
                ("handle", &card.handle),
                ("file", &card.file),
                ("clause", &card.clause),
            ],
        ));
        self.write_line(&cmsg(
            self.opts.lang,
            "inbox.title",
            &[("title", &cell(&card.title))],
        ));
        self.write_line(&cmsg(
            self.opts.lang,
            "inbox.hash",
            &[("hash", &short_hash(&card.shown_hash))],
        ));

        self.write_line(&cmsg(self.opts.lang, "inbox.clause_header", &[]));
        let limit = if expand { card.clause_lines.len() } else { 20 };
        for l in card.clause_lines.iter().take(limit) {
            self.write_line(&format!("  {}", cell(l)));
        }
        if !expand && card.clause_lines.len() > 20 {
            let rem = (card.clause_lines.len() - 20).to_string();
            self.write_line(&cmsg(self.opts.lang, "inbox.clause_more", &[("rem", &rem)]));
        }

        if let Some(preview) = &card.approval_preview {
            self.write_line(preview);
        } else if let Some(summary) = &card.plan_summary {
            self.write_line(&cmsg(
                self.opts.lang,
                "inbox.plan_summary",
                &[("summary", &cell(summary))],
            ));
        }

        self.write_line(&cmsg(self.opts.lang, "inbox.evidence_header", &[]));
        if card.evidence.is_empty() {
            self.write_line(&cmsg(self.opts.lang, "inbox.evidence_none", &[]));
        } else {
            for (i, ev) in card.evidence.iter().enumerate() {
                let tag = if ev.record.actor_kind == ActorKind::Agent {
                    ctext(self.opts.lang, "inbox.evidence_agent_tag")
                } else {
                    ctext(self.opts.lang, "inbox.evidence_human_tag")
                };
                self.write_line(&format!(
                    "  #{} [{}] {} {} — {}",
                    i + 1,
                    ev.record.kind.as_str(),
                    ev.record.result.as_str(),
                    tag,
                    cell(&ev.summary)
                ));
            }
        }
        if card.bucket == InboxBucket::Verification && card.agent_only_pass {
            self.write_line(&cmsg(self.opts.lang, "inbox.agent_only_warn", &[]));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InboxBucket {
    Approval,
    Verification,
    Proposal,
}

struct InboxCard {
    bucket: InboxBucket,
    handle: String,
    file: String,
    clause: String,
    title: String,
    clause_lines: Vec<String>,
    plan_summary: Option<String>,
    approval_preview: Option<String>,
    evidence: Vec<EvidenceDetail>,
    agent_pass_ids: Vec<String>,
    agent_only_pass: bool,
    shown_hash: String,
}

#[derive(Default)]
struct PendingSummary {
    approvals: Vec<TaskBrief>,
    verifications: Vec<TaskBrief>,
    proposals: Vec<TaskBrief>,
    unconfirmed_anchors: Vec<String>,
    lineage_candidates: usize,
    applying_plans: usize,
}

impl PendingSummary {
    fn total(&self) -> usize {
        self.approvals.len()
            + self.verifications.len()
            + self.proposals.len()
            + self.unconfirmed_anchors.len()
            + self.lineage_candidates
            + self.applying_plans
    }

    fn first_next_command(&self) -> String {
        if let Some(a) = self.approvals.first() {
            return format!("审批 {}", a.handle);
        }
        if let Some(v) = self.verifications.first() {
            return format!("验收 {}", v.handle);
        }
        if let Some(p) = self.proposals.first() {
            return format!("采纳 {}", p.handle);
        }
        if let Some(an) = self.unconfirmed_anchors.first() {
            return format!("确认条款 {an}");
        }
        if self.applying_plans > 0 {
            return "恢复".to_string();
        }
        "待办".to_string()
    }
}

/// Entrypoint invoked by `entry.rs` for `ladon console`.
pub async fn run_console_entry(engine: &Engine, args: &ConsoleArgs) -> Result<i32> {
    let lang = match args.lang.as_deref() {
        Some("en") => Lang::En,
        Some("zh") => Lang::Zh,
        _ => {
            if std::env::var("LADON_LANG")
                .map(|v| v.eq_ignore_ascii_case("en"))
                .unwrap_or(false)
            {
                Lang::En
            } else {
                Lang::Zh
            }
        }
    };
    let presence = SystemConsolePresence;
    let runner = SystemProcessRunner;
    let no_color = std::env::var_os("NO_COLOR").is_some();
    let opts = ConsoleOptions {
        lang,
        mode: detect_mode(presence.stdout_is_real(), no_color),
        actor: args.actor.clone(),
        cli_hermes: args.hermes.clone(),
        open_file: args.open.clone(),
        no_color,
        ..ConsoleOptions::default()
    };

    let _saved = SavedConsoleMode::capture();
    let _ = winconsole::prepare_console_output();
    let _ctrl_gate = CtrlCGate::install();

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut console = Console::new(
        engine,
        io::BufReader::new(stdin.lock()),
        io::BufWriter::new(stdout.lock()),
        &presence,
        &runner,
        opts,
    );
    console.run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashMap};

    fn extract_slots(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            if let Some(end) = rest[start + 1..].find('}') {
                out.insert(rest[start + 1..start + 1 + end].to_string());
                rest = &rest[start + 1 + end + 1..];
            } else {
                break;
            }
        }
        out
    }

    #[test]
    fn tc985_ut158_zh_en_catalog_parity_and_no_duplicates() {
        let zh = console_catalog(Lang::Zh);
        let en = console_catalog(Lang::En);
        assert_eq!(zh.len(), en.len());
        let mut zh_map = HashMap::new();
        for (k, v) in zh {
            assert!(!v.is_empty(), "empty Zh text for `{k}`");
            assert!(zh_map.insert(*k, *v).is_none(), "duplicate Zh key `{k}`");
        }
        let mut en_map = HashMap::new();
        for (k, v) in en {
            assert!(!v.is_empty(), "empty En text for `{k}`");
            assert!(en_map.insert(*k, *v).is_none(), "duplicate En key `{k}`");
        }
        for (k, zv) in &zh_map {
            let ev = en_map
                .get(k)
                .unwrap_or_else(|| panic!("missing En key for `{k}`"));
            assert_eq!(
                extract_slots(zv),
                extract_slots(ev),
                "slot mismatch for `{k}`"
            );
        }
        for k in en_map.keys() {
            assert!(zh_map.contains_key(k), "missing Zh key for `{k}`");
        }
    }

    #[test]
    fn tc986_ut158_tokenizer_quotes_escapes_and_windows_paths() {
        // Double quotes, Chinese paired quotes, Windows backslash paths intact.
        let line = r#"批注 docs\a.md #2 “这是 ‘内嵌’ 批注” --rationale "quoted \"inner\"" "#;
        let toks = tokenize_line(line).unwrap();
        assert_eq!(
            toks,
            vec![
                "批注",
                r"docs\a.md",
                "#2",
                "这是 ‘内嵌’ 批注",
                "--rationale",
                "quoted \"inner\""
            ]
        );

        // Unclosed ASCII / Chinese quotes & trailing backslash rejected cleanly.
        assert_eq!(tokenize_line("new a.md #1 \"unclosed"), Err(TokenizeError::UnclosedQuote));
        assert_eq!(tokenize_line("new a.md #1 “unclosed"), Err(TokenizeError::UnclosedQuote));
        assert_eq!(tokenize_line("outline docs\\"), Err(TokenizeError::TrailingEscape));
    }

    #[test]
    fn tc987_ut158_suggest_and_contextual_rewriting() {
        assert_eq!(suggest_command("outlin"), Some("outline"));
        assert_eq!(suggest_command("/aprove"), Some("approve"));
        assert_eq!(suggest_command("xyzzzzzzz"), None);

        let a = rewrite_doc_argv(
            &["大纲".into()],
            Some("spec.md"),
            None,
            Lang::Zh,
            "owner",
            true,
        );
        assert_eq!(
            a,
            vec!["doc", "--lang", "zh", "--actor", "owner", "--no-color", "outline", "spec.md"]
        );

        let b = rewrite_doc_argv(
            &["/批注".into(), "#2".into(), "补充说明".into()],
            Some("spec.md"),
            None,
            Lang::En,
            "human",
            false,
        );
        assert_eq!(
            b,
            vec!["doc", "--lang", "en", "--actor", "human", "note", "spec.md", "#2", "补充说明"]
        );

        let c = rewrite_doc_argv(
            &["审批".into()],
            None,
            Some("T-12"),
            Lang::Zh,
            "human",
            true,
        );
        assert_eq!(
            c,
            vec!["doc", "--lang", "zh", "--actor", "human", "--no-color", "approve", "T-12"]
        );
    }
}
