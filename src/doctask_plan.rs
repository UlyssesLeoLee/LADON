//! Edit-plan preparation, diff preview, controlled application (A1-A4), and crash recovery
//! (`doc recover`) for document tasks (detailed design section 8).
//!
//! This module contains no SQL: every persistence call goes through `DocStore` and `Engine`.

use crate::doctask_flow::{EditPlanSupport, EditSubject};
use crate::doctask_model::{
    check_plan_target, normalize_new_text, parse_section_selector, sha256_hex, validate_text,
    ActorKind, AnchorState, DocError, EditKind, ErrorCode, EvidenceKind, EvidenceResult,
    EvidenceSource, PlanRecord, PlanStatus, Principal, TaskState, MAX_REASON_CHARS,
    MAX_TARGET_FILE_BYTES,
};
use crate::doctask_outline::{insert_after_clause, outline, replace_clause, resolve};
use crate::doctask_reconcile::reconcile_decision;
use crate::doctask_render::{ApprovalScreen, BaselineCheck};
use crate::doctask_service::{Caller, DocTaskService};
use crate::doctask_store::{
    DocStore, NewEvent, PlanDetail, RowWrite, StepEvent, TaskRow,
};
use crate::engine::{
    commit_staging_dir, digest_path, normalise_relative, place_file_without_replacing, CommitHooks,
    Engine,
};
use crate::model::{CaptureResult, FileRecord, VersionRecord};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;
use similar::{ChangeTag, TextDiff};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use turso::Value;
use uuid::Uuid;

const LEDGER_SUMMARY_LIMIT_CHARS: usize = 120;

fn doc_err(code: ErrorCode, msg: impl Into<String>, hint: impl Into<String>) -> anyhow::Error {
    DocError::new(code, msg, hint).into()
}

fn doc_err_detail(
    code: ErrorCode,
    msg: impl Into<String>,
    hint: impl Into<String>,
    detail: impl Into<String>,
) -> anyhow::Error {
    DocError::new(code, msg, hint).with_detail(detail).into()
}

fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn now_utc() -> String {
    Utc::now().to_rfc3339()
}

fn ext_of(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

fn handle_of(task_no: i64) -> String {
    format!("T-{task_no}")
}

/// Checks that `relative_path` does not target internal `.ladon` or `.git` folders or traverse.
pub(crate) fn check_target_relative_path(relative_path: &str) -> Result<(), DocError> {
    if relative_path.is_empty() || relative_path.starts_with('/') || relative_path.starts_with('\\')
    {
        return Err(DocError::new(
            ErrorCode::InvalidArg,
            "目标路径必须为工作区相对路径",
            "提供工作区内的相对路径",
        ));
    }
    for seg in relative_path.split(['/', '\\']) {
        if seg == ".." || seg.contains(':') {
            return Err(DocError::new(
                ErrorCode::InvalidArg,
                "目标路径包含不允许的路径分量",
                "移除 .. 或盘符前缀后重试",
            ));
        }
        if seg.eq_ignore_ascii_case(".ladon") || seg.eq_ignore_ascii_case(".git") {
            return Err(DocError::new(
                ErrorCode::InvalidArg,
                "不能对 .ladon 或 .git 目录提交编辑方案",
                "选择工作区内的受跟踪文档文件",
            ));
        }
    }
    if normalise_relative(relative_path).is_empty() {
        return Err(DocError::new(
            ErrorCode::InvalidArg,
            "目标路径为空",
            "提供受跟踪文档文件",
        ));
    }
    Ok(())
}

/// Splices `new_text` at byte level inside `bytes` using `doctask_outline` rules.
pub fn splice_bytes(
    bytes: &[u8],
    relative_path: &str,
    section: &str,
    kind: EditKind,
    new_text: &str,
) -> Result<Vec<u8>> {
    if kind == EditKind::AnalysisOnly {
        return Err(doc_err(
            ErrorCode::InvalidArg,
            "只分析方案没有字节拼接目标",
            "使用 replace_section 或 insert_after_section",
        ));
    }
    let ext = ext_of(relative_path);
    check_plan_target(ext, bytes)?;
    let normalized = normalize_new_text(new_text)?;
    let selector = parse_section_selector(Some(section))?;
    let doc_outline = outline(bytes, ext);
    let clause = resolve(&doc_outline, &selector)?;
    let spliced = match kind {
        EditKind::ReplaceSection => replace_clause(bytes, ext, clause, &normalized)?,
        EditKind::InsertAfterSection => insert_after_clause(bytes, ext, clause, &normalized)?,
        EditKind::AnalysisOnly => unreachable!(),
    };
    Ok(spliced)
}

/// Preview of one edit plan computed from its `expected_version_id` CAS bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffPreview {
    pub expected_version_id: String,
    pub expected_hash: String,
    pub result_bytes: Vec<u8>,
    pub result_hash: String,
    pub patch: String,
    pub diff_lines: Vec<String>,
    pub added: u64,
    pub removed: u64,
}

/// Computes unified diff (`similar`) and counts lines added/removed between `old_bytes` and
/// `new_bytes` for `relative_path`.
pub fn compute_unified_diff(
    old_bytes: &[u8],
    new_bytes: &[u8],
    relative_path: &str,
) -> Result<(String, Vec<String>, u64, u64)> {
    let old_str = std::str::from_utf8(old_bytes).map_err(|_| {
        doc_err(
            ErrorCode::UnsupportedFile,
            "期望版本不是有效 UTF-8 文本",
            "只能为 UTF-8 文档生成差异预览",
        )
    })?;
    let new_str = std::str::from_utf8(new_bytes).map_err(|_| {
        doc_err(
            ErrorCode::UnsupportedFile,
            "结果字节不是有效 UTF-8 文本",
            "检查方案文本后重试",
        )
    })?;
    let diff = TextDiff::from_lines(old_str, new_str);
    let patch = diff
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{relative_path}"), &format!("b/{relative_path}"))
        .to_string();
    let mut added = 0u64;
    let mut removed = 0u64;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }
    let diff_lines = split_diff_lines(&patch);
    Ok((patch, diff_lines, added, removed))
}

fn split_diff_lines(patch: &str) -> Vec<String> {
    if patch.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = patch.split('\n').map(|s| s.to_string()).collect();
    if matches!(lines.last(), Some(last) if last.is_empty()) {
        lines.pop();
    }
    lines
}

/// Applies a unified diff patch emitted by [`compute_unified_diff`] onto `base` bytes,
/// preserving exact CRLF/LF endings and absent trailing newlines.
pub fn apply_unified_patch(base: &[u8], patch: &str) -> Result<Vec<u8>> {
    if patch.trim().is_empty() {
        return Ok(base.to_vec());
    }
    let base_str = std::str::from_utf8(base).map_err(|e| anyhow!("base is not UTF-8: {e}"))?;
    let base_lines = split_lines_keep_ending(base_str);
    let raw_patch_lines = split_diff_lines(patch);
    let mut out = String::with_capacity(base.len());
    let mut cursor = 0usize; // 0-based index into base_lines
    let mut idx = 0usize;
    while idx < raw_patch_lines.len() {
        let line = &raw_patch_lines[idx];
        if line.starts_with("--- ") || line.starts_with("+++ ") {
            idx += 1;
            continue;
        }
        if !line.starts_with("@@ ") {
            return Err(anyhow!("unexpected patch line outside hunk: {line:?}"));
        }
        let (old_start, old_len) = parse_hunk_header(line)?;
        let target_idx = if old_len == 0 {
            old_start
        } else {
            old_start
                .checked_sub(1)
                .ok_or_else(|| anyhow!("invalid hunk start {old_start}"))?
        };
        if target_idx < cursor || target_idx > base_lines.len() {
            return Err(anyhow!(
                "hunk out of range: target {target_idx}, cursor {cursor}, lines {}",
                base_lines.len()
            ));
        }
        while cursor < target_idx {
            out.push_str(&base_lines[cursor]);
            cursor += 1;
        }
        idx += 1;
        while idx < raw_patch_lines.len() {
            let entry = &raw_patch_lines[idx];
            if entry.starts_with("@@ ") || entry.starts_with("--- ") {
                break;
            }
            if entry == r"\ No newline at end of file" {
                idx += 1;
                continue;
            }
            let next_is_no_nl = raw_patch_lines
                .get(idx + 1)
                .is_some_and(|n| n == r"\ No newline at end of file");
            let mut chars = entry.chars();
            let prefix = chars.next().ok_or_else(|| anyhow!("empty hunk line"))?;
            let body: &str = chars.as_str();
            let reconstructed = if next_is_no_nl {
                body.to_string()
            } else {
                format!("{body}\n")
            };
            match prefix {
                ' ' => {
                    let existing = base_lines
                        .get(cursor)
                        .ok_or_else(|| anyhow!("patch context past EOF at line {cursor}"))?;
                    if *existing != reconstructed {
                        return Err(anyhow!(
                            "context mismatch at line {cursor}: expected {existing:?}, got {reconstructed:?}"
                        ));
                    }
                    out.push_str(existing);
                    cursor += 1;
                }
                '-' => {
                    let existing = base_lines
                        .get(cursor)
                        .ok_or_else(|| anyhow!("patch delete past EOF at line {cursor}"))?;
                    if *existing != reconstructed {
                        return Err(anyhow!(
                            "delete mismatch at line {cursor}: expected {existing:?}, got {reconstructed:?}"
                        ));
                    }
                    cursor += 1;
                }
                '+' => {
                    out.push_str(&reconstructed);
                }
                other => {
                    return Err(anyhow!("invalid unified diff line prefix {other:?}"));
                }
            }
            idx += 1;
        }
    }
    while cursor < base_lines.len() {
        out.push_str(&base_lines[cursor]);
        cursor += 1;
    }
    Ok(out.into_bytes())
}

