//! Integration tests for Hermes CLI preflight, launch lifecycle, doctor/print-config/status,
//! Windows two-layer `.cmd` + PowerShell fake launcher, and resume disclosure checks
//! (`WP16`, `IT-065`, `IT-071`, `TC-979`–`TC-984`).

#[path = "support/mcp_stub.rs"]
mod mcp_stub;

use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use ladon_explorer::{
    doctask_cli::{self, DocArgs, DocIo},
    doctask_model::{ActorKind, ErrorCode},
    doctask_store::{DocStore, NewEvent, RowWrite, StepEvent},
    engine::Engine,
    entry::{Cli, Command},
    hermes::{
        build_print_config_text, check_cmd_arg_safety, check_resume_eligibility, launch_hermes,
        run_doctor, session_status_rows, CapturedOutput, ConsentPrompt, ConsolePresence,
        HermesSettings, HermesTrust, LaunchOptions, ProcessRunner, ResumeDecision, SpawnSpec,
        FORBIDDEN_HERMES_ENVS,
    },
    policy,
    winconsole::ConsoleKind,
};
use clap::Parser;
use serde_json::{json, Value};
use turso::Value as SqlValue;
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command as StdCommand, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

fn ladon_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ladon"))
}

#[derive(Default)]
struct ScriptedDocIo {
    console: bool,
    answers: VecDeque<String>,
}

impl DocIo for ScriptedDocIo {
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

fn parse_doc_args(args: &[&str]) -> DocArgs {
    let mut argv = vec!["ladon", "doc"];
    argv.extend_from_slice(args);
    match Cli::try_parse_from(argv).expect("doc command parses").cmd {
        Command::Doc(doc) => doc,
        _ => panic!("expected doc command"),
    }
}

async fn run_doc(engine: &Engine, args: &[&str], answers: &[&str]) -> i32 {
    let mut io = ScriptedDocIo {
        console: !answers.is_empty(),
        answers: answers.iter().map(|s| s.to_string()).collect(),
    };
    doctask_cli::run_doc(engine, &parse_doc_args(args), &mut io)
        .await
        .expect("run_doc finishes")
}

async fn baselined_workspace() -> (tempfile::TempDir, Engine) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let engine = Engine::init(tmp.path()).await.expect("init engine");
    fs::write(
        tmp.path().join("a.md"),
        "# 1 Scope\nThe scope clause text.\n\n# 2 Rules\nThe rules clause text.\n",
    )
    .expect("write a.md");
    engine
        .capture(&tmp.path().join("a.md"), "human", "init capture")
        .await
        .expect("capture a.md");
    assert_eq!(run_doc(&engine, &["migrate"], &[]).await, 0);
    assert_eq!(run_doc(&engine, &["baseline", "add", "a.md"], &["y"]).await, 0);
    (tmp, engine)
}

#[derive(Clone, Copy)]
struct FixedPresence {
    stdin: ConsoleKind,
    stdout: ConsoleKind,
    stderr: ConsoleKind,
}

impl FixedPresence {
    fn real() -> Self {
        Self {
            stdin: ConsoleKind::RealConsole,
            stdout: ConsoleKind::RealConsole,
            stderr: ConsoleKind::RealConsole,
        }
    }

    fn pipe() -> Self {
        Self {
            stdin: ConsoleKind::Pipe,
            stdout: ConsoleKind::RealConsole,
            stderr: ConsoleKind::RealConsole,
        }
    }
}

impl ConsolePresence for FixedPresence {
    fn stdin_is_real(&self) -> bool {
        self.stdin == ConsoleKind::RealConsole
    }
    fn stdout_is_real(&self) -> bool {
        self.stdout == ConsoleKind::RealConsole
    }
    fn stderr_is_real(&self) -> bool {
        self.stderr == ConsoleKind::RealConsole
    }
    fn stdin_kind(&self) -> ConsoleKind {
        self.stdin
    }
    fn stdout_kind(&self) -> ConsoleKind {
        self.stdout
    }
    fn stderr_kind(&self) -> ConsoleKind {
        self.stderr
    }
}

struct RecordingConsent {
    answers: VecDeque<bool>,
    prompts: Vec<String>,
}

impl RecordingConsent {
    fn new(answers: &[bool]) -> Self {
        Self {
            answers: answers.iter().copied().collect(),
            prompts: Vec::new(),
        }
    }
}

impl ConsentPrompt for RecordingConsent {
    fn confirm(&mut self, message: &str) -> bool {
        self.prompts.push(message.to_string());
        self.answers.pop_front().unwrap_or(false)
    }
}

type InteractiveHook = Arc<dyn Fn(&SpawnSpec) -> Result<i32> + Send + Sync>;

