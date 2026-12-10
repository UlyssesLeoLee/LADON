//! Binary & `NFR-044` warm-workspace console startup tests (`WP17`, `TC-994`, `NFR-044`).

use ladon_explorer::{
    doctask_flow::DocFlow,
    doctask_model::{ActorKind, SourceKind},
    doctask_service::{Caller, DocTaskService, TaskSpec},
    doctask_store::{DocStore, NewEvent, StepEvent},
    engine::Engine,
};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

fn ladon_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ladon"))
}

#[tokio::test]
async fn tc994_nfr044_warm_workspace_console_startup_within_ci_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let engine = Engine::init(root).await.unwrap();

    // Build NFR-044 fixture: 200 tracked files, 100 tasks across 30 anchors, >=1000 chain events.
    fs::create_dir_all(root.join("docs")).unwrap();
    for i in 0..200 {
        let p = root.join("docs").join(format!("doc_{i:03}.md"));
        fs::write(
            &p,
            format!("# 1 Scope\nScope clause for file {i}.\n\n# 2 Rules\nRules clause for file {i}.\n"),
        )
        .unwrap();
    }
    let scanned = engine.scan("human").await.unwrap();
    assert_eq!(scanned.len(), 200);

    let caller = Caller::human("owner", SourceKind::Cli);
    let svc = DocTaskService::open(&engine, caller.clone()).await.unwrap();
    // Register baselines on 15 files (2 sections each = 30 anchors).
    for i in 0..15 {
        let rel = format!("docs/doc_{i:03}.md");
        let rec = engine.file_by_path(&rel).await.unwrap();
        let ver = engine.store.latest_version(&rec.id).await.unwrap().unwrap();
        let shown = ladon_explorer::doctask_service::Shown {
            version_id: ver.id.clone(),
            hash: ver.content_hash.clone(),
        };
        svc.register_baseline(&rel, Some(ver.number), "nfr044", &shown)
            .await
            .unwrap();
    }

    // Create 30 real tasks across all 30 anchors, then batch-insert remaining 70 tasks cleanly.
    for idx in 0..30 {
        let f = idx % 15;
        let sec = if (idx / 15) % 2 == 0 { "1" } else { "2" };
        let rel = format!("docs/doc_{f:03}.md");
        let mut spec = TaskSpec::new(&format!("Fixture Task {idx:03}"));
        spec.priority = ((idx % 3) + 1) as i64;
        svc.create_task(&rel, sec, &spec).await.unwrap();
    }

    let flow = DocFlow::open(&engine, caller.clone()).await.unwrap();
    for t in 1..=5 {
        flow.start_analysis(&format!("T-{t}")).await.unwrap();
    }
    let ds = DocStore::new(engine.store.clone());
    let base_tasks = ds.tasks().await.unwrap();
    assert_eq!(base_tasks.len(), 30);
    let now_iso = chrono::Utc::now().to_rfc3339();
    let mut tids = Vec::with_capacity(70);
    for idx in 30..100usize {
        tids.push((idx, Uuid::new_v4().to_string()));
    }
    drop(flow);
    drop(svc);
    drop(ds);
    drop(engine);
    {
        let db = turso::Builder::new_local(root.join(".ladon").join("meta.turso").to_str().unwrap())
            .build()
            .await
            .unwrap();
        let conn = db.connect().unwrap();
        conn.execute("BEGIN IMMEDIATE", ()).await.unwrap();
        for (idx, tid) in &tids {
            let tmpl = &base_tasks[idx % 30];
            let status = if *idx < 50 { "analysis" } else { "open" };
            conn.execute(
                "INSERT INTO doc_tasks (id, file_id, anchor_section, base_version_id, title, status, description, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', ?7)",
                turso::params![
                    tid.as_str(),
                    tmpl.file_id.as_str(),
                    tmpl.anchor_section.as_str(),
                    tmpl.base_version_id.as_str(),
                    format!("Fixture Task {idx:03}"),
                    status,
                    now_iso.as_str(),
                ],
            )
            .await
            .unwrap();
        }
        conn.execute("COMMIT", ()).await.unwrap();
    }
    let engine = Engine::open(root).await.unwrap();
    let ds = DocStore::new(engine.store.clone());
    let mut batch_writes = Vec::new();
    let mut batch_events = Vec::new();
    for (idx, tid) in tids {
        let tmpl = &base_tasks[idx % 30];
        let tno = (idx + 1) as i64;
        let status = if idx < 50 { "analysis" } else { "open" };
        batch_writes.push(ladon_explorer::doctask_store::RowWrite::Insert {
            table: "doc_task_meta",
            values: vec![
                ("task_id", tid.clone().into()),
                ("task_no", tno.into()),
                ("anchor_id", tmpl.anchor_id.clone().into()),
                ("owner", "".into()),
                ("priority", (((idx % 3) + 1) as i64).into()),
                ("proposal_state", "accepted".into()),
                ("visibility", "shared".into()),
                ("source_kind", "cli".into()),
                ("created_by", "owner".into()),
                ("created_by_kind", "human".into()),
                ("updated_at", now_iso.clone().into()),
            ],
        });
        batch_events.push(StepEvent {
            id: Uuid::new_v4().to_string(),
            event: NewEvent {
                task_id: tid,
                file_id: tmpl.file_id.clone(),
                subject_kind: "task".into(),
                subject_id: format!("T-{tno}"),
                kind: "dt.task.created".into(),
                from_status: String::new(),
                to_status: status.into(),
                actor: "owner".into(),
                actor_kind: ActorKind::Human,
                session: String::new(),
                claimed_session: String::new(),
                payload_json: "{}".into(),
            },
        });
    }
    ds.commit_step(None, &batch_writes, &batch_events).await.unwrap();
    let current_events = ds.events().await.unwrap().len();
    if current_events < 1000 {
        let needed = 1000 - current_events;
        let batch: Vec<StepEvent> = (0..needed)
            .map(|k| StepEvent {
                id: Uuid::new_v4().to_string(),
                event: NewEvent {
                    task_id: String::new(),
                    file_id: String::new(),
                    subject_kind: "task".into(),
                    subject_id: format!("fixture-{k}"),
                    kind: "dt.note.benchmark".into(),
                    from_status: String::new(),
                    to_status: String::new(),
                    actor: "human".into(),
                    actor_kind: ActorKind::Human,
                    session: String::new(),
                    claimed_session: String::new(),
                    payload_json: "{\"nfr\":44}".into(),
                },
            })
            .collect();
        for chunk in batch.chunks(100) {
            ds.commit_step(None, &[], chunk).await.unwrap();
        }
    }
    assert_eq!(ds.tasks().await.unwrap().len(), 100);
    assert!(ds.events().await.unwrap().len() >= 1000);
    drop(ds);
    drop(engine);

    // Measure warm-workspace binary console startup until prompt/EOF exit (`NFR-044` CI limit <= 10s).
    let start = Instant::now();
    let out = Command::new(ladon_bin())
        .args(["--root", root.to_str().unwrap(), "console"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn ladon console");
    let elapsed = start.elapsed();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "console failed: status={:?}, stderr={stderr}",
        out.status
    );
    assert!(stdout.contains("200"), "banner must report 200 tracked files: {stdout}");
    println!(
        "NFR-044 measured cold-process warm-workspace startup: {:.3}s",
        elapsed.as_secs_f64()
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "NFR-044 CI budget exceeded: {:?}",
        elapsed
    );
}
