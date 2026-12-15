//! End-to-end owner-day acceptance tests (`WP19`, `IT-070`, `UAT-01`, `UAT-05`, `TC-997`–`TC-999`):
//! two-handoff `Console` <-> `Hermes` (`ladon.exe mcp-serve` via `config.yaml`) workflow,
//! clause-edit apply + `ack` + agent evidence acceptance + `export report` / `export nema`
//! (`nema::parse_graph_edges` & `topo_batches`), and `UAT-05` 3-task conflict scheduling.

use anyhow::Result;
use async_trait::async_trait;
use ladon_explorer::{
    console::{Console, ConsoleOptions},
    doctask_flow::DocFlow,
    doctask_model::SourceKind,
    doctask_render::{Lang, Mode},
    doctask_service::{Caller, DocTaskService, Shown, TaskSpec},
    doctask_store::DocStore,
    engine::Engine,
    hermes::{CapturedOutput, ConsolePresence, ProcessRunner, SpawnSpec},
    nema, policy,
    winconsole::ConsoleKind,
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command as StdCommand, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;

fn ladon_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ladon"))
}

#[derive(Clone, Copy)]
struct RealConsolePresence;

impl ConsolePresence for RealConsolePresence {
    fn stdin_is_real(&self) -> bool {
        true
    }
    fn stdout_is_real(&self) -> bool {
        true
    }
    fn stderr_is_real(&self) -> bool {
        true
    }
    fn stdin_kind(&self) -> ConsoleKind {
        ConsoleKind::RealConsole
    }
    fn stdout_kind(&self) -> ConsoleKind {
        ConsoleKind::RealConsole
    }
    fn stderr_kind(&self) -> ConsoleKind {
        ConsoleKind::RealConsole
    }
}

struct ScriptReader {
    lines: VecDeque<String>,
}