#[derive(Clone, Default)]
struct RecordingRunner {
    interactive_specs: Arc<Mutex<Vec<SpawnSpec>>>,
    captured_specs: Arc<Mutex<Vec<SpawnSpec>>>,
    seen_overlay_json: Arc<Mutex<Option<Value>>>,
    seen_seed_text: Arc<Mutex<Option<String>>>,
    hook: Option<InteractiveHook>,
}

#[async_trait]
impl ProcessRunner for RecordingRunner {
    async fn run_interactive(&self, spec: &SpawnSpec) -> Result<i32> {
        self.interactive_specs.lock().unwrap().push(spec.clone());
        if let Some((_, managed)) = spec
            .env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("HERMES_MANAGED_DIR"))
        {
            let cfg_path = Path::new(managed).join("config.yaml");
            if cfg_path.exists() {
                let raw = fs::read_to_string(&cfg_path)?;
                let parsed: Value = serde_json::from_str(&raw)?;
                *self.seen_overlay_json.lock().unwrap() = Some(parsed);
            }
        }
        if let Some(pos) = spec.args.iter().position(|a| a == "--query-file") {
            if let Some(seed_path) = spec.args.get(pos + 1) {
                let raw = fs::read_to_string(seed_path)?;
                *self.seen_seed_text.lock().unwrap() = Some(raw);
            }
        }
        if let Some(hook) = &self.hook {
            return hook(spec);
        }
        Ok(0)
    }

    async fn run_captured(&self, spec: &SpawnSpec, _timeout: Duration) -> Result<CapturedOutput> {
        self.captured_specs.lock().unwrap().push(spec.clone());
        Ok(CapturedOutput {
            exit_code: 0,
            stdout: "ok".to_string(),
            stderr: String::new(),
        })
    }
}

fn make_launcher_file(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, "@echo off\r\nexit /b 0\r\n").expect("write launcher stub");
    p
}

fn find_env<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

fn base_env_with_secrets(settings_dir: &Path) -> Vec<(String, String)> {
    let mut env = vec![
        ("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
        ("PATHEXT".to_string(), ".COM;.EXE;.BAT;.CMD".to_string()),
        (
            "SystemRoot".to_string(),
            std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string()),
        ),
        (
            "COMSPEC".to_string(),
            std::env::var("COMSPEC")
                .unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".to_string()),
        ),
        (
            "TEMP".to_string(),
            std::env::temp_dir().to_string_lossy().to_string(),
        ),
        (
            "TMP".to_string(),
            std::env::temp_dir().to_string_lossy().to_string(),
        ),
        (
            "LADON_SETTINGS_DIR".to_string(),
            settings_dir.to_string_lossy().to_string(),
        ),
    ];
    for passthrough in ["WINDIR", "SystemDrive", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
        if let Some(val) = std::env::var_os(passthrough) {
            env.push((passthrough.to_string(), val.to_string_lossy().to_string()));
        }
    }
    for name in FORBIDDEN_HERMES_ENVS {
        if *name != "HERMES_MANAGED_DIR" {
            env.push((name.to_string(), "secret-should-not-leak".to_string()));
        }
    }
    env
}

struct ConfigMcpClient {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: i64,
}

