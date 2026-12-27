//! Concurrency of the document-task store.
//!
//! Cross-process (WP13, IT-069): the test process writes annotations through the owner service
//! while `ladon mcp-serve` in a child process reads and writes through the MCP tools. Each side
//! pauses 10 to 30 milliseconds between store calls. A busy reply is retried, every write
//! succeeds, and the event chain verifies afterwards.
//!
//! Stale snapshots (IT-049, design 57 4.2): a step is prepared from one read, a second handle on
//! the same database changes the state, and the prepared step is then committed. Each prepared
//! step carries the preconditions or compare-and-set filters its flow operation commits with, so
//! the commit fails with the guard's error code and leaves rows and chain unchanged.
#[path = "support/mcp_stub.rs"]
mod mcp_stub;

use ladon_explorer::{
    doctask_flow::{DocFlow, PlanSpec},
    doctask_model::{task_edit_hash, DocError, ErrorCode, PlanStatus, SourceKind, Visibility},
    doctask_service::{Caller, DocTaskService, Shown, TaskEdit, TaskSpec},
    doctask_store::{DocStore, NewEvent, Precondition, RowWrite, StatusChange, StepEvent},
    engine::Engine,
};
use mcp_stub::{envelope, Stub};
use serde_json::json;
use std::{fs, path::Path, time::Duration};
use turso::Value;

const LAUNCH: &str = "20261125-101010-ab";
const ROUNDS: u64 = 12;

/// A pause of 10 to 30 milliseconds that varies with the round.
fn pause(round: u64) {
    std::thread::sleep(Duration::from_millis(10 + (round * 7) % 21));
}

