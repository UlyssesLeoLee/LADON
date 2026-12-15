//! Integration tests for WP14 (IT-058, IT-059, TC-960..TC-969):
//! edit plan preparation, diff preview, safe apply (A1-A4), concurrent capture, Windows junction
//! refusal, interruption injection + `doc recover` 5 branches, and rollback chain.

use anyhow::Result;
use async_trait::async_trait;
use ladon_explorer::doctask_cli::{run_doc, DocIo};
use ladon_explorer::doctask_flow::{DocFlow, EditSpec, PlanSpec};
use ladon_explorer::doctask_mcp::DocToolHost;
use ladon_explorer::doctask_model::{
    sha256_hex, DocError, ErrorCode, EvidenceKind, PlanStatus, SourceKind, TaskState,
};
use ladon_explorer::doctask_plan::{
    apply_plan, apply_plan_with_hook, apply_unified_patch, build_approval_screen,
    preview_plan_diff, recover_plans, ApplyHooks, DocEditSupport, RecoverResolution,
};
use ladon_explorer::doctask_render::{render_approval, Lang, Mode};
use ladon_explorer::doctask_service::{Caller, DocTaskService, Shown, TaskSpec};
use ladon_explorer::doctask_store::DocStore;
use ladon_explorer::engine::{CommitHooks, Engine, SimulatedCommitCrash};
use ladon_explorer::mcp::ToolHost;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

struct TestIo {
    stdin: bool,
    stdout: bool,
    answers: VecDeque<String>,
    stdout_text: String,
    stderr_text: String,
}

impl TestIo {
    fn console(answers: &[&str]) -> Self {
        Self {
            stdin: true,
            stdout: true,
            answers: answers.iter().map(|s| s.to_string()).collect(),
            stdout_text: String::new(),
            stderr_text: String::new(),
        }
    }

    fn piped() -> Self {
        Self {
            stdin: false,
            stdout: false,
            answers: VecDeque::new(),
            stdout_text: String::new(),
            stderr_text: String::new(),
        }
    }
}

impl DocIo for TestIo {
    fn stdin_is_console(&self) -> bool {
        self.stdin
    }

    fn stdout_is_console(&self) -> bool {
        self.stdout
    }

    fn read_line(&mut self) -> Option<String> {
        self.answers.pop_front()
    }

    fn out(&mut self, text: &str) {
        self.stdout_text.push_str(text);
    }

    fn err(&mut self, text: &str) {
        self.stderr_text.push_str(text);
    }

    fn wait_refresh(&mut self) -> bool {
        false
    }
}

async fn run_cli(engine: &Engine, args: &[&str], io: &mut TestIo) -> i32 {
    let mut full = vec!["ladon", "doc"];
    full.extend_from_slice(args);
    let parsed = <ladon_explorer::entry::Cli as clap::Parser>::try_parse_from(full).unwrap();
    let ladon_explorer::entry::Command::Doc(doc_args) = parsed.cmd else {
        panic!("expected doc command");
    };
    run_doc(engine, &doc_args, io).await.expect("run_doc")
}

fn owner() -> Caller {
    Caller::human("alice", SourceKind::Cli)
}

async fn setup_workspace() -> (TempDir, Engine, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join(".LADONignore"), "").unwrap();
    let engine = Engine::init(tmp.path()).await.unwrap();
    let file_path = tmp.path().join("a.md");
    fs::write(&file_path, "# Sec\nold body\n# Keep\nstay\n").unwrap();
    let cap = engine.capture(&file_path, "human", "init").await.unwrap();
    let vers = engine.store.versions(&cap.file_id).await.unwrap();
    let v1_rec = vers.last().unwrap();
    let svc = DocTaskService::open(&engine, owner()).await.unwrap();
    svc.register_baseline(
        &cap.file_id,
        None,
        "base",
        &Shown {
            version_id: v1_rec.id.clone(),
            hash: v1_rec.content_hash.clone(),
        },
    )
    .await
    .unwrap();
    drop(svc);
    (tmp, engine, cap.file_id, v1_rec.id.clone())
}