fn split_lines_keep_ending(s: &str) -> Vec<String> {
    if s.is_empty() {
        return Vec::new();
    }
    let bytes = s.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (idx, b) in bytes.iter().enumerate() {
        if *b == b'\n' {
            lines.push(s[start..=idx].to_string());
            start = idx + 1;
        }
    }
    if start < bytes.len() {
        lines.push(s[start..].to_string());
    }
    lines
}

fn parse_hunk_header(header: &str) -> Result<(usize, usize)> {
    // "@@ -l,s +l,s @@..." or "@@ -l +l @@..."
    let inner = header
        .strip_prefix("@@ ")
        .and_then(|s| s.split(" @@").next())
        .ok_or_else(|| anyhow!("invalid hunk header: {header}"))?;
    let old_part = inner
        .split_whitespace()
        .find(|tok| tok.starts_with('-'))
        .ok_or_else(|| anyhow!("missing old range in hunk header: {header}"))?;
    let range = &old_part[1..];
    if let Some((start, count)) = range.split_once(',') {
        Ok((start.parse()?, count.parse()?))
    } else {
        Ok((range.parse()?, 1))
    }
}

/// Real implementation of `EditPlanSupport` registered on `DocFlow`.
pub struct DocEditSupport<'a> {
    engine: &'a Engine,
}

impl<'a> DocEditSupport<'a> {
    /// Creates edit support backed by `engine`.
    pub fn new(engine: &'a Engine) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl EditPlanSupport for DocEditSupport<'_> {
    async fn prepare(
        &self,
        target: &FileRecord,
        section: &str,
        kind: EditKind,
        new_text: &str,
    ) -> Result<EditSubject> {
        check_target_relative_path(&target.relative_path)?;
        let _ = parse_section_selector(Some(section))?;
        let latest = self
            .engine
            .store
            .latest_version(&target.id)
            .await?
            .ok_or_else(|| doc_err(ErrorCode::NotFound, "文件尚无版本记录", "先捕获文件后重试"))?;
        let cas_bytes = self
            .engine
            .load_version(&latest.id, None)
            .await
            .map_err(|_| doc_err(ErrorCode::FileMissing, "目标版本字节不在本地", "确保本地对象存在"))?;
        if sha256_hex(&cas_bytes) != latest.content_hash {
            return Err(doc_err(
                ErrorCode::Integrity,
                "目标版本对象内容校验失败",
                "运行 verify 检查对象完整性",
            ));
        }
        let target_abs = self.engine.verify_commit_target(&target.relative_path).map_err(
            |e| {
                let raw = self.engine.root.join(normalise_relative(&target.relative_path));
                if !raw.exists() {
                    doc_err(ErrorCode::FileMissing, "工作区目标文件不存在", "恢复或重新捕获后重试")
                } else {
                    doc_err_detail(
                        ErrorCode::InvalidArg,
                        "目标文件路径不可用于方案编辑",
                        "确认路径位于工作区且无链接或内部目录",
                        format!("{e:#}"),
                    )
                }
            },
        )?;
        let meta = fs::symlink_metadata(&target_abs).map_err(|_| {
            doc_err(ErrorCode::FileMissing, "工作区目标文件不存在", "检查文件是否存在")
        })?;
        if !meta.is_file() {
            return Err(doc_err(
                ErrorCode::UnsupportedFile,
                "编辑目标不是普通文件",
                "选择受跟踪的普通文本文件",
            ));
        }
        if meta.len() as usize > MAX_TARGET_FILE_BYTES {
            return Err(doc_err(
                ErrorCode::PlanTooLarge,
                "目标文件超过 1 MiB 上限",
                "拆分文档或改用只分析方案",
            ));
        }
        let disk_digest = digest_path(&target_abs)?;
        if disk_digest != latest.content_hash {
            return Err(doc_err(
                ErrorCode::FileChanged,
                "工作区文件与账本最新版本不一致",
                "先运行 scan 或 capture 后再提交编辑方案",
            ));
        }
        let result_bytes = splice_bytes(&cas_bytes, &target.relative_path, section, kind, new_text)?;
        Ok(EditSubject {
            expected_version_id: latest.id,
            expected_hash: latest.content_hash,
            result_hash: sha256_hex(&result_bytes),
        })
    }
}

/// Computes diff preview for a plan against its `expected_version_id` bytes in CAS.
pub async fn preview_plan_diff(
    engine: &Engine,
    plan: &PlanRecord,
    relative_path: &str,
) -> Result<DiffPreview> {
    if plan.edit_kind == EditKind::AnalysisOnly {
        return Err(doc_err(
            ErrorCode::InvalidArg,
            "只分析方案没有差异可预览",
            "只有编辑方案可生成字节差异",
        ));
    }
    let cas_bytes = engine
        .load_version(&plan.expected_version_id, None)
        .await
        .map_err(|_| {
            doc_err(
                ErrorCode::StalePlan,
                "方案期望版本字节不在本地，无法预览差异",
                "退回分析阶段后重新提交方案",
            )
        })?;
    if sha256_hex(&cas_bytes) != plan.expected_hash {
        return Err(doc_err(
            ErrorCode::StalePlan,
            "期望版本对象与方案绑定哈希不符，方案已过期",
            "退回分析阶段后重新提交方案",
        ));
    }
    let result_bytes = splice_bytes(
        &cas_bytes,
        relative_path,
        &plan.target_section,
        plan.edit_kind,
        &plan.new_text,
    )?;
    let result_hash = sha256_hex(&result_bytes);
    if result_hash != plan.result_hash {
        return Err(doc_err(
            ErrorCode::Conflict,
            "重算拼接结果哈希与方案记录不符",
            "退回分析阶段后重新提交方案",
        ));
    }
    let (patch, diff_lines, added, removed) =
        compute_unified_diff(&cas_bytes, &result_bytes, relative_path)?;
    Ok(DiffPreview {
        expected_version_id: plan.expected_version_id.clone(),
        expected_hash: plan.expected_hash.clone(),
        result_bytes,
        result_hash,
        patch,
        diff_lines,
        added,
        removed,
    })
}

/// Builds a complete [`ApprovalScreen`] (including `similar` diff, target-section baseline
/// comparison, other active plans on the same file, dependencies, and anchor status) for CLI and
/// console approval prompts.
pub async fn build_approval_screen(
    engine: &Engine,
    ds: &DocStore,
    caller: &Caller,
    handle: &str,
) -> Result<(ApprovalScreen, PlanDetail)> {
    let svc = DocTaskService::attach(engine, caller.clone()).await?;
    let card = svc.show_task(handle).await?;
    let task_view = card.task;
    let plan_details = ds.plan_details().await?;
    let latest = plan_details
        .iter()
        .filter(|p| p.record.task_id == task_view.id)
        .max_by_key(|p| p.record.plan_no)
        .cloned()
        .ok_or_else(|| doc_err(ErrorCode::NotFound, "任务没有方案", "先提交方案"))?;
    let plan = &latest.record;
    let clause = if task_view.clause_number.is_empty() {
        task_view.section.clone()
    } else {
        format!("{} ({})", task_view.section, task_view.clause_number)
    };
    let anchor = AnchorState::parse(&task_view.anchor_state).unwrap_or(AnchorState::Unchecked);
    let mut deps_map: HashMap<String, String> = HashMap::new();
    for t in ds.tasks().await? {
        deps_map.insert(t.id, format!("{} ({})", handle_of(t.task_no), t.status));
    }
    let dependencies: Vec<String> = ds
        .dependency_edges()
        .await?
        .into_iter()
        .filter(|(from, _)| *from == task_view.id)
        .map(|(_, dep_id)| deps_map.get(&dep_id).cloned().unwrap_or(dep_id))
        .collect();

    if plan.edit_kind == EditKind::AnalysisOnly {
        let screen = ApprovalScreen {
            task: task_view.handle,
            task_title: task_view.title,
            clause,
            target_file: String::new(),
            target_section: String::new(),
            submitted_by: latest.submitted_by.clone(),
            submitted_kind: plan.submitted_by_kind,
            session: latest.session.clone(),
            summary: plan.summary.clone(),
            risk: plan.risk,
            impact: plan.impact.clone(),
            options: plan.options.clone(),
            diff: Vec::new(),
            expected_hash: plan.plan_hash.clone(),
            result_hash: String::new(),
            baseline: BaselineCheck::NoBaseline,
            other_plans: Vec::new(),
            dependencies,
            anchor,
        };
        return Ok((screen, latest));
    }

    let target_file = engine
        .store
        .file_by_id(&plan.target_file_id)
        .await?
        .ok_or_else(|| doc_err(ErrorCode::FileMissing, "目标文件已不在账本中", "重新提交方案"))?;
    let preview = preview_plan_diff(engine, plan, &target_file.relative_path).await?;
    let baseline = check_section_baseline(engine, ds, &target_file, plan).await?;
    let mut task_handles = HashMap::new();
    for t in ds.tasks().await? {
        task_handles.insert(t.id, handle_of(t.task_no));
    }
    let other_plans: Vec<String> = plan_details
        .iter()
        .filter(|other| {
            other.record.task_id != task_view.id
                && other.record.target_file_id == plan.target_file_id
                && matches!(other.record.status, PlanStatus::Approved | PlanStatus::Applying)
        })
        .map(|other| {
            let h = task_handles
                .get(&other.record.task_id)
                .cloned()
                .unwrap_or_else(|| other.record.task_id.clone());
            format!(
                "{h} P-{} ({})",
                other.record.plan_no,
                other.record.status.as_str()
            )
        })
        .collect();

    let screen = ApprovalScreen {
        task: task_view.handle,
        task_title: task_view.title,
        clause,
        target_file: target_file.relative_path,
        target_section: plan.target_section.clone(),
        submitted_by: latest.submitted_by.clone(),
        submitted_kind: plan.submitted_by_kind,
        session: latest.session.clone(),
        summary: plan.summary.clone(),
        risk: plan.risk,
        impact: plan.impact.clone(),
        options: plan.options.clone(),
        diff: preview.diff_lines,
        expected_hash: plan.expected_hash.clone(),
        result_hash: plan.result_hash.clone(),
        baseline,
        other_plans,
        dependencies,
        anchor,
    };
    Ok((screen, latest))
}

async fn check_section_baseline(
    engine: &Engine,
    ds: &DocStore,
    target_file: &FileRecord,
    plan: &PlanRecord,
) -> Result<BaselineCheck> {
    let active = ds
        .baselines(Some(&target_file.id))
        .await?
        .into_iter()
        .find(|b| b.revoked_at.is_none());
    let Some(baseline) = active else {
        return Ok(BaselineCheck::NoBaseline);
    };
    let ext = ext_of(&target_file.relative_path);
    let selector = parse_section_selector(Some(&plan.target_section))?;
    let exp_bytes = engine.load_version(&plan.expected_version_id, None).await?;
    let base_bytes = engine.load_version(&baseline.version_id, None).await?;
    let exp_outline = outline(&exp_bytes, ext);
    let base_outline = outline(&base_bytes, ext);
    let Ok(exp_clause) = resolve(&exp_outline, &selector) else {
        return Ok(BaselineCheck::Differs);
    };
    let base_clause = base_outline
        .find_key(&exp_clause.key)
        .or_else(|| resolve(&base_outline, &selector).ok());
    match base_clause {
        Some(c) if c.full_hash == exp_clause.full_hash => Ok(BaselineCheck::Matches),
        _ => Ok(BaselineCheck::Differs),
    }
}

/// Hooks invoked around every phase of `apply_plan_with_hook` (design IT-059).
#[async_trait]
pub trait ApplyHooks: CommitHooks {
    async fn after_a1(&self, _plan_id: &str) -> Result<()> {
        Ok(())
    }
    async fn after_a2(&self, _target: &Path) -> Result<()> {
        Ok(())
    }
    async fn after_capture(&self, _target: &Path) -> Result<()> {
        Ok(())
    }
}

struct NoopApplyHooks;

#[async_trait]
impl CommitHooks for NoopApplyHooks {}

#[async_trait]
impl ApplyHooks for NoopApplyHooks {}

/// Result of applying an approved edit plan (`A1`–`A4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyResult {
    pub task_id: String,
    pub handle: String,
    pub plan_id: String,
    pub plan_no: i64,
    pub target_file_id: String,
    pub target_path: String,
    pub prev_version_id: String,
    pub applied_version_id: String,
    pub ledger_event_id: String,
    pub capture_actor: String,
    pub capture_reason: String,
    pub capture_status: String,
}

fn format_ledger_reason(handle: &str, plan_no: i64, approver: &str, summary: &str) -> String {
    let trimmed: String = summary.chars().take(LEDGER_SUMMARY_LIMIT_CHARS).collect();
    format!("[{handle}] 方案{plan_no} 批准人 {approver}: {trimmed}")
}

fn stage_rel_paths(plan_id: &str) -> (String, String) {
    (
        format!(".ladon/stage/{plan_id}.stage"),
        format!(".ladon/stage/{plan_id}.backup"),
    )
}

fn stage_abs_paths(root: &Path, plan_id: &str) -> (PathBuf, PathBuf) {
    let dir = commit_staging_dir(root);
    (
        dir.join(format!("{plan_id}.stage")),
        dir.join(format!("{plan_id}.backup")),
    )
}

fn cleanup_stage_files(stage_path: &Path, backup_path: &Path) {
    let _ = fs::remove_file(stage_path);
    let _ = fs::remove_file(backup_path);
}

fn is_anchor_settled(task: &TaskRow, review: Option<&crate::doctask_store::AnchorReview>) -> bool {
    let state = task
        .anchor_state
        .as_deref()
        .and_then(AnchorState::parse)
        .unwrap_or(AnchorState::Orphaned);
    let baseline_bound = task
        .baseline_id
        .as_deref()
        .is_some_and(|id| !id.is_empty());
    let reviewed = review.is_some_and(|r| r.reviewed_version_id == r.current_version_id);
    state.is_settled(baseline_bound, reviewed)
}

fn find_human_task<'a>(tasks: &'a [TaskRow], handle: &str) -> Result<&'a TaskRow> {
    let parsed = crate::doctask_model::parse_task_handle(handle, Principal::Human)?;
    let matches: Vec<&TaskRow> = match parsed {
        crate::doctask_model::Handle::Number(n) => {
            tasks.iter().filter(|t| t.task_no == n).collect()
        }
        crate::doctask_model::Handle::Uuid(u) => tasks.iter().filter(|t| t.id == u).collect(),
        crate::doctask_model::Handle::Prefix(p) => {
            tasks.iter().filter(|t| t.id.starts_with(p.as_str())).collect()
        }
    };
    if matches.is_empty() {
        return Err(doc_err(ErrorCode::NotFound, "没有找到任务", "检查任务编号"));
    }
    if matches.len() > 1 {
        return Err(doc_err(
            ErrorCode::Ambiguous,
            "任务编号前缀匹配多个任务",
            "提供更长的前缀或完整编号",
        ));
    }
    Ok(matches[0])
}