#[tokio::test]
async fn it_069_cross_process_reads_and_writes_all_succeed() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let engine = Engine::init(tmp.path()).await.expect("workspace");
    fs::write(
        tmp.path().join("a.md"),
        "# 1 Scope\nThe scope text.\n\n# 2 Rules\nThe rule text.\n",
    )
    .expect("write a.md");
    let captured = engine
        .capture(&tmp.path().join("a.md"), "human", "test")
        .await
        .expect("capture");
    let version_id = captured.version_id.expect("capture records a version");
    let content_hash = engine
        .store
        .version(&version_id)
        .await
        .expect("version lookup")
        .expect("the captured version exists")
        .content_hash;
    let owner = Caller::human("owner", SourceKind::Cli);
    let service = DocTaskService::open(&engine, owner.clone())
        .await
        .expect("owner service");
    service
        .register_baseline(
            &captured.file_id,
            None,
            "",
            &Shown {
                version_id,
                hash: content_hash,
            },
        )
        .await
        .expect("baseline registered");
    let file_ref = service
        .resolve_file("a.md")
        .await
        .expect("a.md is tracked")
        .id;

    let mut stub = Stub::spawn(tmp.path(), LAUNCH, None);
    let init = stub.request("initialize", json!({"protocolVersion": "2025-11-25"}));
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");

    for round in 0..ROUNDS {
        let mut last_error = String::new();
        let mut written = false;
        for _ in 0..6 {
            match service
                .add_annotation("a.md", "1", &format!("owner note {round}"), "", "", false)
                .await
            {
                Ok(_) => {
                    written = true;
                    break;
                }
                Err(err) => last_error = format!("{err:#}"),
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(written, "owner write {round} succeeds: {last_error}");
        pause(round);

        let mut agent_written = false;
        for _ in 0..6 {
            let reply = envelope(&stub.call(
                "doc_annotation_add",
                json!({"file_ref": file_ref, "section": "1", "text": format!("agent note {round}")}),
            ));
            if reply["ok"] == true {
                agent_written = true;
                break;
            }
            assert_eq!(reply["code"], "E_STORE_BUSY", "{reply}");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(agent_written, "agent write {round} succeeds");
        pause(round + 1);

        let listed = envelope(&stub.call("doc_task_list", json!({})));
        assert_eq!(listed["ok"], true, "{listed}");
        pause(round + 2);
    }

    let (status, _) = stub.close();
    assert!(status.is_some_and(|status| status.success()));
    let flow = DocFlow::open(&engine, owner).await.expect("owner flow");
    let report = flow.verify(None).await.expect("verification runs");
    assert!(
        report.ok,
        "the event chain verifies after the concurrent run"
    );
}

/// Writes `name` with `text` under the engine root, records it, and returns the file and version ids.
async fn write_capture(e: &Engine, root: &Path, name: &str, text: &str) -> (String, String) {
    fs::write(root.join(name), text).unwrap();
    let r = e.capture(&root.join(name), "human", "test").await.unwrap();
    (r.file_id, r.version_id.unwrap())
}

fn owner() -> Caller {
    Caller::human("owner", SourceKind::Cli)
}

/// A library with `a.md` under a baseline, and two tasks on it. Returns the handles.
async fn library() -> (tempfile::TempDir, Engine, String, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let e = Engine::init(tmp.path()).await.unwrap();
    let (file_id, v1) = write_capture(&e, tmp.path(), "a.md", "# A\nbody\n").await;
    let hash = e.store.version(&v1).await.unwrap().unwrap().content_hash;
    let svc = DocTaskService::open(&e, owner()).await.unwrap();
    svc.register_baseline(
        &file_id,
        None,
        "",
        &Shown {
            version_id: v1,
            hash,
        },
    )
    .await
    .unwrap();
    let t1 = svc
        .create_task(&file_id, "key:H1:A#1", &TaskSpec::new("first"))
        .await
        .unwrap()
        .handle;
    let t2 = svc
        .create_task(&file_id, "key:H1:A#1", &TaskSpec::new("second"))
        .await
        .unwrap()
        .handle;
    drop(svc);
    (tmp, e, file_id, t1, t2)
}

fn plan(summary: &str) -> PlanSpec {
    PlanSpec {
        summary: summary.to_string(),
        rationale: "why".to_string(),
        impact: "none".to_string(),
        ..PlanSpec::default()
    }
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// A governance event of the test, with a fresh identifier.
fn event(task_id: &str, file_id: &str, kind: &str) -> StepEvent {
    StepEvent {
        id: uuid::Uuid::new_v4().to_string(),
        event: NewEvent {
            task_id: task_id.to_string(),
            file_id: file_id.to_string(),
            subject_kind: "task".to_string(),
            subject_id: task_id.to_string(),
            kind: kind.to_string(),
            from_status: String::new(),
            to_status: String::new(),
            actor: "owner".to_string(),
            actor_kind: ladon_explorer::doctask_model::ActorKind::Human,
            session: String::new(),
            claimed_session: String::new(),
            payload_json: "{}".to_string(),
        },
    }
}

fn code_of<T>(result: anyhow::Result<T>) -> ErrorCode {
    match result {
        Ok(_) => panic!("expected a DocError, the call succeeded"),
        Err(err) => err.downcast::<DocError>().expect("a DocError").code,
    }
}

/// `(id, status)` of the task with the handle.
async fn task(ds: &DocStore, handle: &str) -> (String, String) {
    let number: i64 = handle.trim_start_matches("T-").parse().unwrap();
    let row = ds
        .tasks()
        .await
        .unwrap()
        .into_iter()
        .find(|task| task.task_no == number)
        .unwrap();
    (row.id, row.status)
}

async fn plan_status(ds: &DocStore, plan_id: &str) -> PlanStatus {
    ds.plans()
        .await
        .unwrap()
        .into_iter()
        .find(|plan| plan.id == plan_id)
        .unwrap()
        .status
}

/// Brings the task to `working` with an approved analysis-only plan. Returns the plan id.
async fn to_working(flow: &DocFlow<'_>, handle: &str) -> String {
    flow.start_analysis(handle).await.unwrap();
    let submitted = flow.submit_plan(handle, &plan("p")).await.unwrap();
    flow.approve(handle, &submitted.plan_hash, None, "")
        .await
        .unwrap();
    submitted.id
}

/// Moves the plan from `approved` to `applying` through its own handle, as `doc apply` step A1.
async fn flip_to_applying(ds: &DocStore, task_id: &str, file_id: &str, plan_id: &str) {
    let writes = [RowWrite::UpdateOneWhere {
        table: "doc_task_plans",
        filters: vec![
            ("id", text(plan_id)),
            ("status", text(PlanStatus::Approved.as_str())),
        ],
        values: vec![("status", text(PlanStatus::Applying.as_str()))],
    }];
    ds.commit_step(None, &writes, &[event(task_id, file_id, "dt.commit.started")])
        .await
        .unwrap();
}

/// The cancel prepared before `doc apply` flipped the plan to `applying` is refused at commit with
/// the T9 guard's `E_GUARD_FAILED`; without the in-transaction check it would cancel a task whose
/// file write is in flight.
#[tokio::test]
async fn it_049_stale_cancel_refuses_a_plan_that_started_applying() {
    let (_tmp, e, file_id, t1, _) = library().await;
    let flow = DocFlow::open(&e, owner()).await.unwrap();
    let plan_id = to_working(&flow, &t1).await;
    let first = DocStore::new(e.store.clone());
    let second = DocStore::new(e.store.clone());
    let (task_id, status) = task(&first, &t1).await;
    assert_eq!(status, "working");

    // Prepared from the read above, as `cancel` builds it.
    let change = StatusChange {
        task_id: task_id.clone(),
        from: ladon_explorer::doctask_model::TaskState::Working,
        to: ladon_explorer::doctask_model::TaskState::Cancelled,
    };
    let writes = [RowWrite::UpdateWhere {
        table: "doc_task_plans",
        filters: vec![
            ("task_id", text(&task_id)),
            ("status", text(PlanStatus::Approved.as_str())),
        ],
        values: vec![("status", text(PlanStatus::Superseded.as_str()))],
    }];
    let conditions = [Precondition::NoApplyingPlan {
        task_id: task_id.clone(),
    }];

    flip_to_applying(&second, &task_id, &file_id, &plan_id).await;
    let events = first.events().await.unwrap().len();
    let result = first
        .commit_step_checked(
            Some(&change),
            &conditions,
            &writes,
            &[event(&task_id, &file_id, "dt.task.transitioned")],
        )
        .await;
    assert_eq!(code_of(result), ErrorCode::GuardFailed);
    assert_eq!(task(&first, &t1).await.1, "working");
    assert_eq!(plan_status(&first, &plan_id).await, PlanStatus::Applying);
    assert_eq!(first.events().await.unwrap().len(), events);
    assert_eq!(first.verify_chain().await.unwrap(), None);

    // The flow operations refuse the same state with the same code.
    assert_eq!(code_of(flow.cancel(&t1, "stop").await), ErrorCode::GuardFailed);
    assert_eq!(code_of(flow.rework(&t1, "again").await), ErrorCode::GuardFailed);
}

/// Two dependency additions prepared on the same snapshot cannot close a cycle together: the
/// second commit re-runs the cycle check on the stored edges and fails with `E_DEP_CYCLE`.
#[tokio::test]
async fn it_049_stale_dependency_addition_cannot_close_a_cycle() {
    let (_tmp, e, file_id, t1, t2) = library().await;
    let first = DocStore::new(e.store.clone());
    let (a, _) = task(&first, &t1).await;
    let (b, _) = task(&first, &t2).await;
    assert!(first.dependency_edges().await.unwrap().is_empty());

    // T-1 depends on T-2, prepared while no edge exists.
    let writes = [RowWrite::Insert {
        table: "doc_task_deps",
        values: vec![
            ("task_id", text(&a)),
            ("depends_on", text(&b)),
            ("created_by", text("owner")),
            ("created_at", text("2026-01-01T00:00:00Z")),
        ],
    }];
    let conditions = [Precondition::NoDependencyPath {
        from: b.clone(),
        to: a.clone(),
    }];

    // Meanwhile T-2 gains a dependency on T-1 through the flow of a second handle.
    let other = DocFlow::open(&e, owner()).await.unwrap();
    other.add_dependency(&t2, &t1).await.unwrap();
    let events = first.events().await.unwrap().len();
    let result = first
        .commit_step_checked(
            None,
            &conditions,
            &writes,
            &[event(&a, &file_id, "dt.dep.added")],
        )
        .await;
    assert_eq!(code_of(result), ErrorCode::DepCycle);
    assert_eq!(
        first.dependency_edges().await.unwrap(),
        vec![(b.clone(), a.clone())]
    );
    assert_eq!(first.events().await.unwrap().len(), events);
    assert_eq!(code_of(other.add_dependency(&t1, &t2).await), ErrorCode::DepCycle);
}

/// Approval ABA: the plan the approver read is rejected and a new plan is submitted, so the task
/// is back in `approval`. The task CAS alone would pass; the plan filter on `submitted` fails the
/// stale approval with `E_CONFLICT` and the rejected plan stays rejected.
#[tokio::test]
async fn it_049_stale_approval_of_a_replaced_plan_conflicts() {
    let (_tmp, e, file_id, t1, _) = library().await;
    let flow = DocFlow::open(&e, owner()).await.unwrap();
    flow.start_analysis(&t1).await.unwrap();
    let old_plan = flow.submit_plan(&t1, &plan("old")).await.unwrap();
    let first = DocStore::new(e.store.clone());
    let (task_id, _) = task(&first, &t1).await;

    // Prepared from the read above, as `approve` builds it.
    let change = StatusChange {
        task_id: task_id.clone(),
        from: ladon_explorer::doctask_model::TaskState::Approval,
        to: ladon_explorer::doctask_model::TaskState::Working,
    };
    let writes = [RowWrite::UpdateOneWhere {
        table: "doc_task_plans",
        filters: vec![
            ("id", text(&old_plan.id)),
            ("status", text(PlanStatus::Submitted.as_str())),
        ],
        values: vec![("status", text(PlanStatus::Approved.as_str()))],
    }];

    let other = DocFlow::open(&e, owner()).await.unwrap();
    other.reject(&t1, "no").await.unwrap();
    let new_plan = other.submit_plan(&t1, &plan("new")).await.unwrap();
    let events = first.events().await.unwrap().len();
    let result = first
        .commit_step(
            Some(&change),
            &writes,
            &[event(&task_id, &file_id, "dt.task.transitioned")],
        )
        .await;
    assert_eq!(code_of(result), ErrorCode::Conflict);
    assert_eq!(task(&first, &t1).await.1, "approval");
    assert_eq!(plan_status(&first, &old_plan.id).await, PlanStatus::Rejected);
    assert_eq!(plan_status(&first, &new_plan.id).await, PlanStatus::Submitted);
    assert_eq!(first.events().await.unwrap().len(), events);

    // The approver's shown hash no longer matches the latest plan.
    assert_eq!(
        code_of(flow.approve(&t1, &old_plan.plan_hash, None, "").await),
        ErrorCode::StaleSubject
    );
}

/// Two confirmations of different moves of the same old file: the second fails inside its
/// transaction with the uniqueness guard's `E_GUARD_FAILED`, and a decided row cannot be decided
/// again.
#[tokio::test]
async fn it_049_stale_lineage_confirmations_keep_one_successor() {
    let tmp = tempfile::tempdir().unwrap();
    let e = Engine::init(tmp.path()).await.unwrap();
    let (old, _) = write_capture(&e, tmp.path(), "old.md", "# O\nbody\n").await;
    let (new_a, _) = write_capture(&e, tmp.path(), "new_a.md", "# A\nbody\n").await;
    let (new_b, _) = write_capture(&e, tmp.path(), "new_b.md", "# B\nbody\n").await;
    e.store.ensure_schema(false).await.unwrap();
    let ds = DocStore::new(e.store.clone());
    ds.backfill_if_needed().await.unwrap();
    for (id, new) in [("row-a", &new_a), ("row-b", &new_b)] {
        let writes = [RowWrite::Insert {
            table: "doc_file_lineage",
            values: vec![
                ("id", text(id)),
                ("old_file_id", text(&old)),
                ("new_file_id", text(new)),
                ("evidence", text("same_hash")),
                ("score_permille", Value::Integer(1000)),
                ("state", text("proposed")),
                ("decided_by", text("")),
                ("decided_at", Value::Null),
                ("created_at", text("2026-01-01T00:00:00Z")),
            ],
        }];
        ds.commit_step(None, &writes, &[event("", &old, "dt.lineage.proposed")])
            .await
            .unwrap();
    }
    let confirm = |id: &'static str| {
        (
            [
                Precondition::RowExists {
                    table: "doc_file_lineage",
                    filters: vec![("id", text(id)), ("state", text("proposed"))],
                    code: ErrorCode::GuardFailed,
                    message: "谱系候选不是待确认状态",
                    hint: "只能确认待确认的候选",
                },
                Precondition::LineageNotConfirmed {
                    old_file_id: old.clone(),
                },
            ],
            [RowWrite::Update {
                table: "doc_file_lineage",
                key: "id",
                key_value: text(id),
                values: vec![("state", text("confirmed"))],
            }],
        )
    };
    // Both confirmations are prepared while both rows are proposed.
    let (cond_a, writes_a) = confirm("row-a");
    let (cond_b, writes_b) = confirm("row-b");
    let second = DocStore::new(e.store.clone());
    second
        .commit_step_checked(None, &cond_a, &writes_a, &[event("", &old, "dt.lineage.confirmed")])
        .await
        .unwrap();
    let events = ds.events().await.unwrap().len();
    let result = ds
        .commit_step_checked(None, &cond_b, &writes_b, &[event("", &old, "dt.lineage.confirmed")])
        .await;
    assert_eq!(code_of(result), ErrorCode::GuardFailed);
    let again = ds
        .commit_step_checked(None, &cond_a, &writes_a, &[event("", &old, "dt.lineage.confirmed")])
        .await;
    assert_eq!(code_of(again), ErrorCode::GuardFailed);
    let states: Vec<(String, String)> = ds
        .lineage()
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.id, row.state))
        .collect();
    assert!(states.contains(&("row-a".to_string(), "confirmed".to_string())));
    assert!(states.contains(&("row-b".to_string(), "proposed".to_string())));
    assert_eq!(ds.events().await.unwrap().len(), events);
}