async fn create_task_in_analysis(
    engine: &Engine,
    file_ref: &str,
    section: &str,
    title: &str,
) -> String {
    let svc = DocTaskService::attach(engine, owner()).await.unwrap();
    let created = svc
        .create_task(
            file_ref,
            section,
            &TaskSpec {
                title: title.to_string(),
                description: String::new(),
                owner: "alice".to_string(),
                priority: 1,
                private: false,
            },
        )
        .await
        .unwrap();
    let flow = DocFlow::attach(engine, owner())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(engine)));
    flow.start_analysis(&created.handle).await.unwrap();
    created.handle
}

fn edit_spec(file_ref: &str, section: &str, kind: &str, new_text: &str) -> PlanSpec {
    PlanSpec {
        summary: "update section".to_string(),
        rationale: "clarity".to_string(),
        impact: "local".to_string(),
        risk: "low".to_string(),
        options: vec!["opt1".to_string()],
        edit: Some(EditSpec {
            file_ref: file_ref.to_string(),
            section: section.to_string(),
            kind: kind.to_string(),
            new_text: new_text.to_string(),
        }),
    }
}

fn doc_err_code(err: anyhow::Error) -> ErrorCode {
    err.downcast_ref::<DocError>().expect("DocError").code
}

#[tokio::test]
async fn tc960_splice_and_patch_roundtrip() {
    let (tmp, engine, _file_id, _v1) = setup_workspace().await;
    // Edit the target file AFTER baseline so target bytes differ from baseline (realistic workflow).
    let edited_after_base = b"\xEF\xBB\xBF# Title\r\n# Sec\r\npost-base\r\n# Keep\r\nstay lf\nno-eol";
    let path = tmp.path().join("a.md");
    fs::write(&path, edited_after_base).unwrap();
    let cap2 = engine.capture(&path, "human", "post-baseline edit").await.unwrap();
    let handle = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "Update Sec").await;

    let flow = DocFlow::attach(&engine, owner())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(&engine)));
    let submitted = flow
        .submit_plan(
            &handle,
            &edit_spec("a.md", "key:H1:Sec#1", "replace_section", "# Sec\nnew line\n"),
        )
        .await
        .unwrap();

    let ds = DocStore::new(engine.store.clone());
    let (screen, detail) = build_approval_screen(&engine, &ds, &owner(), &handle)
        .await
        .unwrap();
    let preview = preview_plan_diff(&engine, &detail.record, "a.md")
        .await
        .unwrap();
    assert_eq!(
        apply_unified_patch(edited_after_base, &preview.patch).unwrap(),
        preview.result_bytes
    );
    let rendered = render_approval(&screen, Lang::Zh, Mode::Plain);
    assert!(rendered.contains("diff") || rendered.contains("@@"));

    let mut io = TestIo::piped();
    assert_eq!(run_cli(&engine, &["anchors", "--check"], &mut io).await, 0);
    let mut io = TestIo::console(&["y"]);
    assert_eq!(run_cli(&engine, &["ack", &handle], &mut io).await, 0);

    flow.approve(&handle, &submitted.plan_hash, None, "ok")
        .await
        .unwrap();
    let applied = apply_plan(&engine, &owner(), &handle, Some(&submitted.plan_hash))
        .await
        .unwrap();
    assert_eq!(applied.prev_version_id, cap2.version_id.unwrap());
    let disk_bytes = fs::read(&path).unwrap();
    assert_eq!(disk_bytes, preview.result_bytes);
    assert_eq!(
        sha256_hex(&disk_bytes),
        detail.record.result_hash
    );
    assert!(disk_bytes.starts_with(b"\xEF\xBB\xBF# Title\r\n# Sec\r\nnew line\r\n# Keep\r\nstay lf\nno-eol"));
}

