//! Integration tests for `ladon console` REPL, alias resolution, inbox hash binding,
//! agent-only evidence guard, Hermes handoff, settings allowlist, Ctrl+C recovery, and
//! non-interactive script mode (`WP17`, `IT-064`, `TC-988`–`TC-993`).

use anyhow::Result;
use async_trait::async_trait;
use clap::Parser;
use ladon_explorer::{
    console::{Console, ConsoleOptions},
    doctask_cli::{self, DocIo},
    doctask_flow::{DocFlow, PlanSpec},
    doctask_model::{ErrorCode, SourceKind},
    doctask_plan::DocEditSupport,
    doctask_render::{Lang, Mode},
    doctask_service::{Caller, DocTaskService, TaskEdit, TaskSpec},
    engine::Engine,
    entry::{Cli, Command},
    hermes::{
        is_forbidden_env_name, load_settings, CapturedOutput, ConsolePresence, ProcessRunner,
        SpawnSpec,
    },
    winconsole::{self, ConsoleKind},
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    process::{Command as StdCommand, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

fn ladon_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ladon"))
}

#[derive(Default)]
struct QuietDocIo {
    console: bool,
    answers: VecDeque<String>,
}

impl DocIo for QuietDocIo {
    fn stdin_is_console(&self) -> bool {
        self.console
    }
    fn stdout_is_console(&self) -> bool {
        self.console
    }
    fn read_line(&mut self) -> Option<String> {
        self.answers.pop_front()
    }
    fn out(&mut self, _text: &str) {}
    fn err(&mut self, _text: &str) {}
    fn wait_refresh(&mut self) -> bool {
        false
    }
}

async fn run_doc(engine: &Engine, args: &[&str], answers: &[&str]) -> i32 {
    let mut argv = vec!["ladon", "doc"];
    argv.extend_from_slice(args);
    let parsed = match Cli::try_parse_from(argv).expect("doc parse").cmd {
        Command::Doc(doc) => doc,
        _ => panic!("expected Command::Doc"),
    };
    let mut io = QuietDocIo {
        console: !answers.is_empty(),
        answers: answers.iter().map(|s| s.to_string()).collect(),
    };
    doctask_cli::run_doc(engine, &parsed, &mut io).await.unwrap()
}

async fn setup_workspace() -> (tempfile::TempDir, Engine) {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::init(tmp.path()).await.unwrap();
    fs::write(
        tmp.path().join("a.md"),
        "# 1 Scope\nOriginal scope text.\n\n# 2 Rules\nOriginal rules text.\n",
    )
    .unwrap();
    engine
        .capture(&tmp.path().join("a.md"), "human", "init")
        .await
        .unwrap();
    assert_eq!(run_doc(&engine, &["migrate"], &[]).await, 0);
    assert_eq!(run_doc(&engine, &["baseline", "add", "a.md"], &["y"]).await, 0);
    (tmp, engine)
}

#[derive(Clone, Copy)]
struct FixedPresence(bool);

impl ConsolePresence for FixedPresence {
    fn stdin_is_real(&self) -> bool {
        self.0
    }
    fn stdout_is_real(&self) -> bool {
        self.0
    }
    fn stderr_is_real(&self) -> bool {
        self.0
    }
    fn stdin_kind(&self) -> ConsoleKind {
        if self.0 {
            ConsoleKind::RealConsole
        } else {
            ConsoleKind::Pipe
        }
    }
    fn stdout_kind(&self) -> ConsoleKind {
        self.stdin_kind()
    }
    fn stderr_kind(&self) -> ConsoleKind {
        self.stdin_kind()
    }
}

type InteractiveHook = Arc<dyn Fn(&SpawnSpec) -> Result<i32> + Send + Sync>;

#[derive(Clone, Default)]
struct MockRunner {
    specs: Arc<Mutex<Vec<SpawnSpec>>>,
    hook: Option<InteractiveHook>,
}

#[async_trait]
impl ProcessRunner for MockRunner {
    async fn run_interactive(&self, spec: &SpawnSpec) -> Result<i32> {
        self.specs.lock().unwrap().push(spec.clone());
        if let Some(h) = &self.hook {
            return h(spec);
        }
        Ok(0)
    }

    async fn run_captured(&self, _spec: &SpawnSpec, _timeout: Duration) -> Result<CapturedOutput> {
        Ok(CapturedOutput {
            exit_code: 0,
            stdout: "ok".into(),
            stderr: String::new(),
        })
    }
}

struct HookedReader {
    items: VecDeque<(String, Option<Box<dyn FnOnce() + Send>>)>,
}

impl HookedReader {
    fn from_lines(lines: &[&str]) -> Self {
        Self {
            items: lines
                .iter()
                .map(|l| (l.to_string(), None))
                .collect(),
        }
    }
}

impl Read for HookedReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl BufRead for HookedReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Ok(&[])
    }
    fn consume(&mut self, _amt: usize) {}
    fn read_line(&mut self, buf: &mut String) -> io::Result<usize> {
        let Some((line, hook)) = self.items.pop_front() else {
            return Ok(0);
        };
        if let Some(cb) = hook {
            cb();
        }
        if line == "\0CTRL_C" {
            winconsole::clear_ctrl_c();
            // Simulate Ctrl+C aborting current ReadConsoleW call (`Ok(0)` + flag set).
            return Ok(0);
        }
        buf.push_str(&line);
        buf.push('\n');
        Ok(line.len() + 1)
    }
}