/// An owner decision on an anchor prepared from one read fails with `E_STALE_SUBJECT` when the
/// anchor's state changed before the commit.
#[tokio::test]
async fn it_049_stale_anchor_decision_is_refused() {
    let (_tmp, e, file_id, _, _) = library().await;
    let ds = DocStore::new(e.store.clone());
    let anchor = ds
        .anchors()
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("the tasks have an anchor");
    let condition = [Precondition::RowExists {
        table: "doc_anchors",
        filters: vec![
            ("id", text(&anchor.id)),
            ("state", text(&anchor.state)),
            ("current_version_id", text(&anchor.current_version_id)),
            ("current_key", text(&anchor.current_key)),
            ("current_hash", text(&anchor.current_hash)),
        ],
        code: ErrorCode::StaleSubject,
        message: "展示后主体已变化",
        hint: "重新展示后再确认",
    }];
    let writes = [RowWrite::Update {
        table: "doc_anchors",
        key: "id",
        key_value: text(&anchor.id),
        values: vec![("reviewed_version_id", text(&anchor.current_version_id))],
    }];
    let other = DocStore::new(e.store.clone());
    other
        .commit_step(
            None,
            &[RowWrite::Update {
                table: "doc_anchors",
                key: "id",
                key_value: text(&anchor.id),
                values: vec![("state", text("needs_review"))],
            }],
            &[event("", &file_id, "dt.anchor.reconciled")],
        )
        .await
        .unwrap();
    let result = ds
        .commit_step_checked(None, &condition, &writes, &[event("", &file_id, "dt.anchor.acknowledged")])
        .await;
    assert_eq!(code_of(result), ErrorCode::StaleSubject);
}