#[tokio::test]
async fn tc961_rejected_edit_targets() {
    let (tmp, engine, _file_id, _v1) = setup_workspace().await;
    let handle = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "No-op").await;
    let flow = DocFlow::attach(&engine, owner())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(&engine)));

    // 1) result_hash == expected_hash must be rejected with E_INVALID_ARG.
    let err = flow
        .submit_plan(
            &handle,
            &edit_spec("a.md", "key:H1:Sec#1", "replace_section", "# Sec\nold body\n"),
        )
        .await
        .unwrap_err();
    assert_eq!(doc_err_code(err), ErrorCode::InvalidArg);

    // 2) Unsupported extension (.txt) and binary/NUL target must be rejected.
    let txt_path = tmp.path().join("note.txt");
    fs::write(&txt_path, "plain\n").unwrap();
    engine.capture(&txt_path, "human", "txt").await.unwrap();
    let err_txt = flow
        .submit_plan(
            &handle,
            &edit_spec("note.txt", "ROOT", "replace_section", "other\n"),
        )
        .await
        .unwrap_err();
    assert_eq!(doc_err_code(err_txt), ErrorCode::UnsupportedFile);

    let bin_md = tmp.path().join("bin.md");
    fs::write(&bin_md, b"# A\n\0\xff\n").unwrap();
    engine.capture(&bin_md, "human", "bin").await.unwrap();
    let err_bin = flow
        .submit_plan(
            &handle,
            &edit_spec("bin.md", "ROOT", "replace_section", "x\n"),
        )
        .await
        .unwrap_err();
    assert_eq!(doc_err_code(err_bin), ErrorCode::UnsupportedFile);

    // 3) CLI --text-file device name and directory refusal.
    let dir_path = tmp.path().join("subdir");
    fs::create_dir(&dir_path).unwrap();
    let mut io = TestIo::piped();
    assert_eq!(
        run_cli(
            &engine,
            &[
                "plan",
                "new",
                &handle,
                "--summary",
                "s",
                "--file",
                "a.md",
                "--section",
                "key:H1:Sec#1",
                "--kind",
                "replace",
                "--text-file",
                dir_path.to_str().unwrap(),
            ],
            &mut io,
        )
        .await,
        4
    );
    let mut io2 = TestIo::piped();
    assert_eq!(
        run_cli(
            &engine,
            &[
                "plan",
                "new",
                &handle,
                "--summary",
                "s",
                "--file",
                "a.md",
                "--section",
                "key:H1:Sec#1",
                "--kind",
                "replace",
                "--text-file",
                "CON",
            ],
            &mut io2,
        )
        .await,
        4
    );
}