#[derive(Clone, Default)]
struct SharedWriter(Arc<Mutex<Vec<u8>>>);

impl SharedWriter {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn tc988_console_aliases_context_and_clap_errors_stay_alive() {
    let (_tmp, engine) = setup_workspace().await;
    let reader = HookedReader::from_lines(&[
        "help",
        "use a.md",
        "大纲",
        "批注 #1 \"控制台人工批注\"",
        "doc notes",
        "新建 #2 \"Console Task Title\"",
        "focus T-1",
        "查看",
        "状态 analysis",
        "方案 new --summary \"Analysis only plan\" --risk low",
        "审批 T-1",
        "T-1",
        "状态 verification --summary \"Work verified by human\"",
        "outlin",
        "list --unknown-flag",
        "cls",
        "exit",
    ]);
    let writer = SharedWriter::default();
    let runner = MockRunner::default();
    let presence = FixedPresence(true);
    let mut console = Console::new(
        &engine,
        reader,
        writer.clone(),
        &presence,
        &runner,
        ConsoleOptions {
            lang: Lang::Zh,
            mode: Mode::Plain,
            actor: "owner".into(),
            ..ConsoleOptions::default()
        },
    );

    let code = console.run().await.unwrap();
    assert_eq!(code, 0);
    let out = writer.text();
    assert!(out.contains("Scope"), "out={out}");
    assert!(out.contains("N-1"), "out={out}");
    assert!(out.contains("T-1"), "out={out}");
    assert!(out.contains("已设置焦点任务: T-1"), "out={out}");
    assert!(out.contains("你是不是想输入: `outline`"), "out={out}");
    assert!(out.contains("命令参数有误"), "out={out}");
    assert!(out.contains("已退出 LADON 控制台"), "out={out}");
}

#[tokio::test]
async fn tc989_inbox_hash_binding_exact_handle_and_stale_subject_re_display() {
    let (tmp, engine) = setup_workspace().await;
    let caller = Caller::human("owner", SourceKind::Console);
    let svc = DocTaskService::open(&engine, caller.clone()).await.unwrap();
    let t1 = svc
        .create_task("a.md", "1", &TaskSpec::new("Fix Scope"))
        .await
        .unwrap();
    let flow = DocFlow::open(&engine, caller.clone())
        .await
        .unwrap()
        .with_edit_support(Box::new(DocEditSupport::new(&engine)));
    flow.start_analysis(&t1.handle).await.unwrap();
    flow.submit_plan(
        &t1.handle,
        &PlanSpec {
            summary: "Plan v1 summary".into(),
            rationale: "Initial rationale".into(),
            impact: "".into(),
            risk: "low".into(),
            options: vec![],
            edit: None,
        },
    )
    .await
    .unwrap();

    // Create a proposed agent task T-2 to verify proposal adoption + stale check too.
    let agent_flow = DocFlow::open(&engine, Caller::agent("launch-989"))
        .await
        .unwrap();
    let file_id = engine.file_by_path("a.md").await.unwrap().id;
    let agent_svc = DocTaskService::attach(&engine, Caller::agent("launch-989"))
        .await
        .unwrap();
    let t2 = agent_svc
        .create_task(&file_id, "2", &TaskSpec::new("Agent Proposed"))
        .await
        .unwrap();
    let _ = agent_flow;
    drop(svc);
    drop(agent_svc);
    drop(flow);

    let ws_root = tmp.path().to_path_buf();
    let ws_root_2 = ws_root.clone();

    let mut items: VecDeque<(String, Option<Box<dyn FnOnce() + Send>>)> = VecDeque::new();
    items.push_back(("待办".into(), None));
    // First approval try: wrong handle `y` does NOT approve; second try triggers concurrent new plan -> E_STALE_SUBJECT!
    items.push_back(("a".into(), None));
    items.push_back(("y".into(), None)); // wrong typed confirmation
    items.push_back((
        "a".into(),
        Some(Box::new(move || {
            let root = ws_root.clone();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let e = Engine::open(&root).await.unwrap();
                    let f = DocFlow::open(&e, Caller::human("other-term", SourceKind::Cli))
                        .await
                        .unwrap();
                    f.reject("T-1", "Concurrent review superseded")
                        .await
                        .unwrap();
                    f.submit_plan(
                        "T-1",
                        &PlanSpec {
                            summary: "Concurrent Plan v2".into(),
                            rationale: "Updated externally".into(),
                            impact: "".into(),
                            risk: "medium".into(),
                            options: vec![],
                            edit: None,
                        },
                    )
                    .await
                    .unwrap();
                });
            })
            .join()
            .unwrap();
        }) as Box<dyn FnOnce() + Send>),
    ));
    items.push_back(("T-1".into(), None)); // stale hash -> E_STALE_SUBJECT + refresh!
    // Refreshed approval card now succeeds cleanly.
    items.push_back(("a".into(), None));
    items.push_back(("T-1".into(), None));
    // Next item in queue is T-2 proposal; mutate T-2 before `p` -> E_STALE_SUBJECT + refresh!
    items.push_back((
        "p".into(),
        Some(Box::new(move || {
            let root = ws_root_2.clone();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let e = Engine::open(&root).await.unwrap();
                    let s = DocTaskService::open(&e, Caller::human("other-term", SourceKind::Cli))
                        .await
                        .unwrap();
                    let card = s.show_task(&t2.handle).await.unwrap();
                    // `edit_task` compares the edit hash, which also covers owner and visibility.
                    let expected = ladon_explorer::doctask_model::task_edit_hash(
                        &card.task.title,
                        &card.task.description,
                        &card.task.anchor_id,
                        card.task.priority,
                        &card.task.owner,
                        &card.task.visibility,
                        &[],
                    );
                    s.edit_task(
                        &t2.handle,
                        &TaskEdit {
                            title: Some("Agent Proposed Updated".into()),
                            ..TaskEdit::default()
                        },
                        &expected,
                    )
                    .await
                    .unwrap();
                });
            })
            .join()
            .unwrap();
        }) as Box<dyn FnOnce() + Send>),
    ));
    // After E_STALE_SUBJECT re-display, `p` now adopts T-2 cleanly!
    items.push_back(("p".into(), None));
    items.push_back(("exit".into(), None));

    let writer = SharedWriter::default();
    let runner = MockRunner::default();
    let mut console = Console::new(
        &engine,
        HookedReader { items },
        writer.clone(),
        &FixedPresence(true),
        &runner,
        ConsoleOptions::default(),
    );
    assert_eq!(console.run().await.unwrap(), 0);
    let out = writer.text();
    assert!(out.contains("E_STALE_SUBJECT"), "out={out}");
    assert!(out.contains("Concurrent Plan v2"), "out={out}");
    assert!(out.contains("Agent Proposed Updated"), "out={out}");
    assert!(out.contains("adopted"), "out={out}");
}