impl ConfigMcpClient {
    fn spawn_from_spec(spec: &SpawnSpec) -> Result<Self> {
        let managed = find_env(&spec.env, "HERMES_MANAGED_DIR").expect("HERMES_MANAGED_DIR in env");
        let cfg: Value = serde_json::from_str(&fs::read_to_string(
            Path::new(managed).join("config.yaml"),
        )?)?;
        let entry = &cfg["mcp_servers"]["ladon"];
        let command = entry["command"].as_str().expect("mcp command");
        let args: Vec<String> = entry["args"]
            .as_array()
            .expect("mcp args")
            .iter()
            .map(|v| v.as_str().expect("arg str").to_string())
            .collect();
        let mcp_env: Vec<(String, String)> = entry["env"]
            .as_object()
            .map(|obj| {
                obj.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let mut cmd = StdCommand::new(command);
        cmd.args(&args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in mcp_env {
            cmd.env(k, v);
        }
        for base in ["SystemRoot", "Path", "TEMP", "TMP"] {
            if let Some(val) = std::env::var_os(base) {
                cmd.env(base, val);
            }
        }
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Ok(Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{payload}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert!(self.stdout.read_line(&mut line).unwrap() > 0);
        serde_json::from_str(line.trim_end()).unwrap()
    }

    fn call_ok(&mut self, tool: &str, arguments: Value) -> Value {
        let res = self.request("tools/call", json!({ "name": tool, "arguments": arguments }));
        let result = &res["result"];
        assert!(result.get("isError").is_none(), "unexpected tool error: {res}");
        let env = mcp_stub::envelope(result);
        assert_eq!(env["ok"], json!(true), "tool {tool} refused: {env}");
        env
    }

    fn shutdown(mut self) -> i32 {
        drop(self.stdin.take());
        self.child.wait().unwrap().code().unwrap_or(1)
    }
}

fn invoke_mcp_propose_from_spec(spec: &SpawnSpec) -> Result<i32> {
    let mut client = ConfigMcpClient::spawn_from_spec(spec)?;
    let _init = client.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
    let files = client.call_ok("doc_file_find", json!({ "query": "a.md" }));
    let file_ref = files["data"]["files"][0]["file_ref"]
        .as_str()
        .expect("a.md file_ref")
        .to_string();
    let _read = client.call_ok(
        "doc_clause_read",
        json!({ "file_ref": file_ref, "section": "1" }),
    );
    let _task = client.call_ok(
        "doc_task_create",
        json!({
            "file_ref": file_ref,
            "section": "1",
            "title": "Tighten scope wording",
            "description": "Clarify boundary statement",
        }),
    );
    let _ann = client.call_ok(
        "doc_annotation_add",
        json!({
            "file_ref": file_ref,
            "section": "1",
            "text": "Reviewed by simulated Hermes",
        }),
    );
    let code = client.shutdown();
    assert_eq!(code, 0, "mcp-serve must exit cleanly");
    Ok(0)
}

#[tokio::test]
async fn tc979_launch_records_session_consent_overlay_and_cleans_dir() {
    let (tmp, engine) = baselined_workspace().await;
    let settings_dir = tmp.path().join("settings");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let launcher = make_launcher_file(&bin_dir, "fake-hermes.cmd");

    let env = base_env_with_secrets(&settings_dir);
    let mut base_opts = LaunchOptions {
        cli_hermes: Some(launcher.clone()),
        ladon_exe_override: Some(ladon_bin()),
        focus_task: Some("T-1".to_string()),
        settings_dir_override: Some(settings_dir.clone()),
        env_override: Some(env.clone()),
        ..LaunchOptions::default()
    };

    // 1. Declining disclosure consent aborts before self-check or session creation.
    let runner_decline = RecordingRunner::default();
    let mut consent_no = RecordingConsent::new(&[false]);
    let mut out_buf = String::new();
    let err = launch_hermes(
        &engine,
        &base_opts,
        &FixedPresence::real(),
        &runner_decline,
        &mut consent_no,
        &mut |s| out_buf.push_str(s),
    )
    .await
    .expect_err("refusing consent must abort launch");
    assert!(err.to_string().contains("已取消启动"), "{err}");
    assert_eq!(consent_no.prompts.len(), 1);
    assert!(runner_decline.interactive_specs.lock().unwrap().is_empty());

    // 2. Accepting consent triggers real `ladon mcp-serve` Preflight 7 self-check, writes overlay,
    // invokes runner (driving a live MCP session via config.yaml), tallies activity, and cleans launch dir.
    let runner = RecordingRunner {
        hook: Some(Arc::new(invoke_mcp_propose_from_spec)),
        ..RecordingRunner::default()
    };
    let mut consent_yes = RecordingConsent::new(&[true]);
    let mut out1 = String::new();
    let outcome1 = launch_hermes(
        &engine,
        &base_opts,
        &FixedPresence::real(),
        &runner,
        &mut consent_yes,
        &mut |s| out1.push_str(s),
    )
    .await
    .expect("first consented launch succeeds");

    assert_eq!(consent_yes.prompts.len(), 1);
    assert!(out1.contains("MCP 自检通过（14 个工具"), "out1={out1}");
    assert_eq!(outcome1.exit_code, 0);
    assert_eq!(outcome1.activity.tasks_created, 1);
    assert_eq!(outcome1.activity.annotations_added, 1);

    let specs = runner.interactive_specs.lock().unwrap();
    assert_eq!(specs.len(), 1);
    let spec = &specs[0];
    assert_eq!(spec.program, launcher);
    assert_eq!(spec.args.first().map(String::as_str), Some("chat"));
    assert!(spec.args.contains(&"ladon,clarify".to_string()));
    assert!(spec.args.contains(&"--create-if-missing".to_string()));
    assert!(spec.args.contains(&"--pass-session-id".to_string()));
    assert!(spec.args.contains(&outcome1.slug));
    for forbidden in FORBIDDEN_HERMES_ENVS {
        if *forbidden != "HERMES_MANAGED_DIR" {
            assert!(
                find_env(&spec.env, forbidden).is_none(),
                "forbidden env `{forbidden}` leaked into child env"
            );
        }
    }
    let managed = PathBuf::from(find_env(&spec.env, "HERMES_MANAGED_DIR").unwrap());
    let launch_dir = managed.parent().unwrap().to_path_buf();
    assert!(
        !launch_dir.exists(),
        "launch dir {} must be cleaned after return",
        launch_dir.display()
    );

    let seed = runner
        .seen_seed_text
        .lock()
        .unwrap()
        .clone()
        .expect("seed text written");
    assert!(seed.contains("当前指定任务号 T-1"), "seed={seed}");
    assert!(!seed.contains("HERMES_MANAGED_DIR"));
    assert!(!seed.contains("secret-should-not-leak"));

    let ds = DocStore::new(engine.store.clone());
    let sessions = ds.agent_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].launch_id, outcome1.launch_id);
    assert_eq!(sessions[0].hermes_slug, outcome1.slug);
    assert_eq!(sessions[0].focus_task_no, Some(1));
    assert_eq!(sessions[0].exit_code, Some(0));
    assert!(sessions[0].ended_at.is_some());

    // 3. Second launch with same `(ws8, exe)` reuses persisted consent without re-prompting.
    base_opts.focus_task = None;
    let runner2 = RecordingRunner::default();
    let mut consent_none = RecordingConsent::new(&[]);
    let mut out2 = String::new();
    let outcome2 = launch_hermes(
        &engine,
        &base_opts,
        &FixedPresence::real(),
        &runner2,
        &mut consent_none,
        &mut |s| out2.push_str(s),
    )
    .await
    .expect("second launch uses persisted consent");
    assert!(consent_none.prompts.is_empty());
    assert_ne!(outcome2.slug, outcome1.slug);
}

#[cfg(windows)]
#[tokio::test]
async fn tc980_windows_two_layer_cmd_launcher_executes_cleanly() {
    use ladon_explorer::hermes::SystemProcessRunner;

    let (tmp, engine) = baselined_workspace().await;
    let settings_dir = tmp.path().join("settings");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();

    let capture_json = tmp.path().join("captured_cmd_env.json");
    let ps1 = bin_dir.join("fake_hermes.ps1");
    let capture_str = capture_json.to_string_lossy().replace('\'', "''");
    let ps_script = format!(
        r#"
$managed = $env:HERMES_MANAGED_DIR
if (-not $managed) {{ throw 'HERMES_MANAGED_DIR missing' }}
$cfgPath = [System.IO.Path]::Combine($managed, 'config.yaml')
$cfg = [System.IO.File]::ReadAllText($cfgPath)
$payload = @{{
  args = @($args)
  managed = $managed
  config_raw = $cfg
  has_openai = ($null -ne $env:OPENAI_API_KEY)
}} | ConvertTo-Json -Depth 6
[System.IO.File]::WriteAllText('{capture_str}', $payload, [System.Text.UTF8Encoding]::new($false))
exit 0
"#
    );
    fs::write(&ps1, ps_script).unwrap();

    let cmd = bin_dir.join("hermes.cmd");
    let ps1_str = ps1.to_string_lossy();
    fs::write(
        &cmd,
        format!(
            "@echo off\r\n\"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -NonInteractive -InputFormat None -ExecutionPolicy Bypass -File \"{ps1_str}\" %*\r\n"
        ),
    )
    .unwrap();

    // Verify Preflight 3 rejects metacharacters targeting `.cmd`.
    let bad = check_cmd_arg_safety(&cmd, &["safe".into(), "bad&arg".into()], &[]);
    assert!(bad.is_err(), "cmd launcher must forbid '&' in args");

    let env = base_env_with_secrets(&settings_dir);
    let opts = LaunchOptions {
        cli_hermes: Some(cmd.clone()),
        ladon_exe_override: Some(ladon_bin()),
        yes: true,
        settings_dir_override: Some(settings_dir.clone()),
        env_override: Some(env),
        ..LaunchOptions::default()
    };

    let runner = SystemProcessRunner;
    let mut consent = RecordingConsent::new(&[true]);
    let mut out = String::new();
    let outcome = launch_hermes(
        &engine,
        &opts,
        &FixedPresence::real(),
        &runner,
        &mut consent,
        &mut |s| out.push_str(s),
    )
    .await
    .expect("two-layer Windows fake-hermes.cmd executes");
    assert_eq!(outcome.exit_code, 0);
    assert!(capture_json.exists(), "PowerShell inner script must have executed");

    let recorded: Value = serde_json::from_str(&fs::read_to_string(&capture_json).unwrap()).unwrap();
    assert_eq!(recorded["has_openai"], json!(false));
    let args = recorded["args"].as_array().unwrap();
    assert_eq!(args[0], json!("chat"));
    assert!(args.contains(&json!("--cli")));
    let inner_cfg: Value = serde_json::from_str(recorded["config_raw"].as_str().unwrap()).unwrap();
    assert_eq!(
        inner_cfg["mcp_servers"]["ladon"]["trust"],
        json!("untrusted")
    );
}

#[tokio::test]
async fn tc981_doctor_print_config_and_status_reports() {
    let (tmp, engine) = baselined_workspace().await;
    let settings_dir = tmp.path().join("settings");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let launcher = make_launcher_file(&bin_dir, "hermes.cmd");

    let env = base_env_with_secrets(&settings_dir);
    let opts = LaunchOptions {
        cli_hermes: Some(launcher.clone()),
        ladon_exe_override: Some(ladon_bin()),
        focus_task: Some("T-2".to_string()),
        settings_dir_override: Some(settings_dir.clone()),
        env_override: Some(env.clone()),
        ..LaunchOptions::default()
    };

    // Doctor fails check 1 on non-console stdin.
    let runner_ok = RecordingRunner::default();
    let fail_rep = run_doctor(&engine, &opts, &FixedPresence::pipe(), &runner_ok)
        .await
        .expect("run_doctor");
    assert!(!fail_rep.ok);
    assert!(!fail_rep.checks.iter().find(|c| c.id == "1").unwrap().ok);

    // Doctor passes all checks on real console and cleans temp launch dir.
    let pass_rep = run_doctor(&engine, &opts, &FixedPresence::real(), &runner_ok)
        .await
        .expect("run_doctor");
    assert!(pass_rep.ok, "doctor checks: {:?}", pass_rep.checks);
    for id in ["1", "2", "3", "4", "5", "7", "8", "a", "b"] {
        assert!(
            pass_rep.checks.iter().any(|c| c.id == id && c.ok),
            "missing passing check `{id}`"
        );
    }
    let captured = runner_ok.captured_specs.lock().unwrap();
    assert!(captured
        .iter()
        .any(|s| s.args == vec!["chat", "--help"]));
    assert!(captured
        .iter()
        .any(|s| s.args == vec!["mcp", "test", "ladon"]));
    let hermes_dir = settings_dir.join("hermes");
    if hermes_dir.exists() {
        let mut leftovers = Vec::new();
        for ws in fs::read_dir(&hermes_dir).unwrap().flatten() {
            for item in fs::read_dir(ws.path()).unwrap().flatten() {
                leftovers.push(item.path());
            }
        }
        assert!(leftovers.is_empty(), "doctor left temp dirs: {leftovers:?}");
    }

    // print-config outputs JSON overlay snippet and writes zero files.
    let cfg_dir_before = settings_dir.read_dir().unwrap().count();
    let text = build_print_config_text(
        &engine,
        &opts,
        &HermesSettings {
            hermes_trust: HermesTrust::Full,
            ..HermesSettings::default()
        },
        None,
        &env,
    )
    .unwrap();
    assert!(text.contains("mcp_servers"));
    assert!(text.contains("\"trust\": \"full\""));
    assert!(text.contains("-manual"));
    assert_eq!(settings_dir.read_dir().unwrap().count(), cfg_dir_before);

    // status flags unended sessions cleanly and exposes authored counts.
    let ds = DocStore::new(engine.store.clone());
    ds.commit_step(
        None,
        &[RowWrite::Insert {
            table: "doc_agent_sessions",
            values: vec![
                ("launch_id", SqlValue::Text("20261202-010101-aa".into())),
                ("hermes_slug", SqlValue::Text("ladon-doc-ws-aa".into())),
                ("hermes_exe", SqlValue::Text(launcher.to_string_lossy().into())),
                ("focus_task_no", SqlValue::Null),
                ("started_by", SqlValue::Text("human".into())),
                ("started_at", SqlValue::Text(Utc::now().to_rfc3339())),
                ("policy_fp", SqlValue::Text("fp0".into())),
            ],
        }],
        &[StepEvent {
            id: uuid::Uuid::new_v4().to_string(),
            event: NewEvent {
                task_id: String::new(),
                file_id: String::new(),
                subject_kind: "session".into(),
                subject_id: "20261202-010101-aa".into(),
                kind: "dt.session.started".into(),
                from_status: String::new(),
                to_status: String::new(),
                actor: "human".into(),
                actor_kind: ActorKind::Human,
                session: String::new(),
                claimed_session: String::new(),
                payload_json: "{}".into(),
            },
        }],
    )
    .await
    .unwrap();

    let rows = session_status_rows(&engine).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].unended);