#[tokio::test]
async fn tc962_agent_edit_plan_apply_and_rollback_chain() {
    let (tmp, engine, file_id, v1) = setup_workspace().await;
    let agent = Caller::agent("launch-962");
    let svc = DocTaskService::attach(&engine, agent.clone()).await.unwrap();
    let created = svc
        .create_task(
            &file_id,
            "key:H1:Sec#1",
            &TaskSpec {
                title: "Agent fix".to_string(),
                description: String::new(),
                owner: String::new(),
                priority: 1,
                private: false,
            },
        )
        .await
        .unwrap();
    // First handoff: owner adopts proposal; second: agent transitions and submits plan via 14th MCP tool.
    let owner_flow = DocFlow::attach(&engine, owner()).await.unwrap();
    owner_flow.adopt(&created.handle).await.unwrap();
    let agent_flow = DocFlow::attach(&engine, agent.clone()).await.unwrap();
    agent_flow.start_analysis(&created.handle).await.unwrap();

    let mut host = DocToolHost::new(tmp.path().to_path_buf(), "launch-962".to_string(), None);
    let resp = host
        .call(
            "doc_plan_submit",
            json!({
                "task": created.handle,
                "summary": "Update Sec cleanly",
                "rationale": "outdated rule",
                "impact": "only Sec",
                "risk": "low",
                "options": ["minimal"],
                "edit_kind": "replace_section",
                "edit_file_ref": file_id,
                "edit_section": "key:H1:Sec#1",
                "edit_text": "# Sec\nagent updated\n",
                "read_refs": [file_id]
            }),
        )
        .await
        .unwrap();
    let inner: Value = serde_json::from_str(resp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(inner["ok"], true, "{inner}");
    assert_eq!(inner["data"]["task_status"], "approval");
    assert_eq!(inner["data"]["needs_human"], true);

    let ds = DocStore::new(engine.store.clone());
    let plan_detail = ds.plan_details().await.unwrap().pop().unwrap();
    assert!(plan_detail.reads_json.contains("\"version_no\":1"));

    // Owner approves and applies via CLI.
    let mut io = TestIo::console(&[&created.handle]);
    assert_eq!(
        run_cli(
            &engine,
            &["--actor", "alice", "approve", &created.handle, "--comment", "good"],
            &mut io,
        )
        .await,
        0
    );
    let mut io = TestIo::console(&[&created.handle]);
    assert_eq!(
        run_cli(
            &engine,
            &["--actor", "alice", "apply", &created.handle, "--json"],
            &mut io,
        )
        .await,
        0
    );
    assert!(io.stdout_text.contains(&v1));

    // Verify ledger reason prefix, evidence rows (commit + agent_change), trace rollback command, and verify().
    let events = engine.store.events(&file_id).await.unwrap();
    let latest_ev = events.last().unwrap();
    assert!(
        latest_ev.reason.starts_with(&format!("[{}] 方案1 批准人 alice:", created.handle)),
        "{}",
        latest_ev.reason
    );
    let evs = ds.evidence_details().await.unwrap();
    assert!(evs.iter().any(|e| e.record.kind == EvidenceKind::Commit && e.r#ref == latest_ev.id));
    assert!(evs.iter().any(|e| e.record.kind == EvidenceKind::AgentChange));

    let mut io = TestIo::piped();
    assert_eq!(run_cli(&engine, &["trace", &created.handle], &mut io).await, 0);
    assert!(io.stdout_text.contains(&format!("ladon restore {v1} --approve")));

    let report_path = tmp.path().join(".ladon").join("exports").join("r.json");
    let mut io = TestIo::piped();
    assert_eq!(
        run_cli(
            &engine,
            &[
                "export",
                "report",
                "--format",
                "json",
                "--all",
                "--generated-at",
                "2026-12-01T10:00:00Z",
                "--out",
                report_path.to_str().unwrap(),
            ],
            &mut io,
        )
        .await,
        0
    );
    let report_val: Value = serde_json::from_str(&fs::read_to_string(report_path).unwrap()).unwrap();
    assert_eq!(report_val["commits"].as_array().unwrap().len(), 1);
    assert!(owner_flow.verify(None).await.unwrap().ok);
}

#[tokio::test]
async fn tc963_external_edit_conflicts() {
    let (tmp, engine, _file_id, _v1) = setup_workspace().await;
    let handle = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "Conflict").await;
    let flow = DocFlow::attach(&engine, owner())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(&engine)));
    let submitted = flow
        .submit_plan(
            &handle,
            &edit_spec("a.md", "key:H1:Sec#1", "replace_section", "# Sec\nnew\n"),
        )
        .await
        .unwrap();
    flow.approve(&handle, &submitted.plan_hash, None, "ok")
        .await
        .unwrap();

    // External modification without capture between approve and apply.
    let path = tmp.path().join("a.md");
    fs::write(&path, "# Sec\nexternal edit\n# Keep\nstay\n").unwrap();

    let err = apply_plan(&engine, &owner(), &handle, Some(&submitted.plan_hash))
        .await
        .unwrap_err();
    assert_eq!(doc_err_code(err), ErrorCode::Conflict);
    assert_eq!(fs::read_to_string(&path).unwrap(), "# Sec\nexternal edit\n# Keep\nstay\n");
    let ds = DocStore::new(engine.store.clone());
    assert_eq!(ds.plans().await.unwrap()[0].status, PlanStatus::Conflicted);
    assert_eq!(ds.tasks().await.unwrap()[0].status, TaskState::Working.as_str());
    assert!(flow.verify(None).await.unwrap().ok);
}