/// Applies the approved edit plan of `handle` (`A1`–`A4`, design section 8.3). Human only.
pub async fn apply_plan(
    engine: &Engine,
    caller: &Caller,
    handle: &str,
    expected_plan_hash: Option<&str>,
) -> Result<ApplyResult> {
    apply_plan_with_hook(engine, caller, handle, expected_plan_hash, &NoopApplyHooks).await
}

/// Fault-injectable [`apply_plan`] variant for testing interrupted or concurrent steps (`IT-059`).
pub async fn apply_plan_with_hook(
    engine: &Engine,
    caller: &Caller,
    handle: &str,
    expected_plan_hash: Option<&str>,
    hooks: &dyn ApplyHooks,
) -> Result<ApplyResult> {
    if caller.principal != Principal::Human {
        return Err(doc_err(
            ErrorCode::HumanOnly,
            "应用编辑方案是人工专属操作",
            "请所有者在 LADON 控制台执行 doc apply",
        ));
    }
    let ds = DocStore::new(engine.store.clone());
    let tasks = ds.tasks().await?;
    let initial_task = find_human_task(&tasks, handle)?.clone();
    if initial_task.proposal_state != "accepted" {
        return Err(doc_err(
            ErrorCode::TransitionDenied,
            "提案尚未被采纳，不能应用",
            "请先采纳提案",
        ));
    }
    let status = TaskState::parse(&initial_task.status).unwrap_or(TaskState::Open);
    if status != TaskState::Working {
        return Err(doc_err(
            ErrorCode::TransitionDenied,
            "只有在执行中（working）状态才能应用方案",
            "先批准方案或检查当前状态",
        ));
    }

    reconcile_decision(engine, &ds, &initial_task.anchor_id).await?;
    let tasks = ds.tasks().await?;
    let task = find_human_task(&tasks, handle)?.clone();
    let task_handle = handle_of(task.task_no);
    let reviews: HashMap<_, _> = ds
        .anchor_reviews()
        .await?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    if !is_anchor_settled(&task, reviews.get(&task.anchor_id)) {
        return Err(doc_err(
            ErrorCode::AnchorBroken,
            "任务锚点尚未确认或已断裂，不能应用方案",
            "运行 doc ack、doc relocate 或 doc rebase 后重试",
        ));
    }

    let plan_details = ds.plan_details().await?;
    let plan_detail = plan_details
        .into_iter()
        .filter(|p| p.record.task_id == task.id)
        .max_by_key(|p| p.record.plan_no)
        .ok_or_else(|| doc_err(ErrorCode::NotFound, "任务没有方案", "先提交并批准方案"))?;
    let plan = plan_detail.record.clone();
    if plan.edit_kind == EditKind::AnalysisOnly {
        return Err(doc_err(
            ErrorCode::InvalidArg,
            "只分析方案无需应用到文件",
            "完成工作后直接报告验证",
        ));
    }
    if plan.status == PlanStatus::Applying {
        return Err(doc_err(
            ErrorCode::TransitionDenied,
            "该方案处于未完成的应用状态（applying）",
            "先运行 doc recover 收敛状态",
        ));
    }
    if plan.status != PlanStatus::Approved {
        return Err(doc_err(
            ErrorCode::TransitionDenied,
            "只能应用已批准（approved）的最新方案",
            "等待方案批准或退回分析后重新提交",
        ));
    }
    if let Some(expected) = expected_plan_hash {
        if expected != plan.plan_hash {
            return Err(doc_err(
                ErrorCode::StaleSubject,
                "展示后方案已变化，未写入",
                "重新运行以查看最新方案",
            ));
        }
    }

    let target_file = engine
        .store
        .file_by_id(&plan.target_file_id)
        .await?
        .ok_or_else(|| {
            doc_err(
                ErrorCode::FileMissing,
                "方案目标文件已不在账本中",
                "退回分析阶段后重新提交方案",
            )
        })?;
    check_target_relative_path(&target_file.relative_path)?;
    // Safety verification of path components and reparse points runs before A1 so junction targets
    // fail cleanly without mutating state or moving files.
    let target_abs_precheck = engine
        .root
        .join(normalise_relative(&target_file.relative_path));
    if target_abs_precheck.exists() {
        engine
            .verify_commit_target(&target_file.relative_path)
            .map_err(|e| {
                doc_err_detail(
                    ErrorCode::InvalidArg,
                    "目标路径安全校验失败，未做任何移动",
                    "移除链接或目录联接后重试",
                    format!("{e:#}"),
                )
            })?;
    }
    let latest_ver = engine
        .store
        .latest_version(&plan.target_file_id)
        .await?
        .ok_or_else(|| {
            doc_err(
                ErrorCode::StalePlan,
                "目标文件缺少版本记录，方案已过期",
                "退回分析阶段后重新提交方案",
            )
        })?;
    if latest_ver.id != plan.expected_version_id {
        return Err(doc_err(
            ErrorCode::StalePlan,
            "目标文件在账本中已有新版本，方案已过期",
            "执行 doc status analysis 重做方案",
        ));
    }

    let approver = find_plan_approver(&ds, &plan.id)
        .await?
        .unwrap_or_else(|| caller.name.clone());
    let reason = format_ledger_reason(&task_handle, plan.plan_no, &approver, &plan.summary);
    let (stage_rel, backup_rel) = stage_rel_paths(&plan.id);
    let (stage_abs, backup_abs) = stage_abs_paths(&engine.root, &plan.id);

    // A1: approved -> applying + dt.commit.started
    let a1_writes = vec![RowWrite::UpdateOneWhere {
        table: "doc_task_plans",
        filters: vec![
            ("id", text(&plan.id)),
            ("status", text(PlanStatus::Approved.as_str())),
        ],
        values: vec![("status", text(PlanStatus::Applying.as_str()))],
    }];
    let a1_event = StepEvent {
        id: new_id(),
        event: NewEvent {
            task_id: task.id.clone(),
            file_id: target_file.id.clone(),
            subject_kind: "plan".to_string(),
            subject_id: plan.id.clone(),
            kind: "dt.commit.started".to_string(),
            from_status: String::new(),
            to_status: String::new(),
            actor: caller.name.clone(),
            actor_kind: ActorKind::Human,
            session: String::new(),
            claimed_session: String::new(),
            payload_json: json!({
                "task": task_handle,
                "plan_id": plan.id,
                "plan_no": plan.plan_no,
                "expected_version_id": plan.expected_version_id,
                "expected_hash": plan.expected_hash,
                "result_hash": plan.result_hash,
                "stage_path": stage_rel,
                "backup_path": backup_rel,
            })
            .to_string(),
        },
    };
    ds.commit_step(None, &a1_writes, &[a1_event]).await?;
    hooks.after_a1(&plan.id).await?;

    // A2: recompute spliced bytes from expected_version_id and check live disk file matches expected_hash.
    let a2_res = verify_a2(engine, &target_file, &plan).await;
    let result_bytes = match a2_res {
        Ok(bytes) => bytes,
        Err(conflict_detail) => {
            mark_conflicted(
                &ds,
                caller,
                &task,
                &target_file.id,
                &plan.id,
                &plan.expected_hash,
                &conflict_detail,
            )
            .await?;
            return Err(doc_err_detail(
                ErrorCode::Conflict,
                "目标文件在应用前已变化，方案标记为冲突",
                "运行 doc status <T> analysis --reason ... 重做方案",
                conflict_detail,
            ));
        }
    };
    hooks
        .after_a2(&engine.root.join(normalise_relative(&target_file.relative_path)))
        .await?;

    // A3: Engine::commit_text_with_hook
    let capture_res = engine
        .commit_text_with_hook(
            &target_file.relative_path,
            &plan.expected_hash,
            &result_bytes,
            "doctask-apply",
            &reason,
            &stage_abs,
            &backup_abs,
            hooks,
        )
        .await?;
    hooks
        .after_capture(&engine.root.join(normalise_relative(&target_file.relative_path)))
        .await?;

    // A4: resolve applied version + event, record evidence + dt.commit.applied
    let resolved = resolve_capture_for_a4(
        engine,
        &plan,
        &capture_res,
        "doctask-apply",
        &reason,
    )
    .await?;
    let resolved = finish_commit_a4(
        &ds,
        caller,
        &task,
        &plan_detail,
        &target_file,
        &resolved,
        &stage_rel,
        &backup_rel,
    )
    .await?;
    cleanup_stage_files(&stage_abs, &backup_abs);
    Ok(resolved)
}