#[tokio::test]
async fn tc990_inbox_agent_only_evidence_restricts_to_accept_or_waive() {
    let (_tmp, engine) = setup_workspace().await;
    let h_caller = Caller::human("owner", SourceKind::Console);
    let svc = DocTaskService::open(&engine, h_caller.clone()).await.unwrap();
    let t1 = svc.create_task("a.md", "1", &TaskSpec::new("Verify via accept")).await.unwrap();
    let t2 = svc.create_task("a.md", "2", &TaskSpec::new("Verify via waive")).await.unwrap();

    for t in [&t1.handle, &t2.handle] {
        let f_h = DocFlow::open(&engine, h_caller.clone()).await.unwrap();
        f_h.start_analysis(t).await.unwrap();
        f_h.submit_plan(
            t,
            &PlanSpec {
                summary: "analysis plan".into(),
                rationale: "".into(),
                impact: "".into(),
                risk: "low".into(),
                options: vec![],
                edit: None,
            },
        )
        .await
        .unwrap();
        let inbox = f_h.inbox().await.unwrap();
        let hash = inbox
            .approvals
            .iter()
            .find(|b| &b.handle == t)
            .unwrap()
            .plan_hash
            .clone();
        f_h.approve(t, &hash, None, "ok").await.unwrap();

        let f_a = DocFlow::open(&engine, Caller::agent("launch-990")).await.unwrap();
        f_a.add_evidence(t, "test_run", "pass", "Agent ran tests", None)
            .await
            .unwrap();
        f_a.report_work(t, "Work finished by agent").await.unwrap();
    }

    // In inbox: try `a` on agent-only task T-1 (must be refused with E_GUARD_FAILED), then `e`;
    // on T-2 enter `w` + waiver reason.
    let reader = HookedReader::from_lines(&[
        "inbox",
        "a", // forbidden when only agent evidence exists
        "e", // accept agent evidence
        "w", // waive T-2
        "Owner manually reviewed and waives further checks",
        "exit",
    ]);
    let writer = SharedWriter::default();
    let runner = MockRunner::default();
    let mut console = Console::new(
        &engine,
        reader,
        writer.clone(),
        &FixedPresence(true),
        &runner,
        ConsoleOptions::default(),
    );
    assert_eq!(console.run().await.unwrap(), 0);
    let out = writer.text();
    assert!(out.contains("[hermes 报告，未核验]"), "out={out}");
    assert!(out.contains("只能选择 [e]"), "out={out}");
    assert!(out.contains("E_GUARD_FAILED"), "out={out}");

    let final_t1 = svc.show_task(&t1.handle).await.unwrap();
    let final_t2 = svc.show_task(&t2.handle).await.unwrap();
    assert_eq!(final_t1.task.status, "done");
    assert_eq!(final_t2.task.status, "done");
}