impl ScriptReader {
    fn from_lines(lines: &[&str]) -> Self {
        Self {
            lines: lines.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl Read for ScriptReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl BufRead for ScriptReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Ok(&[])
    }
    fn consume(&mut self, _amt: usize) {}
    fn read_line(&mut self, buf: &mut String) -> io::Result<usize> {
        let Some(line) = self.lines.pop_front() else {
            return Ok(0);
        };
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

struct ConfigMcpClient {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: i64,
}

impl ConfigMcpClient {
    fn spawn_from_spec(spec: &SpawnSpec) -> Result<Self> {
        let (_, managed) = spec
            .env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("HERMES_MANAGED_DIR"))
            .expect("HERMES_MANAGED_DIR in child env");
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
        let payload = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{payload}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert!(self.stdout.read_line(&mut line).unwrap() > 0);
        serde_json::from_str(line.trim_end()).unwrap()
    }

    fn call_ok(&mut self, name: &str, arguments: Value) -> Value {
        let resp = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(resp.get("error").is_none(), "rpc error for {name}: {resp}");
        let inner: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(inner["ok"], json!(true), "tool {name} failed: {inner}");
        inner
    }

    fn shutdown(mut self) -> i32 {
        drop(self.stdin.take());
        self.child.wait().unwrap().code().unwrap_or(1)
    }
}

type TurnScript = Box<dyn Fn(&mut ConfigMcpClient) -> Result<()> + Send + Sync>;

struct ScriptedHermesRunner {
    turns: Mutex<VecDeque<TurnScript>>,
}

impl ScriptedHermesRunner {
    fn new(turns: Vec<TurnScript>) -> Self {
        Self {
            turns: Mutex::new(VecDeque::from(turns)),
        }
    }
}

#[async_trait]
impl ProcessRunner for ScriptedHermesRunner {
    async fn run_interactive(&self, spec: &SpawnSpec) -> Result<i32> {
        let script = self
            .turns
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted Hermes turn");
        let mut client = ConfigMcpClient::spawn_from_spec(spec)?;
        let _ = client.request("initialize", json!({"protocolVersion": "2025-11-25"}));
        script(&mut client)?;
        assert_eq!(client.shutdown(), 0, "mcp-serve must exit 0 on EOF");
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

fn base_test_env(settings_dir: &Path, bin_dir: &Path) -> Vec<(String, String)> {
    let mut env = vec![
        ("PATH".into(), bin_dir.to_string_lossy().into_owned()),
        ("PATHEXT".into(), ".COM;.EXE;.BAT;.CMD".into()),
        (
            "LADON_SETTINGS_DIR".into(),
            settings_dir.to_string_lossy().into_owned(),
        ),
        (
            "TEMP".into(),
            std::env::temp_dir().to_string_lossy().into_owned(),
        ),
        (
            "TMP".into(),
            std::env::temp_dir().to_string_lossy().into_owned(),
        ),
    ];
    for key in ["SystemRoot", "WINDIR", "SystemDrive", "COMSPEC"] {
        if let Some(v) = std::env::var_os(key) {
            env.push((key.into(), v.to_string_lossy().into_owned()));
        }
    }
    env
}

async fn init_spec_workspace() -> (TempDir, Engine, PathBuf, PathBuf, Vec<(String, String)>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join(".LADONignore"), "secret/**\n").unwrap();
    fs::write(
        root.join("docs").join("spec.md"),
        "# 1 Scope\nOld scope.\n\n# 2 Rules\nKeep rules.\n",
    )
    .unwrap();
    let engine = Engine::init(root).await.unwrap();
    engine
        .capture(&root.join("docs").join("spec.md"), "owner", "init")
        .await
        .unwrap();

    let settings_dir = root.join(".test_settings");
    let bin_dir = root.join(".test_bin");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let fake_cmd = bin_dir.join("hermes.cmd");
    fs::write(&fake_cmd, "@echo off\r\nexit /b 0\r\n").unwrap();
    let env = base_test_env(&settings_dir, &bin_dir);
    (tmp, engine, settings_dir, fake_cmd, env)
}

#[tokio::test]
async fn tc997_it070_uat01_owner_day_two_handoff_e2e() {
    let (tmp, engine, settings_dir, fake_cmd, env) = init_spec_workspace().await;

    // Three scripted Hermes turns using real `ladon.exe mcp-serve` processes:
    // Turn 1: find file, read clause, add shared note, propose T-1 (cannot see private note).
    let turn1: TurnScript = Box::new(|client| {
        let files = client.call_ok("doc_file_find", json!({"query": "spec.md"}));
        let file_ref = files["data"]["files"][0]["file_ref"]
            .as_str()
            .unwrap()
            .to_string();
        let clause = client.call_ok(
            "doc_clause_read",
            json!({"file_ref": file_ref, "section": "1"}),
        );
        assert!(clause["data"]["text"].as_str().unwrap().contains("Old scope."));
        client.call_ok(
            "doc_annotation_add",
            json!({
                "file_ref": file_ref,
                "section": "1",
                "text": "Agent observation on Scope",
            }),
        );
        let created = client.call_ok(
            "doc_task_create",
            json!({
                "file_ref": file_ref,
                "section": "1",
                "title": "Clarify scope boundary",
                "description": "Rewrite section 1 clearly",
            }),
        );
        let handle = created["data"]["handle"].as_str().unwrap().to_string();
        let card = client.call_ok("doc_task_get", json!({"task": handle}));
        let notes_json = serde_json::to_string(&card["data"]["annotations"]).unwrap();
        assert!(
            !notes_json.contains("OWNER_PRIVATE_ONLY"),
            "private note leaked to agent: {notes_json}"
        );
        Ok(())
    });

    // Turn 2 (`hermes resume`): list tasks, transition T-1 -> analysis, submit clause-edit plan.
    let turn2: TurnScript = Box::new(|client| {
        let files = client.call_ok("doc_file_find", json!({"query": "spec.md"}));
        let file_ref = files["data"]["files"][0]["file_ref"]
            .as_str()
            .unwrap()
            .to_string();
        let list = client.call_ok("doc_task_list", json!({}));
        let handle = list["data"]["tasks"][0]["task"].as_str().unwrap().to_string();
        client.call_ok(
            "doc_task_transition",
            json!({"task": handle, "to": "analysis", "reason": "Accepted by owner"}),
        );
        client.call_ok(
            "doc_plan_submit",
            json!({
                "task": handle,
                "summary": "Clarify Scope wording",
                "rationale": "Make scope explicit",
                "impact": "Section 1 only",
                "risk": "low",
                "options": ["minimal rewrite"],
                "edit_kind": "replace_section",
                "edit_file_ref": file_ref,
                "edit_section": "1",
                "edit_text": "# 1 Scope\nUpdated scope via Hermes.\n",
                "read_refs": [file_ref],
            }),
        );
        Ok(())
    });

    // Turn 3 (`hermes resume`): attach verification evidence and report work for owner review.
    let turn3: TurnScript = Box::new(|client| {
        client.call_ok(
            "doc_evidence_add",
            json!({
                "task": "T-1",
                "kind": "test_run",
                "result": "pass",
                "summary": "All verification checks passed",
                "ref": "ci#997",
            }),
        );
        client.call_ok(
            "doc_task_transition",
            json!({
                "task": "T-1",
                "to": "verification",
                "reason": "Ready for owner acceptance",
            }),
        );
        Ok(())
    });

    let runner = ScriptedHermesRunner::new(vec![turn1, turn2, turn3]);
    let day_json = tmp.path().join(".ladon").join("exports").join("day.json");
    let day_nema = tmp.path().join(".ladon").join("exports").join("day.nema");
    let export_json_cmd = format!("export report --format json --out \"{}\"", day_json.display());
    let export_nema_cmd = format!("export nema --out \"{}\"", day_nema.display());
    let reader = ScriptReader::from_lines(&[
        "基线 add docs/spec.md",
        "y",
        "批注 docs/spec.md 1 \"OWNER_PRIVATE_ONLY\" --private",
        "hermes",
        "inbox",
        "p", // adopt T-1
        "hermes resume",
        "inbox",
        "a", // approve T-1
        "T-1",
        "apply T-1",
        "T-1",
        "anchors --check",
        "ack T-1",
        "y",
        "hermes resume",
        "inbox",
        "e", // accept agent evidence & close T-1
        "trace T-1",
        "verify",
        export_json_cmd.as_str(),
        export_nema_cmd.as_str(),
        "exit",
    ]);

    let writer = SharedWriter::default();
    let mut console = Console::new(
        &engine,
        reader,
        writer.clone(),
        &RealConsolePresence,
        &runner,
        ConsoleOptions {
            lang: Lang::Zh,
            mode: Mode::Plain,
            actor: "alice".into(),
            cli_hermes: Some(fake_cmd),
            settings_dir_override: Some(settings_dir),
            ladon_exe_override: Some(ladon_bin()),
            env_override: Some(env),
            hermes_yes: true,
            no_color: true,
            ..ConsoleOptions::default()
        },
    );
    assert_eq!(console.run().await.unwrap(), 0, "out={}", writer.text());

    let spec_disk = fs::read_to_string(tmp.path().join("docs").join("spec.md")).unwrap();
    assert_eq!(
        spec_disk,
        "# 1 Scope\nUpdated scope via Hermes.\n# 2 Rules\nKeep rules.\n"
    );

    let report_json: Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(".ladon").join("exports").join("day.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report_json["tasks"][0]["status"], "done");
    assert!(!report_json.to_string().contains("OWNER_PRIVATE_ONLY"));

    let nema_text =
        fs::read_to_string(tmp.path().join(".ladon").join("exports").join("day.nema")).unwrap();
    let edges = nema::parse_graph_edges(&nema_text).expect("exported .nema parses cleanly");
    let nodes: Vec<String> = nema_text
        .lines()
        .filter(|line| !line.starts_with(' ') && !line.is_empty())
        .filter_map(|line| {
            let token = line.split(' ').next()?;
            if token.contains('>') || token.contains('<') || token.contains('=') {
                None
            } else {
                Some(token.to_string())
            }
        })
        .collect::<std::collections::BTreeSet<String>>()
        .into_iter()
        .collect();
    let batches = nema::topo_batches(&nodes, &edges).expect("topo_batches works");
    assert!(!batches.is_empty());
}

#[tokio::test]
async fn tc998_uat05_three_task_conflict_and_dependency_schedule() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join(".LADONignore"), "").unwrap();
    fs::write(root.join("docs").join("a.md"), "# 1 A1\nbody1\n# 2 A2\nbody2\n").unwrap();
    fs::write(root.join("docs").join("b.md"), "# 1 B1\nbodyb\n").unwrap();

    let engine = Engine::init(root).await.unwrap();
    let cap_a = engine
        .capture(&root.join("docs").join("a.md"), "owner", "init")
        .await
        .unwrap();
    let cap_b = engine
        .capture(&root.join("docs").join("b.md"), "owner", "init")
        .await
        .unwrap();
    let caller = Caller::human("owner", SourceKind::Cli);
    let svc = DocTaskService::open(&engine, caller.clone()).await.unwrap();
    for (fid, content) in [
        (&cap_a.file_id, "# 1 A1\nbody1\n# 2 A2\nbody2\n"),
        (&cap_b.file_id, "# 1 B1\nbodyb\n"),
    ] {
        let ver = engine.store.latest_version(fid).await.unwrap().unwrap();
        let _ = content;
        svc.register_baseline(
            fid,
            Some(ver.number),
            "base",
            &Shown {
                version_id: ver.id,
                hash: ver.content_hash,
            },
        )
        .await
        .unwrap();
    }

    let t1 = svc
        .create_task("docs/a.md", "1", &TaskSpec::new("A sec 1"))
        .await
        .unwrap();
    let t2 = svc
        .create_task("docs/a.md", "2", &TaskSpec::new("A sec 2"))
        .await
        .unwrap();
    let t3 = svc
        .create_task("docs/b.md", "1", &TaskSpec::new("B sec 1"))
        .await
        .unwrap();
    let flow = DocFlow::open(&engine, caller)
        .await
        .unwrap()
        .with_edit_support(Box::new(ladon_explorer::doctask_plan::DocEditSupport::new(&engine)));
    flow.start_analysis(&t1.handle).await.unwrap();
    flow.start_analysis(&t2.handle).await.unwrap();
    flow.start_analysis(&t3.handle).await.unwrap();
    flow.submit_plan(
        &t1.handle,
        &ladon_explorer::doctask_flow::PlanSpec {
            summary: "Edit A1".into(),
            rationale: "".into(),
            impact: "".into(),
            risk: "low".into(),
            options: vec![],
            edit: Some(ladon_explorer::doctask_flow::EditSpec {
                file_ref: "docs/a.md".into(),
                section: "1".into(),
                kind: "replace_section".into(),
                new_text: "# 1 A1
body1 updated
".into(),
            }),
        },
    )
    .await
    .unwrap();
    flow.submit_plan(
        &t2.handle,
        &ladon_explorer::doctask_flow::PlanSpec {
            summary: "Edit A2".into(),
            rationale: "".into(),
            impact: "".into(),
            risk: "low".into(),
            options: vec![],
            edit: Some(ladon_explorer::doctask_flow::EditSpec {
                file_ref: "docs/a.md".into(),
                section: "2".into(),
                kind: "replace_section".into(),
                new_text: "# 2 A2
body2 updated
".into(),
            }),
        },
    )
    .await
    .unwrap();
    flow.add_dependency(&t3.handle, &t1.handle).await.unwrap();

    let sched = flow.schedule().await.unwrap();
    assert!(!sched.schedule.conflicts.is_empty(), "a.md tasks conflict");
    assert!(sched
        .schedule
        .conflicts
        .iter()
        .any(|g| g.tasks.contains(&t1.handle) && g.tasks.contains(&t2.handle)));
    assert!(sched.schedule.batches.len() >= 2, "T-3 depends on T-1 so >=2 batches");
    let pos_t1 = sched
        .schedule
        .batches
        .iter()
        .position(|b| b.iter().any(|x| x == &t1.handle))
        .unwrap();
    let pos_t3 = sched
        .schedule
        .batches
        .iter()
        .position(|b| b.iter().any(|x| x == &t3.handle))
        .unwrap();
    assert!(pos_t1 < pos_t3);
}

#[tokio::test]
async fn tc999_audit_exports_respect_visibility_and_sensitivity_boundaries() {
    let (tmp, engine, _, _, _) = init_spec_workspace().await;
    let secret = tmp.path().join("secret").join("top.md");
    fs::create_dir_all(secret.parent().unwrap()).unwrap();
    fs::write(&secret, "# 1 Top\nTOP_SECRET_VALUE\n").unwrap();
    engine.capture(&secret, "owner", "secret").await.unwrap();
    policy::add_sensitive(&engine.root, Path::new("secret/top.md")).unwrap();
    engine.reload_policy().unwrap();

    let caller = Caller::human("alice", SourceKind::Cli);
    let svc = DocTaskService::open(&engine, caller.clone()).await.unwrap();
    let ver = engine
        .store
        .latest_version(&engine.file_by_path("docs/spec.md").await.unwrap().id)
        .await
        .unwrap()
        .unwrap();
    svc.register_baseline(
        "docs/spec.md",
        Some(ver.number),
        "base",
        &Shown {
            version_id: ver.id,
            hash: ver.content_hash,
        },
    )
    .await
    .unwrap();
    svc.create_task("docs/spec.md", "1", &TaskSpec::new("Visible Task"))
        .await
        .unwrap();

    let mut priv_task = TaskSpec::new("SECRET_LOCAL_TASK");
    priv_task.private = true;
    svc.create_task("docs/spec.md", "2", &priv_task)
        .await
        .unwrap();

    let def_md_path = tmp.path().join(".ladon").join("exports").join("default.md");
    let loc_md_path = tmp.path().join(".ladon").join("exports").join("with_local.md");
    let cmd_def = format!("export report --format md --out \"{}\"", def_md_path.display());
    let cmd_loc = format!(
        "export report --format md --include-local-only --out \"{}\"",
        loc_md_path.display()
    );
    let reader = ScriptReader::from_lines(&[
        cmd_def.as_str(),
        cmd_loc.as_str(),
        "exit",
    ]);
    let writer = SharedWriter::default();
    let runner = ScriptedHermesRunner::new(vec![]);
    let mut console = Console::new(
        &engine,
        reader,
        writer.clone(),
        &RealConsolePresence,
        &runner,
        ConsoleOptions {
            lang: Lang::En,
            mode: Mode::Plain,
            actor: "alice".into(),
            no_color: true,
            ..ConsoleOptions::default()
        },
    );
    assert_eq!(console.run().await.unwrap(), 0, "out={}", writer.text());

    let default_md =
        fs::read_to_string(tmp.path().join(".ladon").join("exports").join("default.md")).unwrap();
    assert!(default_md.contains("Visible Task"));
    assert!(!default_md.contains("SECRET_LOCAL_TASK"));
    assert!(!default_md.contains("TOP_SECRET_VALUE"));

    let with_local =
        fs::read_to_string(tmp.path().join(".ladon").join("exports").join("with_local.md"))
            .unwrap();
    assert!(with_local.contains("SECRET_LOCAL_TASK"));
    let _ = DocStore::new(engine.store.clone());
}