async fn find_plan_approver(ds: &DocStore, plan_id: &str) -> Result<Option<String>> {
    let details = ds.approval_details().await?;
    Ok(details
        .into_iter()
        .rfind(|a| {
            a.record.plan_id == plan_id
                && a.record.kind == crate::doctask_model::ApprovalKind::Plan
                && a.record.decision == crate::doctask_model::ApprovalDecision::Approved
        })
        .map(|a| a.approver))
}

async fn verify_a2(engine: &Engine, target_file: &FileRecord, plan: &PlanRecord) -> Result<Vec<u8>, String> {
    let base_bytes = engine
        .load_version(&plan.expected_version_id, None)
        .await
        .map_err(|e| format!("无法读取期望版本字节: {e:#}"))?;
    if sha256_hex(&base_bytes) != plan.expected_hash {
        return Err("期望版本哈希不符".to_string());
    }
    let result_bytes = splice_bytes(
        &base_bytes,
        &target_file.relative_path,
        &plan.target_section,
        plan.edit_kind,
        &plan.new_text,
    )
    .map_err(|e| format!("重算拼接失败: {e:#}"))?;
    if sha256_hex(&result_bytes) != plan.result_hash {
        return Err("重算结果哈希与方案记录不符".to_string());
    }
    let target_abs = engine
        .verify_commit_target(&target_file.relative_path)
        .map_err(|e| format!("目标路径校验失败: {e:#}"))?;
    let live_hash = digest_path(&target_abs).map_err(|e| format!("读取现存文件失败: {e:#}"))?;
    if live_hash != plan.expected_hash {
        return Err(format!(
            "现存文件摘要 ({live_hash}) 与方案期望 ({}) 不符",
            plan.expected_hash
        ));
    }
    Ok(result_bytes)
}

async fn mark_conflicted(
    ds: &DocStore,
    caller: &Caller,
    task: &TaskRow,
    file_id: &str,
    plan_id: &str,
    expected_hash: &str,
    detail: &str,
) -> Result<()> {
    let writes = vec![RowWrite::UpdateOneWhere {
        table: "doc_task_plans",
        filters: vec![
            ("id", text(plan_id)),
            ("status", text(PlanStatus::Applying.as_str())),
        ],
        values: vec![("status", text(PlanStatus::Conflicted.as_str()))],
    }];
    let event = StepEvent {
        id: new_id(),
        event: NewEvent {
            task_id: task.id.clone(),
            file_id: file_id.to_string(),
            subject_kind: "plan".to_string(),
            subject_id: plan_id.to_string(),
            kind: "dt.commit.conflicted".to_string(),
            from_status: String::new(),
            to_status: String::new(),
            actor: caller.name.clone(),
            actor_kind: ActorKind::Human,
            session: String::new(),
            claimed_session: String::new(),
            payload_json: json!({
                "plan_id": plan_id,
                "expected_hash": expected_hash,
                "reason": detail,
            })
            .to_string(),
        },
    };
    ds.commit_step(None, &writes, &[event]).await?;
    Ok(())
}

struct ResolvedCommitVersion {
    applied_version_id: String,
    ledger_event_id: String,
    capture_actor: String,
    capture_reason: String,
    capture_status: String,
}

async fn resolve_capture_for_a4(
    engine: &Engine,
    plan: &PlanRecord,
    capture: &CaptureResult,
    default_actor: &str,
    default_reason: &str,
) -> Result<ResolvedCommitVersion> {
    if capture.status != "unchanged" {
        if let (Some(vid), Some(eid)) = (&capture.version_id, &capture.event_id) {
            return Ok(ResolvedCommitVersion {
                applied_version_id: vid.clone(),
                ledger_event_id: eid.clone(),
                capture_actor: default_actor.to_string(),
                capture_reason: default_reason.to_string(),
                capture_status: capture.status.clone(),
            });
        }
    }
    let versions = engine.store.versions(&plan.target_file_id).await?;
    let matched = find_newer_matching_version(&versions, plan).ok_or_else(|| {
        doc_err(
            ErrorCode::Internal,
            "未找到匹配结果哈希的账本新版本",
            "运行 doc recover 收敛状态",
        )
    })?;
    let events = engine.store.events(&plan.target_file_id).await?;
    let ledger_event_id = events
        .into_iter()
        .rev()
        .find(|ev| ev.version_id == matched.id)
        .map(|ev| ev.id)
        .ok_or_else(|| {
            doc_err(
                ErrorCode::Internal,
                "账本新版本缺少对应事件",
                "运行 doc recover 收敛状态",
            )
        })?;
    Ok(ResolvedCommitVersion {
        applied_version_id: matched.id.clone(),
        ledger_event_id,
        capture_actor: matched.actor.clone(),
        capture_reason: matched.reason.clone(),
        capture_status: capture.status.clone(),
    })
}

fn find_newer_matching_version<'a>(
    versions: &'a [VersionRecord],
    plan: &PlanRecord,
) -> Option<&'a VersionRecord> {
    let min_number = versions
        .iter()
        .find(|v| v.id == plan.expected_version_id)
        .map(|v| v.number)
        .unwrap_or(0);
    versions
        .iter()
        .filter(|v| v.content_hash == plan.result_hash && v.number > min_number)
        .max_by_key(|v| v.number)
}