#[tokio::test]
async fn tc964_apply_guards_and_stale_plan() {
    let (tmp, engine, _file_id, v1) = setup_workspace().await;
    let handle = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "Guards").await;
    let flow = DocFlow::attach(&engine, owner())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(&engine)));
    let _submitted = flow
        .submit_plan(
            &handle,
            &edit_spec("a.md", "key:H1:Sec#1", "replace_section", "# Sec\nnew\n"),
        )
        .await
        .unwrap();

    // Agent cannot apply.
    let agent = Caller::agent("launch-964");
    assert_eq!(
        doc_err_code(apply_plan(&engine, &agent, &handle, None).await.unwrap_err()),
        ErrorCode::HumanOnly
    );
    // Submitted (not yet approved) plan cannot apply.
    assert_eq!(
        doc_err_code(apply_plan(&engine, &owner(), &handle, None).await.unwrap_err()),
        ErrorCode::TransitionDenied
    );

    // Delete CAS bytes of expected_version_id to simulate missing local object -> approve commits T11 and fails E_STALE_PLAN.
    let _ = v1;
    let hash_hex = sha256_hex(b"# Sec\nold body\n# Keep\nstay\n");
    let cas_obj = tmp
        .path()
        .join(".ladon")
        .join("cas")
        .join(&hash_hex[..2])
        .join(format!("{hash_hex}.zst"));
    assert!(cas_obj.exists(), "expected CAS object at {}", cas_obj.display());
    fs::remove_file(&cas_obj).unwrap();
    let mut io = TestIo::console(&[&handle]);
    assert_eq!(run_cli(&engine, &["approve", &handle], &mut io).await, 6);
    assert_eq!(
        DocStore::new(engine.store.clone()).tasks().await.unwrap()[0].status,
        TaskState::Analysis.as_str()
    );
}

#[tokio::test]
async fn tc965_second_plan_same_file_is_stale() {
    let (_tmp, engine, _file_id, _v1) = setup_workspace().await;
    let h1 = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "Task1").await;
    let h2 = create_task_in_analysis(&engine, "a.md", "key:H1:Keep#1", "Task2").await;
    let flow = DocFlow::attach(&engine, owner())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(&engine)));
    let p1 = flow
        .submit_plan(
            &h1,
            &edit_spec("a.md", "key:H1:Sec#1", "replace_section", "# Sec\nfrom t1\n"),
        )
        .await
        .unwrap();
    let p2 = flow
        .submit_plan(
            &h2,
            &edit_spec("a.md", "key:H1:Keep#1", "replace_section", "# Keep\nfrom t2\n"),
        )
        .await
        .unwrap();

    // Check approval screen for h2 mentions h1's approved plan after h1 is approved.
    flow.approve(&h1, &p1.plan_hash, None, "ok").await.unwrap();
    let (screen2, _) =
        build_approval_screen(&engine, &DocStore::new(engine.store.clone()), &owner(), &h2)
            .await
            .unwrap();
    assert!(!screen2.other_plans.is_empty());

    flow.approve(&h2, &p2.plan_hash, None, "ok").await.unwrap();
    apply_plan(&engine, &owner(), &h1, Some(&p1.plan_hash))
        .await
        .unwrap();
    let err2 = apply_plan(&engine, &owner(), &h2, Some(&p2.plan_hash))
        .await
        .unwrap_err();
    assert_eq!(doc_err_code(err2), ErrorCode::StalePlan);
}

struct WatchPreemptHook<'a> {
    engine: &'a Engine,
    ran: AtomicBool,
}