/// The edit hash covers owner and visibility, and it is compared inside the write transaction:
/// an edit prepared before another handle changed the visibility fails with `E_STALE_SUBJECT`.
#[tokio::test]
async fn it_049_stale_task_edit_hash_covers_owner_and_visibility() {
    let (_tmp, e, file_id, t1, _) = library().await;
    let svc = DocTaskService::open(&e, owner()).await.unwrap();
    let card = svc.show_task(&t1).await.unwrap().task;
    let shown = task_edit_hash(
        &card.title,
        &card.description,
        &card.anchor_id,
        card.priority,
        &card.owner,
        &card.visibility,
        &[],
    );
    let other_visibility = if card.visibility == Visibility::Shared.as_str() {
        Visibility::LocalOnly
    } else {
        Visibility::Shared
    };
    assert_ne!(
        shown,
        task_edit_hash(
            &card.title,
            &card.description,
            &card.anchor_id,
            card.priority,
            &card.owner,
            other_visibility.as_str(),
            &[],
        )
    );
    assert_ne!(
        shown,
        task_edit_hash(
            &card.title,
            &card.description,
            &card.anchor_id,
            card.priority,
            "someone else",
            &card.visibility,
            &[],
        )
    );

    // Prepared from the card above, as `edit_task` builds it.
    let ds = DocStore::new(e.store.clone());
    let (task_id, _) = task(&ds, &t1).await;
    let condition = [Precondition::TaskContentHash {
        task_id: task_id.clone(),
        expected: shown.clone(),
    }];
    let writes = [RowWrite::Update {
        table: "doc_tasks",
        key: "id",
        key_value: text(&task_id),
        values: vec![("title", text("renamed"))],
    }];

    let other = DocTaskService::open(&e, owner()).await.unwrap();
    other
        .edit_task(
            &t1,
            &TaskEdit {
                visibility: Some(other_visibility),
                ..TaskEdit::default()
            },
            &shown,
        )
        .await
        .unwrap();
    let events = ds.events().await.unwrap().len();
    let result = ds
        .commit_step_checked(None, &condition, &writes, &[event(&task_id, &file_id, "dt.task.edited")])
        .await;
    assert_eq!(code_of(result), ErrorCode::StaleSubject);
    assert_eq!(ds.events().await.unwrap().len(), events);
    let edit = TaskEdit {
        title: Some("renamed".into()),
        ..TaskEdit::default()
    };
    assert_eq!(code_of(svc.edit_task(&t1, &edit, &shown).await), ErrorCode::StaleSubject);
    assert_eq!(svc.show_task(&t1).await.unwrap().task.title, "first");
}

/// `expire_stale_plan` writes nothing when the latest plan is not stale (here analysis-only), and
/// `approve` afterwards still runs its own guards.
#[tokio::test]
async fn it_049_expire_stale_plan_writes_nothing_for_a_current_plan() {
    let (_tmp, e, _file_id, t1, _) = library().await;
    let flow = DocFlow::open(&e, owner()).await.unwrap();
    flow.start_analysis(&t1).await.unwrap();
    let submitted = flow.submit_plan(&t1, &plan("p")).await.unwrap();
    let ds = DocStore::new(e.store.clone());
    let events = ds.events().await.unwrap().len();
    flow.expire_stale_plan(&t1).await.unwrap();
    assert_eq!(ds.events().await.unwrap().len(), events);
    assert_eq!(task(&ds, &t1).await.1, "approval");
    assert_eq!(plan_status(&ds, &submitted.id).await, PlanStatus::Submitted);
    flow.approve(&t1, &submitted.plan_hash, None, "")
        .await
        .unwrap();
}