#[allow(clippy::too_many_arguments)]
async fn finish_commit_a4(
    ds: &DocStore,
    caller: &Caller,
    task: &TaskRow,
    plan_detail: &PlanDetail,
    target_file: &FileRecord,
    resolved: &ResolvedCommitVersion,
    stage_rel: &str,
    backup_rel: &str,
) -> Result<ApplyResult> {
    let plan = &plan_detail.record;
    let task_handle = handle_of(task.task_no);
    let stamp = now_utc();
    let event_id = new_id();
    let mut writes = vec![
        RowWrite::UpdateOneWhere {
            table: "doc_task_plans",
            filters: vec![
                ("id", text(&plan.id)),
                ("status", text(PlanStatus::Applying.as_str())),
            ],
            values: vec![
                ("status", text(PlanStatus::Applied.as_str())),
                ("applied_at", text(&stamp)),
                ("applied_version_id", text(&resolved.applied_version_id)),
            ],
        },
        RowWrite::Insert {
            table: "doc_task_evidence",
            values: vec![
                ("id", text(&new_id())),
                ("task_id", text(&task.id)),
                ("kind", text(EvidenceKind::Commit.as_str())),
                ("result", text(EvidenceResult::Info.as_str())),
                ("source", text(EvidenceSource::Ledger.as_str())),
                ("ref", text(&resolved.ledger_event_id)),
                ("version_id", text(&resolved.applied_version_id)),
                ("content_hash", text(&plan.result_hash)),
                (
                    "summary",
                    text(&format!(
                        "应用方案 P-{} 到版本 {}",
                        plan.plan_no, resolved.applied_version_id
                    )),
                ),
                ("actor", text("system")),
                ("actor_kind", text(ActorKind::System.as_str())),
                ("session", text("")),
                ("event_id", text(&event_id)),
                ("created_at", text(&stamp)),
            ],
        },
    ];
    if plan.submitted_by_kind == ActorKind::Agent {
        writes.push(RowWrite::Insert {
            table: "doc_task_evidence",
            values: vec![
                ("id", text(&new_id())),
                ("task_id", text(&task.id)),
                ("kind", text(EvidenceKind::AgentChange.as_str())),
                ("result", text(EvidenceResult::Info.as_str())),
                ("source", text(EvidenceSource::Ledger.as_str())),
                ("ref", text(&resolved.ledger_event_id)),
                ("version_id", text(&resolved.applied_version_id)),
                ("content_hash", text(&plan.result_hash)),
                (
                    "summary",
                    text(&format!(
                        "Agent 方案 P-{} ({}) 已由所有者应用",
                        plan.plan_no, plan_detail.submitted_by
                    )),
                ),
                ("actor", text("system")),
                ("actor_kind", text(ActorKind::System.as_str())),
                ("session", text(&plan_detail.session)),
                ("event_id", text(&event_id)),
                ("created_at", text(&stamp)),
            ],
        });
    }
    let event = StepEvent {
        id: event_id,
        event: NewEvent {
            task_id: task.id.clone(),
            file_id: target_file.id.clone(),
            subject_kind: "plan".to_string(),
            subject_id: plan.id.clone(),
            kind: "dt.commit.applied".to_string(),
            from_status: String::new(),
            to_status: String::new(),
            actor: caller.name.clone(),
            actor_kind: ActorKind::Human,
            session: String::new(),
            claimed_session: String::new(),
            payload_json: json!({
                "task": task_handle,
                "plan_id": plan.id,
                "plan_no": plan.plan_no,
                "version_id": resolved.applied_version_id,
                "applied_version_id": resolved.applied_version_id,
                "ledger_event_id": resolved.ledger_event_id,
                "capture_actor": resolved.capture_actor,
                "capture_reason": resolved.capture_reason,
                "stage_path": stage_rel,
                "backup_path": backup_rel,
            })
            .to_string(),
        },
    };
    ds.commit_step(None, &writes, &[event]).await?;
    Ok(ApplyResult {
        task_id: task.id.clone(),
        handle: handle_of(task.task_no),
        plan_id: plan.id.clone(),
        plan_no: plan.plan_no,
        target_file_id: target_file.id.clone(),
        target_path: target_file.relative_path.clone(),
        prev_version_id: plan.expected_version_id.clone(),
        applied_version_id: resolved.applied_version_id.clone(),
        ledger_event_id: resolved.ledger_event_id.clone(),
        capture_actor: resolved.capture_actor.clone(),
        capture_reason: resolved.capture_reason.clone(),
        capture_status: resolved.capture_status.clone(),
    })
}

/// Summary of an interrupted `applying` plan for interactive recovery prompts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoverItem {
    pub handle: String,
    pub plan_id: String,
    pub plan_no: i64,
    pub target_path: String,
    pub state_summary: String,
    pub planned_action: String,
}

/// Resolution produced by `recover_plans` for one `applying` plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoverResolution {
    Aborted,
    Applied(ApplyResult),
    Conflicted(String),
}

/// Outcome record of recovering one interrupted plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoverOutcome {
    pub handle: String,
    pub plan_id: String,
    pub plan_no: i64,
    pub resolution: RecoverResolution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoverAction {
    AbortUnwritten,
    AbortRestoreBackup,
    CompleteA4ExistingVersion,
    CompleteA4WithCapture,
    MarkConflicted,
}

/// Inspects all `applying` plans and classifies the recovery branch for each without mutating state.
pub async fn inspect_applying(engine: &Engine, ds: &DocStore) -> Result<Vec<RecoverItem>> {
    let tasks: HashMap<String, TaskRow> = ds
        .tasks()
        .await?
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect();
    let plan_details = ds.plan_details().await?;
    let events = ds.events().await?;
    let mut out = Vec::new();
    for detail in plan_details
        .into_iter()
        .filter(|p| p.record.status == PlanStatus::Applying)
    {
        let plan = &detail.record;
        let handle = tasks
            .get(&plan.task_id)
            .map(|t| handle_of(t.task_no))
            .unwrap_or_else(|| plan.task_id.clone());
        let file = engine.store.file_by_id(&plan.target_file_id).await?;
        let target_path = file
            .as_ref()
            .map(|f| f.relative_path.clone())
            .unwrap_or_default();
        let (action, desc) = classify_applying(engine, &events, file.as_ref(), plan).await?;
        let planned_action = match action {
            RecoverAction::AbortUnwritten => "回退为已批准并清理暂存",
            RecoverAction::AbortRestoreBackup => "放回备份（如有需要补捕获）并回退为已批准",
            RecoverAction::CompleteA4ExistingVersion => "完成提交收尾（不重复捕获）",
            RecoverAction::CompleteA4WithCapture => "补捕获并完成提交收尾",
            RecoverAction::MarkConflicted => "保留现场并将方案标为冲突",
        };
        out.push(RecoverItem {
            handle,
            plan_id: plan.id.clone(),
            plan_no: plan.plan_no,
            target_path,
            state_summary: desc,
            planned_action: planned_action.to_string(),
        });
    }
    Ok(out)
}

async fn classify_applying(
    engine: &Engine,
    events: &[crate::doctask_model::EventRecord],
    file: Option<&FileRecord>,
    plan: &PlanRecord,
) -> Result<(RecoverAction, String)> {
    let (default_stage, default_backup) = stage_rel_paths(&plan.id);
    let (_stage_rel, backup_rel) = find_started_paths(events, &plan.id)
        .unwrap_or((default_stage, default_backup));
    let backup_abs = resolve_rel_path(&engine.root, &backup_rel);
    let Some(file) = file else {
        return Ok((RecoverAction::MarkConflicted, "目标文件记录缺失".to_string()));
    };
    let target_abs = engine.root.join(normalise_relative(&file.relative_path));
    let target_exists = fs::symlink_metadata(&target_abs).is_ok();
    if target_exists {
        if let Ok(verified) = engine.verify_commit_target(&file.relative_path) {
            if let Ok(live_hash) = digest_path(&verified) {
                if live_hash == plan.expected_hash {
                    return Ok((
                        RecoverAction::AbortUnwritten,
                        "现存文件仍为期望版本".to_string(),
                    ));
                }
                if live_hash == plan.result_hash {
                    let versions = engine.store.versions(&plan.target_file_id).await?;
                    if find_newer_matching_version(&versions, plan).is_some() {
                        return Ok((
                            RecoverAction::CompleteA4ExistingVersion,
                            "现存文件已为结果版本且账本已有新版本".to_string(),
                        ));
                    }
                    return Ok((
                        RecoverAction::CompleteA4WithCapture,
                        "现存文件已为结果版本但账本未完成捕获".to_string(),
                    ));
                }
                return Ok((
                    RecoverAction::MarkConflicted,
                    "现存文件与期望及结果哈希均不符".to_string(),
                ));
            }
        }
        return Ok((
            RecoverAction::MarkConflicted,
            "现存文件不可读取或存在不安全路径分量".to_string(),
        ));
    }

    if backup_abs.is_file()
        && digest_path(&backup_abs)
            .map(|h| h == plan.expected_hash)
            .unwrap_or(false)
    {
        return Ok((
            RecoverAction::AbortRestoreBackup,
            "目标缺失，备份完整且摘要匹配期望版本".to_string(),
        ));
    }
    Ok((
        RecoverAction::MarkConflicted,
        "目标缺失且无可用备份".to_string(),
    ))
}

fn find_started_paths(
    events: &[crate::doctask_model::EventRecord],
    plan_id: &str,
) -> Option<(String, String)> {
    events
        .iter()
        .rev()
        .find(|e| e.kind == "dt.commit.started" && e.subject_id == plan_id)
        .and_then(|e| {
            let v: serde_json::Value = serde_json::from_str(&e.payload_json).ok()?;
            let s = v.get("stage_path")?.as_str()?.to_string();
            let b = v.get("backup_path")?.as_str()?.to_string();
            Some((s, b))
        })
}

fn resolve_rel_path(root: &Path, rel: &str) -> PathBuf {
    normalise_relative(rel)
        .split('/')
        .fold(root.to_path_buf(), |p, s| p.join(s))
}