#[async_trait]
impl<'a> CommitHooks for WatchPreemptHook<'a> {
    async fn before_capture(&self, target: &Path) -> Result<()> {
        self.ran.store(true, Ordering::SeqCst);
        self.engine.capture(target, "watch", "watch pre-empt").await?;
        Ok(())
    }
}

#[async_trait]
impl<'a> ApplyHooks for WatchPreemptHook<'a> {}

#[tokio::test]
async fn tc966_concurrent_capture_unchanged() {
    let (_tmp, engine, _file_id, _v1) = setup_workspace().await;
    let handle = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "WatchRace").await;
    let flow = DocFlow::attach(&engine, owner())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(&engine)));
    let p = flow
        .submit_plan(
            &handle,
            &edit_spec("a.md", "key:H1:Sec#1", "replace_section", "# Sec\nwatch win\n"),
        )
        .await
        .unwrap();
    flow.approve(&handle, &p.plan_hash, None, "ok").await.unwrap();

    let hook = WatchPreemptHook {
        engine: &engine,
        ran: AtomicBool::new(false),
    };
    let applied = apply_plan_with_hook(&engine, &owner(), &handle, Some(&p.plan_hash), &hook)
        .await
        .unwrap();
    assert!(hook.ran.load(Ordering::SeqCst));
    assert_eq!(applied.capture_status, "unchanged");
    assert_eq!(applied.capture_actor, "watch");
    assert_eq!(applied.capture_reason, "watch pre-empt");
    let ds = DocStore::new(engine.store.clone());
    assert!(ds
        .evidence_details()
        .await
        .unwrap()
        .iter()
        .any(|e| e.record.kind == EvidenceKind::Commit && e.version_id == applied.applied_version_id));
    assert!(flow.verify(None).await.unwrap().ok);
}

#[cfg(windows)]
#[tokio::test]
async fn tc967_windows_junction_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    let junction = ws.join("linked");
    fs::create_dir_all(&junction).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(ws.join(".LADONignore"), "").unwrap();
    fs::write(junction.join("j.md"), "# Sec\noutside\n").unwrap();
    fs::write(outside.join("j.md"), "# Sec\noutside\n").unwrap();

    let engine = Engine::init(&ws).await.unwrap();
    let cap = engine.capture(&junction.join("j.md"), "human", "init").await.unwrap();
    let vers = engine.store.versions(&cap.file_id).await.unwrap();
    let v1_rec = vers.last().unwrap();
    let svc = DocTaskService::open(&engine, owner()).await.unwrap();
    svc.register_baseline(
        &cap.file_id,
        None,
        "base",
        &Shown {
            version_id: v1_rec.id.clone(),
            hash: v1_rec.content_hash.clone(),
        },
    )
    .await
    .unwrap();
    let handle = create_task_in_analysis(&engine, "linked/j.md", "key:H1:Sec#1", "Junc").await;
    // Swap captured real directory into a Windows junction before commit_text.
    fs::remove_dir_all(&junction).unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J must succeed");
    // Direct commit_text must reject before touching outside/j.md.
    let stage = ws.join(".ladon").join("stage").join("p.stage");
    let backup = ws.join(".ladon").join("stage").join("p.backup");
    assert!(engine
        .commit_text(
            "linked/j.md",
            &sha256_hex(b"# Sec\noutside\n"),
            b"# Sec\nhacked\n",
            "doctask-apply",
            "test",
            &stage,
            &backup,
        )
        .await
        .is_err());
    assert_eq!(fs::read_to_string(outside.join("j.md")).unwrap(), "# Sec\noutside\n");
    assert!(!stage.exists());
    let _ = handle;
}

#[derive(Clone, Copy)]
enum CrashPoint {
    AfterA1,
    BeforeBackup,
    BeforePlaceWithDelete,
    BeforeCapture,
    AfterCapture,
}

struct CrashHook<'a> {
    point: CrashPoint,
    engine: &'a Engine,
    file_id: String,
}