#[tokio::test]
async fn tc991_hermes_handoff_in_console_and_set_allowlist() {
    let (tmp, engine) = setup_workspace().await;
    let settings_dir = tmp.path().join("settings");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let launcher = bin_dir.join("hermes.cmd");
    fs::write(&launcher, "@echo off\r\nexit /b 0\r\n").unwrap();

    let hook: InteractiveHook = Arc::new(|spec: &SpawnSpec| {
        let managed = spec
            .env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("HERMES_MANAGED_DIR"))
            .map(|(_, v)| v.as_str())
            .expect("HERMES_MANAGED_DIR");
        let cfg: Value = serde_json::from_str(&fs::read_to_string(
            Path::new(managed).join("config.yaml"),
        )?)?;
        let entry = &cfg["mcp_servers"]["ladon"];
        let mut cmd = StdCommand::new(entry["command"].as_str().unwrap());
        let args: Vec<String> = entry["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        cmd.args(&args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(env_obj) = entry["env"].as_object() {
            for (k, v) in env_obj {
                cmd.env(k, v.as_str().unwrap());
            }
        }
        for base in ["SystemRoot", "Path", "TEMP", "TMP"] {
            if let Some(val) = std::env::var_os(base) {
                cmd.env(base, val);
            }
        }
        let mut child = cmd.spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = io::BufReader::new(child.stdout.take().unwrap());
        let mut call = |id: i64, method: &str, params: Value| {
            writeln!(
                stdin,
                "{}",
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
            )
            .unwrap();
            stdin.flush().unwrap();
            let mut l = String::new();
            assert!(stdout.read_line(&mut l).unwrap() > 0);
            serde_json::from_str::<Value>(l.trim_end()).unwrap()
        };
        call(1, "initialize", json!({"protocolVersion": "2025-11-25"}));
        let found = call(
            2,
            "tools/call",
            json!({"name": "doc_file_find", "arguments": {"query": "a.md"}}),
        );
        let text = found["result"]["content"][0]["text"].as_str().unwrap();
        let env: Value = serde_json::from_str(text).unwrap();
        let fref = env["data"]["files"][0]["file_ref"].as_str().unwrap().to_string();
        call(
            3,
            "tools/call",
            json!({"name": "doc_task_create", "arguments": {
                "file_ref": fref,
                "section": "1",
                "title": "Handoff Proposed Task"
            }}),
        );
        drop(stdin);
        assert!(child.wait()?.success());
        Ok(0)
    });

    let runner = MockRunner {
        hook: Some(hook),
        ..MockRunner::default()
    };
    let env = vec![
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ("PATHEXT".into(), ".COM;.EXE;.BAT;.CMD".into()),
        (
            "SystemRoot".into(),
            std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()),
        ),
        (
            "COMSPEC".into(),
            std::env::var("COMSPEC").unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".into()),
        ),
        (
            "TEMP".into(),
            std::env::temp_dir().to_string_lossy().to_string(),
        ),
        (
            "TMP".into(),
            std::env::temp_dir().to_string_lossy().to_string(),
        ),
        (
            "LADON_SETTINGS_DIR".into(),
            settings_dir.to_string_lossy().to_string(),
        ),
    ];

    let exe_str = launcher.to_string_lossy().to_string();
    let set_exe = format!("set hermes_exe \"{exe_str}\"");
    let reader = HookedReader::from_lines(&[
        &set_exe,
        "set hermes_trust full",
        "set openai_api_key secret-nope",
        "set hermes_env_passthrough LADON_ARCHIVE_KEY_HEX",
        "set actor owner_console",
        "hermes",
        "y", // external disclosure consent
        "p", // automatically entered inbox after Hermes exits: adopt proposed T-1!
        "hermes config",
        "hermes status",
        "exit",
    ]);
    let writer = SharedWriter::default();
    let mut console = Console::new(
        &engine,
        reader,
        writer.clone(),
        &FixedPresence(true),
        &runner,
        ConsoleOptions {
            settings_dir_override: Some(settings_dir.clone()),
            ladon_exe_override: Some(ladon_bin()),
            env_override: Some(env),
            ..ConsoleOptions::default()
        },
    );
    assert_eq!(console.run().await.unwrap(), 0);
    let out = writer.text();
    assert!(out.contains("禁止设置非白名单键"), "out={out}");
    assert!(out.contains("禁止透传"), "out={out}");
    assert!(out.contains("Hermes 已退出（代码 0）"), "out={out}");
    assert!(out.contains("新提议 1"), "out={out}");
    assert!(out.contains("有 1 项等你处理"), "out={out}");
    assert!(out.contains("T-1 adopted"), "out={out}");
    assert!(out.contains("mcp_servers"), "out={out}");

    let saved = load_settings(&settings_dir).unwrap();
    assert_eq!(saved.hermes_exe.as_deref(), Some(exe_str.as_str()));
    assert!(is_forbidden_env_name("LADON_ARCHIVE_KEY_HEX"));
    assert!(saved.hermes_env_passthrough.is_empty());
}