/// Converges every `applying` plan in the store (`doc recover`, design section 8.4). Human only.
pub async fn recover_plans(engine: &Engine, caller: &Caller) -> Result<Vec<RecoverOutcome>> {
    if caller.principal != Principal::Human {
        return Err(doc_err(
            ErrorCode::HumanOnly,
            "恢复中断的应用是人工专属操作",
            "请所有者在 LADON 控制台执行 doc recover",
        ));
    }
    let ds = DocStore::new(engine.store.clone());
    let tasks: HashMap<String, TaskRow> = ds
        .tasks()
        .await?
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect();
    let plan_details = ds.plan_details().await?;
    let events = ds.events().await?;
    let mut outcomes = Vec::new();

    for detail in plan_details
        .into_iter()
        .filter(|p| p.record.status == PlanStatus::Applying)
    {
        let plan = &detail.record;
        let task = tasks.get(&plan.task_id).ok_or_else(|| {
            doc_err(ErrorCode::Integrity, "方案对应的任务缺失", "运行 doc verify")
        })?;
        let task_handle = handle_of(task.task_no);
        let file_opt = engine.store.file_by_id(&plan.target_file_id).await?;
        let (default_stage, default_backup) = stage_rel_paths(&plan.id);
        let (stage_rel, backup_rel) = find_started_paths(&events, &plan.id)
            .unwrap_or((default_stage, default_backup));
        let stage_abs = resolve_rel_path(&engine.root, &stage_rel);
        let backup_abs = resolve_rel_path(&engine.root, &backup_rel);

        let (action, desc) = classify_applying(engine, &events, file_opt.as_ref(), plan).await?;
        let resolution = match action {
            RecoverAction::AbortUnwritten => {
                abort_applying_plan(&ds, caller, task, plan, &stage_rel, &backup_rel, false)
                    .await?;
                cleanup_stage_files(&stage_abs, &backup_abs);
                RecoverResolution::Aborted
            }
            RecoverAction::AbortRestoreBackup => {
                let target_file = file_opt.as_ref().expect("file checked in classify");
                let target_abs = engine.root.join(normalise_relative(&target_file.relative_path));
                if let Some(parent) = target_abs.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                place_file_without_replacing(&backup_abs, &target_abs)?;
                if engine
                    .store
                    .file_by_id(&target_file.id)
                    .await?
                    .is_some_and(|f| f.deleted)
                {
                    let reason = format!("[{task_handle}] 恢复中断回退 P-{}", plan.plan_no);
                    engine
                        .capture(&target_abs, "doctask-recover", &reason)
                        .await?;
                }
                abort_applying_plan(&ds, caller, task, plan, &stage_rel, &backup_rel, true).await?;
                cleanup_stage_files(&stage_abs, &backup_abs);
                RecoverResolution::Aborted
            }
            RecoverAction::CompleteA4ExistingVersion => {
                let target_file = file_opt.as_ref().expect("file checked in classify");
                let versions = engine.store.versions(&plan.target_file_id).await?;
                let matched = find_newer_matching_version(&versions, plan).ok_or_else(|| {
                    doc_err(ErrorCode::Integrity, "预期的新版本已消失", "重试恢复")
                })?;
                let ledger_ev = engine
                    .store
                    .events(&plan.target_file_id)
                    .await?
                    .into_iter()
                    .rev()
                    .find(|ev| ev.version_id == matched.id)
                    .ok_or_else(|| {
                        doc_err(ErrorCode::Integrity, "账本版本缺少对应事件", "运行 verify")
                    })?;
                let resolved = ResolvedCommitVersion {
                    applied_version_id: matched.id.clone(),
                    ledger_event_id: ledger_ev.id,
                    capture_actor: matched.actor.clone(),
                    capture_reason: matched.reason.clone(),
                    capture_status: "unchanged".to_string(),
                };
                let applied = finish_commit_a4(
                    &ds,
                    caller,
                    task,
                    &detail,
                    target_file,
                    &resolved,
                    &stage_rel,
                    &backup_rel,
                )
                .await?;
                cleanup_stage_files(&stage_abs, &backup_abs);
                RecoverResolution::Applied(applied)
            }
            RecoverAction::CompleteA4WithCapture => {
                let target_file = file_opt.as_ref().expect("file checked in classify");
                let target_abs = engine.verify_commit_target(&target_file.relative_path)?;
                let approver = find_plan_approver(&ds, &plan.id)
                    .await?
                    .unwrap_or_else(|| caller.name.clone());
                let reason = format_ledger_reason(&task_handle, plan.plan_no, &approver, &plan.summary);
                let cap = engine
                    .capture(&target_abs, "doctask-apply", &reason)
                    .await?;
                let resolved =
                    resolve_capture_for_a4(engine, plan, &cap, "doctask-apply", &reason).await?;
                let applied = finish_commit_a4(
                    &ds,
                    caller,
                    task,
                    &detail,
                    target_file,
                    &resolved,
                    &stage_rel,
                    &backup_rel,
                )
                .await?;
                cleanup_stage_files(&stage_abs, &backup_abs);
                RecoverResolution::Applied(applied)
            }
            RecoverAction::MarkConflicted => {
                mark_conflicted(
                    &ds,
                    caller,
                    task,
                    &plan.target_file_id,
                    &plan.id,
                    &plan.expected_hash,
                    &desc,
                )
                .await?;
                RecoverResolution::Conflicted(desc)
            }
        };
        outcomes.push(RecoverOutcome {
            handle: task_handle,
            plan_id: plan.id.clone(),
            plan_no: plan.plan_no,
            resolution,
        });
    }
    Ok(outcomes)
}

async fn abort_applying_plan(
    ds: &DocStore,
    caller: &Caller,
    task: &TaskRow,
    plan: &PlanRecord,
    stage_rel: &str,
    backup_rel: &str,
    restored_from_backup: bool,
) -> Result<()> {
    let writes = vec![RowWrite::UpdateOneWhere {
        table: "doc_task_plans",
        filters: vec![
            ("id", text(&plan.id)),
            ("status", text(PlanStatus::Applying.as_str())),
        ],
        values: vec![("status", text(PlanStatus::Approved.as_str()))],
    }];
    let event = StepEvent {
        id: new_id(),
        event: NewEvent {
            task_id: task.id.clone(),
            file_id: plan.target_file_id.clone(),
            subject_kind: "plan".to_string(),
            subject_id: plan.id.clone(),
            kind: "dt.commit.aborted".to_string(),
            from_status: String::new(),
            to_status: String::new(),
            actor: caller.name.clone(),
            actor_kind: ActorKind::Human,
            session: String::new(),
            claimed_session: String::new(),
            payload_json: json!({
                "plan_id": plan.id,
                "stage_path": stage_rel,
                "backup_path": backup_rel,
                "restored_from_backup": restored_from_backup,
            })
            .to_string(),
        },
    };
    ds.commit_step(None, &writes, &[event]).await?;
    Ok(())
}