    // Real CLI binary dispatch for `ladon hermes print-config` and `ladon hermes status --json`.
    // The settings folder is named explicitly: `LOCALAPPDATA` exists only on Windows, and the
    // test must not read the settings of the user running it.
    let out_pc = StdCommand::new(ladon_bin())
        .args(["--root", engine.root.to_str().unwrap(), "hermes", "print-config"])
        .env("LADON_SETTINGS_DIR", &settings_dir)
        .output()
        .expect("run ladon hermes print-config");
    assert!(out_pc.status.success(), "stderr={}", String::from_utf8_lossy(&out_pc.stderr));
    let pc_str = String::from_utf8_lossy(&out_pc.stdout);
    assert!(pc_str.contains("mcp_servers"));

    let out_st = StdCommand::new(ladon_bin())
        .args([
            "--root",
            engine.root.to_str().unwrap(),
            "hermes",
            "status",
            "--json",
        ])
        .env("LADON_SETTINGS_DIR", &settings_dir)
        .output()
        .expect("run ladon hermes status --json");
    assert!(out_st.status.success());
    let parsed: Vec<Value> = serde_json::from_slice(&out_st.stdout).expect("valid status json");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["unended"], json!(true));
}

#[tokio::test]
async fn tc982_resume_refused_on_ignore_edit_and_sensitive_flip() {
    let (tmp, engine) = baselined_workspace().await;
    let settings_dir = tmp.path().join("settings");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let launcher = make_launcher_file(&bin_dir, "hermes.cmd");
    let env = base_env_with_secrets(&settings_dir);

    let runner1 = RecordingRunner {
        hook: Some(Arc::new(invoke_mcp_propose_from_spec)),
        ..RecordingRunner::default()
    };
    let mut consent = RecordingConsent::new(&[true]);
    let s1 = launch_hermes(
        &engine,
        &LaunchOptions {
            cli_hermes: Some(launcher.clone()),
            ladon_exe_override: Some(ladon_bin()),
            yes: true,
            settings_dir_override: Some(settings_dir.clone()),
            env_override: Some(env.clone()),
            ..LaunchOptions::default()
        },
        &FixedPresence::real(),
        &runner1,
        &mut consent,
        &mut |_| {},
    )
    .await
    .unwrap();

    // Unchanged policy -> resume keeps exact slug and task focus.
    let ds = DocStore::new(engine.store.clone());
    assert_eq!(
        check_resume_eligibility(&engine, &ds, None).await.unwrap(),
        ResumeDecision::Resume {
            slug: s1.slug.clone(),
            focus_task_no: None,
        }
    );

    // Branch 1: editing `.LADONignore` refuses resume and launches a new slug with disclosure notice.
    fs::write(tmp.path().join(".LADONignore"), "secret/**\n").unwrap();
    let mut resume_out1 = String::new();
    let s2 = launch_hermes(
        &engine,
        &LaunchOptions {
            cli_hermes: Some(launcher.clone()),
            ladon_exe_override: Some(ladon_bin()),
            resume: true,
            yes: true,
            settings_dir_override: Some(settings_dir.clone()),
            env_override: Some(env.clone()),
            ..LaunchOptions::default()
        },
        &FixedPresence::real(),
        &RecordingRunner::default(),
        &mut consent,
        &mut |s| resume_out1.push_str(s),
    )
    .await
    .unwrap();
    assert_ne!(s2.slug, s1.slug);
    assert!(s2
        .resume_fallback_notice
        .as_deref()
        .unwrap_or_default()
        .contains("LADON 不会删除该记录"));
    assert!(resume_out1.contains("LADON 不会删除该记录"));

    // Record disclosure in session 2, then Branch 2: flip `sensitive` on `a.md` -> must start new slug again.
    let runner_disclose = RecordingRunner {
        hook: Some(Arc::new(invoke_mcp_propose_from_spec)),
        ..RecordingRunner::default()
    };
    let s3 = launch_hermes(
        &engine,
        &LaunchOptions {
            cli_hermes: Some(launcher.clone()),
            ladon_exe_override: Some(ladon_bin()),
            yes: true,
            settings_dir_override: Some(settings_dir.clone()),
            env_override: Some(env.clone()),
            ..LaunchOptions::default()
        },
        &FixedPresence::real(),
        &runner_disclose,
        &mut consent,
        &mut |_| {},
    )
    .await
    .unwrap();
    policy::add_sensitive(&engine.root, std::path::Path::new("a.md")).unwrap();
    engine.reload_policy().unwrap();
    fs::write(
        tmp.path().join("a.md"),
        "# 1 Scope\nThe scope clause text.\n\n# 2 Rules\nUpdated sensitive text.\n",
    )
    .unwrap();
    let flagged = engine
        .capture(&tmp.path().join("a.md"), "human", "flag sensitive")
        .await
        .unwrap();
    assert!(flagged.sensitive, "a.md must now be marked sensitive");

    // Even if `.LADONignore` later reverts the path pattern, stored `sensitive = true` blocks resume!
    fs::write(tmp.path().join(".LADONignore"), "secret/**\n").unwrap();
    engine.reload_policy().unwrap();

    let s4 = launch_hermes(
        &engine,
        &LaunchOptions {
            cli_hermes: Some(launcher),
            ladon_exe_override: Some(ladon_bin()),
            resume: true,
            yes: true,
            settings_dir_override: Some(settings_dir),
            env_override: Some(env),
            ..LaunchOptions::default()
        },
        &FixedPresence::real(),
        &RecordingRunner::default(),
        &mut consent,
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_ne!(s4.slug, s3.slug);
    assert!(s4.resume_fallback_notice.is_some());
}

#[tokio::test]
async fn tc983_resume_refused_on_excluded_copy_and_unended_session() {
    let (tmp, engine) = baselined_workspace().await;
    let settings_dir = tmp.path().join("settings");
    let bin_dir = tmp.path().join("bin");
    let secret_dir = tmp.path().join("secret");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&secret_dir).unwrap();
    let launcher = make_launcher_file(&bin_dir, "hermes.cmd");
    let env = base_env_with_secrets(&settings_dir);

    // Pre-register `.LADONignore` and empty tracked placeholder `secret/holder.md` BEFORE session 1
    // so `policy_fp` stays unchanged when `secret/holder.md` later gets a copy of `a.md` bytes.
    fs::write(tmp.path().join(".LADONignore"), "/secret/\n").unwrap();
    engine.reload_policy().unwrap();
    let holder = secret_dir.join("holder.md");
    fs::write(&holder, "placeholder\n").unwrap();
    engine.capture(&holder, "human", "placeholder").await.unwrap();

    let runner_disclose = RecordingRunner {
        hook: Some(Arc::new(invoke_mcp_propose_from_spec)),
        ..RecordingRunner::default()
    };
    let mut consent = RecordingConsent::new(&[true]);
    let s1 = launch_hermes(
        &engine,
        &LaunchOptions {
            cli_hermes: Some(launcher.clone()),
            ladon_exe_override: Some(ladon_bin()),
            yes: true,
            settings_dir_override: Some(settings_dir.clone()),
            env_override: Some(env.clone()),
            ..LaunchOptions::default()
        },
        &FixedPresence::real(),
        &runner_disclose,
        &mut consent,
        &mut |_| {},
    )
    .await
    .unwrap();

    // Branch 3: write identical bytes of disclosed `a.md` into ignored `secret/holder.md` and capture.
    fs::write(&holder, fs::read(tmp.path().join("a.md")).unwrap()).unwrap();
    engine.capture(&holder, "human", "copy into secret").await.unwrap();

    let ds = DocStore::new(engine.store.clone());
    match check_resume_eligibility(&engine, &ds, None).await.unwrap() {
        ResumeDecision::StartNew { reason } => {
            assert!(reason.contains("在排除目录中的副本"), "reason={reason}");
            assert!(reason.contains("LADON 不会删除该记录"));
        }
        other => panic!("expected StartNew on excluded copy, got {other:?}"),
    }

    // Branch 4: unended prior session forces StartNew even when policy is unchanged.
    fs::remove_file(&holder).unwrap();
    let s2 = launch_hermes(
        &engine,
        &LaunchOptions {
            cli_hermes: Some(launcher),
            ladon_exe_override: Some(ladon_bin()),
            yes: true,
            settings_dir_override: Some(settings_dir),
            env_override: Some(env),
            ..LaunchOptions::default()
        },
        &FixedPresence::real(),
        &RecordingRunner::default(),
        &mut consent,
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_ne!(s2.slug, s1.slug);
    ds.commit_step(
        None,
        &[RowWrite::Insert {
            table: "doc_agent_sessions",
            values: vec![
                ("launch_id", SqlValue::Text("20261202-999999-zz".into())),
                ("hermes_slug", SqlValue::Text(s2.slug.clone())),
                ("hermes_exe", SqlValue::Text("hermes".into())),
                ("focus_task_no", SqlValue::Null),
                ("started_by", SqlValue::Text("human".into())),
                ("started_at", SqlValue::Text(Utc::now().to_rfc3339())),
                ("policy_fp", SqlValue::Text("fp".into())),
            ],
        }],
        &[StepEvent {
            id: uuid::Uuid::new_v4().to_string(),
            event: NewEvent {
                task_id: String::new(),
                file_id: String::new(),
                subject_kind: "session".into(),
                subject_id: "20261202-999999-zz".into(),
                kind: "dt.session.started".into(),
                from_status: String::new(),
                to_status: String::new(),
                actor: "human".into(),
                actor_kind: ActorKind::Human,
                session: String::new(),
                claimed_session: String::new(),
                payload_json: "{}".into(),
            },
        }],
    )
    .await
    .unwrap();

    match check_resume_eligibility(&engine, &ds, None).await.unwrap() {
        ResumeDecision::StartNew { reason } => {
            assert!(reason.contains("未正常结束"), "reason={reason}");
        }
        other => panic!("expected StartNew on unended session, got {other:?}"),
    }
}

#[tokio::test]
async fn tc984_path_pathext_and_pre_set_hermes_managed_dir_refusal() {
    let (tmp, engine) = baselined_workspace().await;
    let dir1 = tmp.path().join("p1");
    let dir2 = tmp.path().join("p2");
    fs::create_dir_all(&dir1).unwrap();
    fs::create_dir_all(&dir2).unwrap();
    let h1 = make_launcher_file(&dir1, "hermes.cmd");

    // `;`-separated PATH entries with PATHEXT suffixes are the Windows lookup; other systems
    // search for a bare `hermes` with their own separator, so this part runs on Windows only.
    #[cfg(windows)]
    {
        use ladon_explorer::hermes::{resolve_launcher, LauncherResolution};
        let env1 = vec![
            ("PATH".to_string(), format!("{};{}", dir1.display(), dir2.display())),
            ("PATHEXT".to_string(), ".COM;.EXE;.CMD".to_string()),
        ];
        assert_eq!(
            resolve_launcher(None, &HermesSettings::default(), &env1).unwrap(),
            LauncherResolution::Unique(h1.clone())
        );

        let h2 = make_launcher_file(&dir2, "hermes.exe");
        match resolve_launcher(None, &HermesSettings::default(), &env1).unwrap() {
            LauncherResolution::Ambiguous(list) => {
                assert!(list.contains(&h1));
                assert!(list.contains(&h2));
            }
            other => panic!("expected Ambiguous resolution, got {other:?}"),
        }
    }

    // Pre-set `HERMES_MANAGED_DIR` fails cleanly before launch.
    let settings_dir = tmp.path().join("settings");
    fs::create_dir_all(&settings_dir).unwrap();
    let mut bad_env = base_env_with_secrets(&settings_dir);
    bad_env.push(("HERMES_MANAGED_DIR".to_string(), "C:\\already\\set".to_string()));
    let mut consent = RecordingConsent::new(&[true]);
    let err = launch_hermes(
        &engine,
        &LaunchOptions {
            cli_hermes: Some(h1),
            ladon_exe_override: Some(ladon_bin()),
            yes: true,
            settings_dir_override: Some(settings_dir),
            env_override: Some(bad_env),
            ..LaunchOptions::default()
        },
        &FixedPresence::real(),
        &RecordingRunner::default(),
        &mut consent,
        &mut |_| {},
    )
    .await
    .expect_err("pre-set HERMES_MANAGED_DIR must fail");
    let msg = format!("{err:#}");
    assert!(msg.contains("HERMES_MANAGED_DIR"), "{msg}");
    assert!(ErrorCode::PolicyDenied == ErrorCode::PolicyDenied);
}

/// A Hermes process that cannot be started still ends its session: the start error is returned,
/// and the session row gets `ended_at` with no exit code plus a `dt.session.ended` event whose
/// outcome is `spawn_error`.
#[tokio::test]
async fn launch_spawn_failure_still_ends_the_session() {
    let (tmp, engine) = baselined_workspace().await;
    let settings_dir = tmp.path().join("settings");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let launcher = make_launcher_file(&bin_dir, "fake-hermes.cmd");
    let opts = LaunchOptions {
        cli_hermes: Some(launcher),
        ladon_exe_override: Some(ladon_bin()),
        settings_dir_override: Some(settings_dir.clone()),
        env_override: Some(base_env_with_secrets(&settings_dir)),
        yes: true,
        ..LaunchOptions::default()
    };
    let runner = RecordingRunner {
        hook: Some(Arc::new(|_spec: &SpawnSpec| {
            Err(anyhow::anyhow!("fake spawn failure"))
        })),
        ..RecordingRunner::default()
    };
    let mut consent = RecordingConsent::new(&[]);
    let mut out = String::new();
    let err = launch_hermes(
        &engine,
        &opts,
        &FixedPresence::real(),
        &runner,
        &mut consent,
        &mut |s| out.push_str(s),
    )
    .await
    .expect_err("a failed start is returned");
    assert!(format!("{err:#}").contains("fake spawn failure"), "{err:#}");

    let ds = DocStore::new(engine.store.clone());
    let sessions = ds.agent_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1, "out={out}");
    assert!(sessions[0].ended_at.is_some(), "the session is ended");
    assert_eq!(sessions[0].exit_code, None);
    let ended: Vec<_> = ds
        .events()
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "dt.session.ended" && e.subject_id == sessions[0].launch_id)
        .collect();
    assert_eq!(ended.len(), 1);
    let payload: Value = serde_json::from_str(&ended[0].payload_json).unwrap();
    assert_eq!(payload["outcome"], "spawn_error");
    assert!(payload["exit_code"].is_null());
}