#[async_trait]
impl<'a> CommitHooks for CrashHook<'a> {
    async fn before_backup(&self, _target: &Path) -> Result<()> {
        if matches!(self.point, CrashPoint::BeforeBackup) {
            return Err(SimulatedCommitCrash("before_backup").into());
        }
        Ok(())
    }

    async fn before_place(&self, _target: &Path) -> Result<()> {
        if matches!(self.point, CrashPoint::BeforePlaceWithDelete) {
            if let Some(f) = self.engine.store.file_by_id(&self.file_id).await? {
                self.engine.store.mark_deleted(&f, "watch", "brief gap").await?;
            }
            return Err(SimulatedCommitCrash("before_place").into());
        }
        Ok(())
    }

    async fn before_capture(&self, _target: &Path) -> Result<()> {
        if matches!(self.point, CrashPoint::BeforeCapture) {
            return Err(SimulatedCommitCrash("before_capture").into());
        }
        Ok(())
    }
}

#[async_trait]
impl<'a> ApplyHooks for CrashHook<'a> {
    async fn after_a1(&self, _plan_id: &str) -> Result<()> {
        if matches!(self.point, CrashPoint::AfterA1) {
            return Err(SimulatedCommitCrash("after_a1").into());
        }
        Ok(())
    }

    async fn after_capture(&self, _target: &Path) -> Result<()> {
        if matches!(self.point, CrashPoint::AfterCapture) {
            return Err(SimulatedCommitCrash("after_capture").into());
        }
        Ok(())
    }
}

#[tokio::test]
async fn tc968_recover_all_branches_and_interruption_points() {
    for point in [
        CrashPoint::AfterA1,
        CrashPoint::BeforeBackup,
        CrashPoint::BeforePlaceWithDelete,
        CrashPoint::BeforeCapture,
        CrashPoint::AfterCapture,
    ] {
        let (tmp, engine, file_id, _v1) = setup_workspace().await;
        let handle = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "Recover").await;
        let flow = DocFlow::attach(&engine, owner())
            .await
            .unwrap()
            .with_edit_support(Box::new(DocEditSupport::new(&engine)));
        let p = flow
            .submit_plan(
                &handle,
                &edit_spec("a.md", "key:H1:Sec#1", "replace_section", "# Sec\nrecovered\n"),
            )
            .await
            .unwrap();
        flow.approve(&handle, &p.plan_hash, None, "ok").await.unwrap();
        let hook = CrashHook {
            point,
            engine: &engine,
            file_id: file_id.clone(),
        };
        assert!(apply_plan_with_hook(&engine, &owner(), &handle, Some(&p.plan_hash), &hook)
            .await
            .is_err());

        let outcomes = recover_plans(&engine, &owner()).await.unwrap();
        assert_eq!(outcomes.len(), 1);
        match point {
            CrashPoint::AfterA1 | CrashPoint::BeforeBackup | CrashPoint::BeforePlaceWithDelete => {
                assert!(matches!(outcomes[0].resolution, RecoverResolution::Aborted));
                assert_eq!(
                    fs::read_to_string(tmp.path().join("a.md")).unwrap(),
                    "# Sec\nold body\n# Keep\nstay\n"
                );
                assert!(!engine.store.file_by_id(&file_id).await.unwrap().unwrap().deleted);
            }
            CrashPoint::BeforeCapture | CrashPoint::AfterCapture => {
                assert!(matches!(outcomes[0].resolution, RecoverResolution::Applied(_)));
                assert_eq!(
                    fs::read_to_string(tmp.path().join("a.md")).unwrap(),
                    "# Sec\nrecovered\n# Keep\nstay\n"
                );
            }
        }
        assert!(flow.verify(None).await.unwrap().ok);
    }

    // Branch 5: third content on disk during applying -> conflicted preserving live bytes.
    let (tmp, engine, _file_id, _v1) = setup_workspace().await;
    let handle = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "ThirdContent").await;
    let flow = DocFlow::attach(&engine, owner())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(&engine)));
    let p = flow
        .submit_plan(
            &handle,
            &edit_spec("a.md", "key:H1:Sec#1", "replace_section", "# Sec\nnew\n"),
        )
        .await
        .unwrap();
    flow.approve(&handle, &p.plan_hash, None, "ok").await.unwrap();
    let hook = CrashHook {
        point: CrashPoint::AfterA1,
        engine: &engine,
        file_id: _file_id,
    };
    assert!(apply_plan_with_hook(&engine, &owner(), &handle, Some(&p.plan_hash), &hook)
        .await
        .is_err());
    fs::write(tmp.path().join("a.md"), "third party edit").unwrap();
    let outcomes = recover_plans(&engine, &owner()).await.unwrap();
    assert!(matches!(outcomes[0].resolution, RecoverResolution::Conflicted(_)));
    assert_eq!(fs::read_to_string(tmp.path().join("a.md")).unwrap(), "third party edit");
    assert!(flow.verify(None).await.unwrap().ok);
}