/// Validates and checks that an external text argument has valid bounded text (utility re-export).
pub fn validate_comment_opt(comment: Option<&str>) -> Result<()> {
    if let Some(c) = comment {
        validate_text("comment", c, 0, MAX_REASON_CHARS)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctask_model::EditKind;

    #[test]
    fn tc960_byte_splice_and_patch_preserve_endings() {
        // 1) Mixed LF / CRLF, BOM, and missing trailing newline outside the edited clause.
        let orig = b"\xEF\xBB\xBF# Title\r\nkeep line 1\r\n# Sec\r\nold body\r\n# Tail\nkeep lf no eol";
        let spliced = splice_bytes(
            orig,
            "a.md",
            "key:H1:Sec#1",
            EditKind::ReplaceSection,
            "# Sec\nnew line 1\nnew line 2",
        )
        .unwrap();
        // Tail has no trailing EOL and uses LF, while prefix keeps BOM + CRLF because CRLF > LF.
        assert!(spliced.starts_with(b"\xEF\xBB\xBF# Title\r\nkeep line 1\r\n"));
        assert!(spliced.ends_with(b"# Tail\nkeep lf no eol"));
        let s = String::from_utf8_lossy(&spliced);
        assert!(s.contains("# Sec\r\nnew line 1\r\nnew line 2\r\n# Tail"));

        let (patch, _lines, add, rem) = compute_unified_diff(orig, &spliced, "a.md").unwrap();
        assert_eq!((add, rem), (2, 1));
        let applied = apply_unified_patch(orig, &patch).unwrap();
        assert_eq!(applied, spliced);

        // 2) insert_after_section on file without trailing newline inserts one dominant newline before new text.
        let no_eol = b"# A\nfirst";
        let inserted = splice_bytes(
            no_eol,
            "a.md",
            "key:H1:A#1",
            EditKind::InsertAfterSection,
            "# B\nsecond",
        )
        .unwrap();
        assert_eq!(inserted, b"# A\nfirst\n# B\nsecond");
        let (patch2, _, _, _) = compute_unified_diff(no_eol, &inserted, "a.md").unwrap();
        assert_eq!(apply_unified_patch(no_eol, &patch2).unwrap(), inserted);
    }

    fn tc961_forbidden_paths_and_ledger_reason_format() {
        assert_eq!(
            check_target_relative_path(".ladon/meta.turso")
                .unwrap_err()
                .code,
            ErrorCode::InvalidArg
        );
        assert_eq!(
            check_target_relative_path(".git/config").unwrap_err().code,
            ErrorCode::InvalidArg
        );
        assert_eq!(
            check_target_relative_path("sub/../a.md").unwrap_err().code,
            ErrorCode::InvalidArg
        );
        let long_summary = "字".repeat(150);
        let reason = format_ledger_reason("T-12", 1, "alice", &long_summary);
        assert!(reason.starts_with("[T-12] 方案1 批准人 alice: "));
        let tail = reason.split(": ").nth(1).unwrap();
        assert_eq!(tail.chars().count(), LEDGER_SUMMARY_LIMIT_CHARS);
    }

    /// `check_target_relative_path` rejects empty, absolute, traversal, and internal paths.
    #[test]
    fn tc962_check_target_relative_path_exhaustive() {
        // Empty
        let e1 = check_target_relative_path("").unwrap_err();
        assert_eq!(e1.code, ErrorCode::InvalidArg);
        // Absolute Unix
        let e2 = check_target_relative_path("/abs/path").unwrap_err();
        assert_eq!(e2.code, ErrorCode::InvalidArg);
        // Absolute Windows
        let e3 = check_target_relative_path(r"C:\abs\path").unwrap_err();
        assert_eq!(e3.code, ErrorCode::InvalidArg);
        // Traversal with ..
        let e4 = check_target_relative_path("dir/../file").unwrap_err();
        assert_eq!(e4.code, ErrorCode::InvalidArg);
        // Drive letter
        let e5 = check_target_relative_path("C:file").unwrap_err();
        assert_eq!(e5.code, ErrorCode::InvalidArg);
        // .ladon (case insensitive)
        let e6 = check_target_relative_path(".LADON/file").unwrap_err();
        assert_eq!(e6.code, ErrorCode::InvalidArg);
        let e7 = check_target_relative_path("path/.LaDoN/file").unwrap_err();
        assert_eq!(e7.code, ErrorCode::InvalidArg);
        // .git (case insensitive)
        let e8 = check_target_relative_path(".GIT/file").unwrap_err();
        assert_eq!(e8.code, ErrorCode::InvalidArg);
        let e9 = check_target_relative_path("path/.Git/file").unwrap_err();
        assert_eq!(e9.code, ErrorCode::InvalidArg);
        // Valid paths
        assert!(check_target_relative_path("doc.md").is_ok());
        assert!(check_target_relative_path("dir/sub/file.txt").is_ok());
        // Paths with . and // that normalize to non-empty
        assert!(check_target_relative_path("dir/./file.md").is_ok());
        assert!(check_target_relative_path("dir//file.md").is_ok());
    }

    /// `splice_bytes` rejects AnalysisOnly kind.
    #[test]
    fn tc963_splice_bytes_rejects_analysis_only() {
        let binding = splice_bytes(b"test", "a.md", "ROOT", EditKind::AnalysisOnly, "new")
            .unwrap_err();
        let err = binding.downcast_ref::<DocError>().unwrap();
        assert_eq!(err.code, ErrorCode::InvalidArg);
    }

    /// `compute_unified_diff` rejects non-UTF-8 bytes.
    #[test]
    fn tc964_compute_unified_diff_rejects_non_utf8() {
        let invalid = vec![0xFF, 0xFE, 0xFD];
        let binding = compute_unified_diff(&invalid, b"new", "a.md").unwrap_err();
        let err = binding.downcast_ref::<DocError>().unwrap();
        assert_eq!(err.code, ErrorCode::UnsupportedFile);
    }

    /// `apply_unified_patch` handles empty patch (no-op).
    #[test]
    fn tc965_apply_unified_patch_empty_is_noop() {
        let base = b"hello\nworld";
        let result = apply_unified_patch(base, "").unwrap();
        assert_eq!(result, base);
        let result2 = apply_unified_patch(base, "   ").unwrap();
        assert_eq!(result2, base);
    }

    /// `split_lines_keep_ending` preserves exact line endings and handles no-trailing-newline.
    #[test]
    /// `split_lines_keep_ending` preserves exact line endings and handles no-trailing-newline.
    #[test]
    /// `split_lines_keep_ending` preserves exact line endings and handles no-trailing-newline.
    #[test]
    /// `split_lines_keep_ending` preserves exact line endings and handles no-trailing-newline.
    #[test]
    fn tc966_split_lines_keep_ending_preserves_endings() {
        // \r\n is kept as single line ending
        let s1 = "line1\nline2\r\nline3";
        let lines1 = split_lines_keep_ending(s1);
        assert_eq!(lines1, vec!["line1\n", "line2\r\n", "line3"]);

        let s2 = "single line no eol";
        let lines2 = split_lines_keep_ending(s2);
        assert_eq!(lines2, vec!["single line no eol"]);

        let s3 = "";
        let lines3 = split_lines_keep_ending(s3);
        assert_eq!(lines3, Vec::<String>::new());

        let s4 = "line1\r\nline2\n";
        let lines4 = split_lines_keep_ending(s4);
        assert_eq!(lines4, vec!["line1\r\n", "line2\n"]);
    }

    /// `parse_hunk_header` parses both @@ -l,s +l,s @@ and @@ -l +l @@ formats.
    #[test]
    fn tc967_parse_hunk_header_various_formats() {
        // Standard format: @@ -1,3 +1,4 @@
        let (start, count) = parse_hunk_header("@@ -1,3 +1,4 @@").unwrap();
        assert_eq!((start, count), (1, 3));

        // Short format: @@ -5 +5 @@
        let (start2, count2) = parse_hunk_header("@@ -5 +5 @@").unwrap();
        assert_eq!((start2, count2), (5, 1));

        // With context after @@
        let (start3, count3) = parse_hunk_header("@@ -10,2 +10,3 @@ context").unwrap();
        assert_eq!((start3, count3), (10, 2));

        // Invalid headers
        assert!(parse_hunk_header("not a header").is_err());
        assert!(parse_hunk_header("@@ invalid @@").is_err());
        assert!(parse_hunk_header("@@ -abc +def @@").is_err());
    }

    /// `format_ledger_reason` truncates summary to LEDGER_SUMMARY_LIMIT_CHARS.
    #[test]
    fn tc968_format_ledger_reason_truncates() {
        let short = "short";
        let r1 = format_ledger_reason("T-1", 5, "bob", short);
        assert_eq!(r1, "[T-1] 方案5 批准人 bob: short");

        let exact = "x".repeat(LEDGER_SUMMARY_LIMIT_CHARS);
        let r2 = format_ledger_reason("T-2", 1, "alice", &exact);
        let tail2 = r2.split(": ").nth(1).unwrap();
        assert_eq!(tail2.chars().count(), LEDGER_SUMMARY_LIMIT_CHARS);

        let long = "y".repeat(LEDGER_SUMMARY_LIMIT_CHARS + 50);
        let r3 = format_ledger_reason("T-3", 2, "charlie", &long);
        let tail3 = r3.split(": ").nth(1).unwrap();
        assert_eq!(tail3.chars().count(), LEDGER_SUMMARY_LIMIT_CHARS);
        assert_eq!(tail3, "y".repeat(LEDGER_SUMMARY_LIMIT_CHARS));
    }

    /// `stage_rel_paths` returns predictable relative paths for a plan id.
    #[test]
    fn tc969_stage_rel_paths_format() {
        let (stage, backup) = stage_rel_paths("plan-abc123");
        assert_eq!(stage, ".ladon/stage/plan-abc123.stage");
        assert_eq!(backup, ".ladon/stage/plan-abc123.backup");
    }

    /// `ext_of` extracts extension correctly.
    #[test]
    fn tc970_ext_of_various_paths() {
        assert_eq!(ext_of("file.md"), "md");
        assert_eq!(ext_of("FILE.MD"), "MD"); // case preserved
        assert_eq!(ext_of("path/to/file.txt"), "txt");
        assert_eq!(ext_of("archive.tar.gz"), "gz");
        assert_eq!(ext_of("noext"), "");
        assert_eq!(ext_of(".hidden"), "");
        assert_eq!(ext_of(""), "");
    }

    /// `handle_of` formats task numbers as T-N.
    #[test]
    fn tc971_handle_of_formats_task_number() {
        assert_eq!(handle_of(1), "T-1");
        assert_eq!(handle_of(0), "T-0");
        assert_eq!(handle_of(999), "T-999");
    }

    /// `new_id` generates valid UUIDs.
    #[test]
    fn tc972_new_id_generates_uuid() {
        let id1 = new_id();
        let id2 = new_id();
        assert_ne!(id1, id2);
        assert!(Uuid::parse_str(&id1).is_ok());
    }

    /// `now_utc` returns RFC3339 timestamp.
    #[test]
    fn tc973_now_utc_returns_rfc3339() {
        let ts = now_utc();
        assert!(chrono::DateTime::parse_from_rfc3339(&ts).is_ok());
    }

    /// `text` creates Value::Text.
    #[test]
    fn tc974_text_creates_value_text() {
        let v = text("hello");
        assert_eq!(v, Value::Text("hello".into()));
    }

    /// `doc_err` and `doc_err_detail` create errors with correct codes.
    #[test]
    fn tc975_doc_err_creates_error() {
        let err = doc_err(ErrorCode::NotFound, "msg", "hint");
        let doc_err = err.downcast_ref::<DocError>().unwrap();
        assert_eq!(doc_err.code, ErrorCode::NotFound);
        assert_eq!(doc_err.message_zh, "msg");
        assert_eq!(doc_err.hint_zh, "hint");

        let err2 = doc_err_detail(ErrorCode::Integrity, "msg", "hint", "detail");
        let doc_err2 = err2.downcast_ref::<DocError>().unwrap();
        assert_eq!(doc_err2.code, ErrorCode::Integrity);
        assert_eq!(doc_err2.detail, "detail");
    }

    /// `validate_comment_opt` accepts None, Some non-empty, and empty string (min=0).
    #[test]
    fn tc976_validate_comment_opt() {
        assert!(validate_comment_opt(None).is_ok());
        assert!(validate_comment_opt(Some("valid comment")).is_ok());
        assert!(validate_comment_opt(Some("  ")).is_ok()); // whitespace is ok
        // Empty string is valid because min_chars=0
        assert!(validate_comment_opt(Some("")).is_ok());
    }

    /// `split_diff_lines` splits unified diff into lines, drops trailing empty line.
    #[test]
    fn tc977_split_diff_lines() {
        let patch = "@@ -1,3 +1,4 @@\n line1\n-line2\n+new line2\n line3\n";
        let lines = split_diff_lines(patch);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "@@ -1,3 +1,4 @@");
        assert_eq!(lines[1], " line1");
        assert_eq!(lines[2], "-line2");
        assert_eq!(lines[3], "+new line2");
        assert_eq!(lines[4], " line3");

        // Empty patch
        let empty = split_diff_lines("");
        assert!(empty.is_empty());

        // Patch without trailing newline
        let no_nl = "@@ -1 +1 @@\n-only";
        let lines2 = split_diff_lines(no_nl);
        assert_eq!(lines2.len(), 2);
        assert_eq!(lines2[0], "@@ -1 +1 @@" );
        assert_eq!(lines2[1], "-only");
    }

    /// `is_anchor_settled` returns true only for settled anchor states with baseline.
    #[test]
    fn tc978_is_anchor_settled() {
        use crate::doctask_store::TaskRow;

        let make_task = |anchor_state: Option<&str>, baseline_id: Option<&str>| TaskRow {
            id: "T-1".into(),
            task_no: 1,
            file_id: "f1".into(),
            anchor_id: "H1:Test#1".into(),
            anchor_section: "Test".into(),
            base_version_id: "v1".into(),
            title: "t".into(),
            description: "d".into(),
            status: "open".into(),
            owner: "human".into(),
            priority: 1,
            proposal_state: "".into(),
            visibility: "".into(),
            source_kind: "".into(),
            created_by: "human".into(),
            created_by_kind: "Human".into(),
            session: "s1".into(),
            created_at: "2024-01-01T00:00:00Z".into(),
            updated_at: "2024-01-01T00:00:00Z".into(),
            closed_at: None,
            anchor_state: anchor_state.map(|s| s.into()),
            clause_number: None,
            baseline_id: baseline_id.map(|s| s.into()),
        };

        // No baseline -> not settled
        assert!(!is_anchor_settled(&make_task(Some("valid"), None), None));
        // Baseline but anchor_state missing -> Orphaned -> not settled
        assert!(!is_anchor_settled(&make_task(None, Some("B-1")), None));
        // Baseline + Valid -> settled
        assert!(is_anchor_settled(&make_task(Some("valid"), Some("B-1")), None));
        // Baseline + NeedsReview, not reviewed -> not settled
        assert!(!is_anchor_settled(&make_task(Some("needs_review"), Some("B-1")), None));
        // Baseline + NeedsReview, reviewed -> settled
        let review = crate::doctask_store::AnchorReview {
            id: "H1:Test#1".into(),
            state: "needs_review".into(),
            baseline_id: "B-1".into(),
            current_version_id: "v2".into(),
            reviewed_version_id: "v2".into(), // reviewed = true
        };
        assert!(is_anchor_settled(&make_task(Some("needs_review"), Some("B-1")), Some(&review)));
        // Baseline + Relocated, not reviewed -> not settled
        assert!(!is_anchor_settled(&make_task(Some("relocated"), Some("B-1")), None));
        // Baseline + Relocated, reviewed -> settled
        let review2 = crate::doctask_store::AnchorReview {
            id: "H1:Test#1".into(),
            state: "relocated".into(),
            baseline_id: "B-1".into(),
            current_version_id: "v2".into(),
            reviewed_version_id: "v2".into(),
        };
        assert!(is_anchor_settled(&make_task(Some("relocated"), Some("B-1")), Some(&review2)));
        // Unknown without review -> not settled
        assert!(!is_anchor_settled(&make_task(Some("unknown"), Some("B-1")), None));
        // Unknown with review -> settled
        let review3 = crate::doctask_store::AnchorReview {
            id: "H1:Test#1".into(),
            state: "unknown".into(),
            baseline_id: "B-1".into(),
            current_version_id: "v2".into(),
            reviewed_version_id: "v2".into(),
        };
        assert!(is_anchor_settled(&make_task(Some("unknown"), Some("B-1")), Some(&review3)));
        // Other states (Orphaned, Ambiguous, FileMissing, Unchecked) -> not settled even with baseline
        assert!(!is_anchor_settled(&make_task(Some("orphaned"), Some("B-1")), None));
        assert!(!is_anchor_settled(&make_task(Some("ambiguous"), Some("B-1")), None));
        assert!(!is_anchor_settled(&make_task(Some("file_missing"), Some("B-1")), None));
        assert!(!is_anchor_settled(&make_task(Some("unchecked"), Some("B-1")), None));
    }

    /// `find_human_task` finds task by handle in a slice.
    #[test]
    fn tc979_find_human_task() {
        use crate::doctask_store::TaskRow;

        let tasks = vec![
            TaskRow {
                id: "T-1".into(),
                task_no: 1,
                file_id: "f1".into(),
                anchor_id: "H1:A#1".into(),
                anchor_section: "A".into(),
                base_version_id: "v1".into(),
                title: "Task 1".into(),
                description: "d".into(),
                status: "open".into(),
                owner: "human".into(),
                priority: 1,
                proposal_state: "".into(),
                visibility: "".into(),
                source_kind: "".into(),
                created_by: "human".into(),
                created_by_kind: "Human".into(),
                session: "s1".into(),
                created_at: "2024-01-01T00:00:00Z".into(),
                updated_at: "2024-01-01T00:00:00Z".into(),
                closed_at: None,
                anchor_state: None,
                clause_number: None,
                baseline_id: None,
            },
            TaskRow {
                id: "T-2".into(),
                task_no: 2,
                file_id: "f1".into(),
                anchor_id: "H1:B#1".into(),
                anchor_section: "B".into(),
                base_version_id: "v1".into(),
                title: "Task 2".into(),
                description: "d".into(),
                status: "working".into(),
                owner: "human".into(),
                priority: 2,
                proposal_state: "".into(),
                visibility: "".into(),
                source_kind: "".into(),
                created_by: "human".into(),
                created_by_kind: "Human".into(),
                session: "s1".into(),
                created_at: "2024-01-01T00:00:00Z".into(),
                updated_at: "2024-01-01T00:00:00Z".into(),
                closed_at: None,
                anchor_state: None,
                clause_number: None,
                baseline_id: None,
            },
        ];

        let found = find_human_task(&tasks, "T-1").unwrap();
        assert_eq!(found.id, "T-1");

        let found2 = find_human_task(&tasks, "T-2").unwrap();
        assert_eq!(found2.id, "T-2");

        assert!(find_human_task(&tasks, "T-99").is_err());
    }

    /// `find_newer_matching_version` selects correct version.
    #[test]
    fn tc980_find_newer_matching_version() {
        use crate::model::VersionRecord;
        use crate::doctask_model::{PlanRecord, PlanStatus, Risk, EditKind, ActorKind};

        let versions = vec![
            VersionRecord {
                id: "v1".into(),
                file_id: "f1".into(),
                number: 1,
                content_hash: "h1".into(),
                byte_size: 10,
                sensitive: false,
                changed_sections: vec![],
                actor: "human".into(),
                reason: "".into(),
                created_at: "2024-01-01T00:00:00Z".into(),
            },
            VersionRecord {
                id: "v2".into(),
                file_id: "f1".into(),
                number: 2,
                content_hash: "h2".into(),
                byte_size: 20,
                sensitive: false,
                changed_sections: vec![],
                actor: "human".into(),
                reason: "".into(),
                created_at: "2024-01-02T00:00:00Z".into(),
            },
            VersionRecord {
                id: "v3".into(),
                file_id: "f1".into(),
                number: 3,
                content_hash: "h3".into(),
                byte_size: 30,
                sensitive: false,
                changed_sections: vec![],
                actor: "human".into(),
                reason: "".into(),
                created_at: "2024-01-03T00:00:00Z".into(),
            },
        ];

        let plan = PlanRecord {
            id: "p1".into(),
            task_id: "T-1".into(),
            plan_no: 1,
            summary: "s".into(),
            rationale: "r".into(),
            impact: "i".into(),
            risk: Risk::Low,
            options: vec![],
            chosen_option: "".into(),
            edit_kind: EditKind::ReplaceSection,
            target_file_id: "f1".into(),
            target_section: "ROOT".into(),
            new_text: "".into(),
            expected_version_id: "v1".into(),
            expected_hash: "h1".into(),
            result_hash: "h2".into(), // expect h2
            plan_hash: "".into(),
            status: PlanStatus::Submitted,
            submitted_by_kind: ActorKind::Human,
            created_at: "2024-01-01T00:00:00Z".into(),
        };

        // Should find v2 (matches result_hash, newer than expected_version_id)
        let found = find_newer_matching_version(&versions, &plan).unwrap();
        assert_eq!(found.id, "v2");

        // Change result_hash to h3
        let mut plan2 = plan.clone();
        plan2.result_hash = "h3".into();
        let found = find_newer_matching_version(&versions, &plan2).unwrap();
        assert_eq!(found.id, "v3");

        // No match
        let mut plan3 = plan.clone();
        plan3.result_hash = "h999".into();
        assert!(find_newer_matching_version(&versions, &plan3).is_none());

        // Empty versions
        assert!(find_newer_matching_version(&[], &plan).is_none());
    }

    /// `resolve_rel_path` resolves relative paths under root (does not normalize ..).
    #[test]
    fn tc981_resolve_rel_path() {
        use std::path::Path;

        let root = Path::new(r"C:\workspace");
        let p1 = resolve_rel_path(root, "doc.md");
        assert_eq!(p1, root.join("doc.md"));

        let p2 = resolve_rel_path(root, "dir/sub/file.txt");
        assert_eq!(p2, root.join("dir").join("sub").join("file.txt"));

        // Path with . is normalized
        let p3 = resolve_rel_path(root, "dir/./file.md");
        assert_eq!(p3, root.join("dir").join("file.md"));

        // Path with .. is NOT normalized (preserved as-is)
        let p4 = resolve_rel_path(root, "dir/../file.md");
        assert_eq!(p4, root.join("dir").join("..").join("file.md"));
    }

    /// `stage_abs_paths` creates absolute stage and backup paths.
    #[test]
    fn tc982_stage_abs_paths() {
        use std::path::Path;

        let root = Path::new(r"C:\workspace");
        let (stage, backup) = stage_abs_paths(root, "plan-abc123");
        assert_eq!(stage, root.join(".ladon").join("stage").join("plan-abc123.stage"));
        assert_eq!(backup, root.join(".ladon").join("stage").join("plan-abc123.backup"));
    }

    /// `cleanup_stage_files` removes stage and backup files.
    #[test]
    fn tc983_cleanup_stage_files() {
        use tempfile::tempdir;
        use std::fs;

        let dir = tempdir().unwrap();
        let stage_path = dir.path().join("test.stage");
        let backup_path = dir.path().join("test.backup");

        fs::write(&stage_path, "stage content").unwrap();
        fs::write(&backup_path, "backup content").unwrap();
        assert!(stage_path.exists());
        assert!(backup_path.exists());

        cleanup_stage_files(&stage_path, &backup_path);
        assert!(!stage_path.exists());
        assert!(!backup_path.exists());

        // Calling again should not panic
        cleanup_stage_files(&stage_path, &backup_path);
    }
}