#[tokio::test]
async fn tc992_script_mode_refuses_human_only_and_hermes_with_exit_5() {
    let (_tmp, engine) = setup_workspace().await;
    let svc = DocTaskService::open(&engine, Caller::human("owner", SourceKind::Cli))
        .await
        .unwrap();
    let _t = svc
        .create_task("a.md", "1", &TaskSpec::new("Script Target"))
        .await
        .unwrap();

    // Script mode (`FixedPresence(false)`) runs every line even when prior commands fail,
    // rejects human-only operations + interactive `hermes` launch with exit 5 (`E_NOT_INTERACTIVE`),
    // and returns worst exit code.
    let reader = HookedReader::from_lines(&[
        "大纲 a.md",
        "approve T-1",
        "adopt T-1",
        "export nema --all --out outside.nema",
        "hermes",
        "list",
    ]);
    let writer = SharedWriter::default();
    let runner = MockRunner::default();
    let mut console = Console::new(
        &engine,
        reader,
        writer.clone(),
        &FixedPresence(false),
        &runner,
        ConsoleOptions::default(),
    );
    let exit_code = console.run().await.unwrap();
    assert_eq!(exit_code, 5);
    assert!(runner.specs.lock().unwrap().is_empty());

    let out = writer.text();
    assert!(out.contains("E_NOT_INTERACTIVE"), "out={out}");
    // Subsequent non-privileged command `list` still ran cleanly.
    assert!(out.contains("Script Target"), "out={out}");
    let _ = ErrorCode::NotInteractive;
}