#[tokio::test]
async fn tc969_cli_plan_diff_close_comment_and_evidence_ref() {
    let (tmp, engine, _file_id, _v1) = setup_workspace().await;
    let handle = create_task_in_analysis(&engine, "a.md", "key:H1:Sec#1", "CLI flow").await;
    let new_body_file = tmp.path().join("replacement.md");
    fs::write(&new_body_file, "# Sec\ncli edited\n").unwrap();

    let mut io = TestIo::piped();
    assert_eq!(
        run_cli(
            &engine,
            &[
                "plan",
                "new",
                &handle,
                "--summary",
                "cli edit",
                "--file",
                "a.md",
                "--section",
                "key:H1:Sec#1",
                "--kind",
                "replace",
                "--text-file",
                new_body_file.to_str().unwrap(),
            ],
            &mut io,
        )
        .await,
        0
    );

    let mut io = TestIo::piped();
    assert_eq!(
        run_cli(&engine, &["plan", "show", &handle, "1", "--diff", "--json"], &mut io).await,
        0
    );
    let shown: Value = serde_json::from_str(&io.stdout_text).unwrap();
    let patch = shown["data"]["plans"][0]["diff"].as_str().unwrap();
    assert!(patch.contains("+cli edited"));

    let mut io = TestIo::console(&[&handle]);
    assert_eq!(run_cli(&engine, &["approve", &handle], &mut io).await, 0);
    let mut io = TestIo::console(&[&handle]);
    assert_eq!(run_cli(&engine, &["apply", &handle], &mut io).await, 0);
    let mut io = TestIo::piped();
    assert_eq!(run_cli(&engine, &["anchors", "--check"], &mut io).await, 0);
    let mut io = TestIo::console(&["y"]);
    assert_eq!(run_cli(&engine, &["ack", &handle], &mut io).await, 0);

    let mut io = TestIo::piped();
    assert_eq!(
        run_cli(
            &engine,
            &[
                "evidence",
                "add",
                &handle,
                "--kind",
                "test_run",
                "--result",
                "pass",
                "--summary",
                "all passed",
                "--ref",
                "build#42",
            ],
            &mut io,
        )
        .await,
        0
    );
    let mut io = TestIo::piped();
    assert_eq!(
        run_cli(&engine, &["status", &handle, "verification", "--summary", "done"], &mut io).await,
        0
    );
    let mut io = TestIo::console(&[&handle]);
    assert_eq!(
        run_cli(&engine, &["close", &handle, "--comment", "looks great"], &mut io).await,
        0
    );

    let ds = DocStore::new(engine.store.clone());
    assert!(ds
        .approval_details()
        .await
        .unwrap()
        .iter()
        .any(|a| a.record.comment == "looks great"));
    assert!(ds
        .evidence_details()
        .await
        .unwrap()
        .iter()
        .any(|e| e.r#ref == "build#42"));
}