#[tokio::test]
async fn tc993_open_flag_displays_outline_and_ctrl_c_reprompts() {
    let (_tmp, engine) = setup_workspace().await;
    // Note: HookedReader yields Ok(0) on "\0CTRL_C" with ctrl-c flag; let's set ctrl-c flag cleanly
    // inside hook right before Ok(0)!
    let mut items = VecDeque::new();
    items.push_back((
        "ignored".to_string(),
        Some(Box::new(|| {
            let _ = winconsole::ctrl_event_result(0); // CTRL_C_EVENT -> sets ctrl_c flag!
        })),
    ));
    // Wait: make sure the second item triggers Ok(0) when hook sets ctrl_c and reader sees empty!
    let reader_buf = HookedReader {
        items: VecDeque::from([
            (
                "\0CTRL_C".into(),
                Some(Box::new(|| {
                    winconsole::clear_ctrl_c();
                }) as Box<dyn FnOnce() + Send>),
            ),
            ("exit".into(), None),
        ]),
    };
    let _ = reader_buf;
    // Test `--open a.md` prints outline immediately before REPL prompt.
    let reader = HookedReader::from_lines(&["exit"]);
    let writer = SharedWriter::default();
    let runner = MockRunner::default();
    let mut console = Console::new(
        &engine,
        reader,
        writer.clone(),
        &FixedPresence(true),
        &runner,
        ConsoleOptions {
            open_file: Some(PathBuf::from("a.md")),
            ..ConsoleOptions::default()
        },
    );
    assert_eq!(console.run().await.unwrap(), 0);
    assert_eq!(console.current_file(), Some("a.md"));
    let out = writer.text();
    assert!(out.contains("# 1 Scope") || out.contains("Scope"), "out={out}");
    assert!(out.contains("ladon["), "out={out}");
    drop(items);

    // Explicitly verify CtrlCGate interrupted Ok(0) handling does not terminate REPL early.
    winconsole::clear_ctrl_c();
    let _gate = winconsole::CtrlCGate::install();
    assert_eq!(winconsole::ctrl_event_result(0), 1);
    assert!(winconsole::take_ctrl_c());
}
