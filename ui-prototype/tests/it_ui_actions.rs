//! Kernel-lane tests for the file actions of the window: copy, ZIP, sensitive marks, rule checks,
//! the rule file and tag suggestions. Each test runs the real command handler against a temporary
//! workspace. Reveal and "Open with" start a program, so only their refusals are tested here.

use std::fs;
use std::path::{Path, PathBuf};

use ladon_ui_prototype::app::{self, Command, FailKind, Reply, State};
use ladon_ui_prototype::model;

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).expect("canonical path")
}

/// Path text passed to the handler: the drive form without the verbatim prefix.
fn arg(path: &Path) -> String {
    model::strip_extended_prefix(&path.to_string_lossy()).to_string()
}

async fn workspace_at(dir: &Path) -> State {
    let mut state = test_state();
    let reply = app::handle(&mut state, Command::Init { path: arg(dir), confirmed: true }).await;
    assert!(matches!(reply, Reply::Opened { .. }), "init must open the workspace: {reply:?}");
    state
}

fn failed_kind(reply: Reply) -> FailKind {
    match reply {
        Reply::Failed { kind, .. } => kind,
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[tokio::test]
async fn ui_act_01_copy_file_takes_a_free_name_and_keeps_the_original() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::write(root.join("notes.txt"), "alpha").unwrap();

    match app::handle(&mut state, Command::CopyPath { relative_path: "notes.txt".into() }).await {
        Reply::Copied { relative_path } => assert_eq!(relative_path, "notes 副本.txt"),
        other => panic!("expected Copied, got {other:?}"),
    }
    match app::handle(&mut state, Command::CopyPath { relative_path: "notes.txt".into() }).await {
        Reply::Copied { relative_path } => assert_eq!(relative_path, "notes 副本 2.txt"),
        other => panic!("expected Copied, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), "alpha");
    assert_eq!(fs::read_to_string(root.join("notes 副本.txt")).unwrap(), "alpha");
    assert_eq!(fs::read_to_string(root.join("notes 副本 2.txt")).unwrap(), "alpha");
}

#[tokio::test]
async fn ui_act_02_copy_folder_copies_its_tree() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::create_dir_all(root.join("docs").join("sub")).unwrap();
    fs::write(root.join("docs").join("sub").join("a.md"), "inner").unwrap();

    match app::handle(&mut state, Command::CopyPath { relative_path: "docs".into() }).await {
        Reply::Copied { relative_path } => assert_eq!(relative_path, "docs 副本"),
        other => panic!("expected Copied, got {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(root.join("docs 副本").join("sub").join("a.md")).unwrap(),
        "inner"
    );
}

#[tokio::test]
async fn ui_act_03_copy_refuses_the_rule_file_and_missing_paths() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;

    let refused = app::handle(&mut state, Command::CopyPath { relative_path: ".LADONignore".into() }).await;
    assert_eq!(failed_kind(refused), FailKind::Refused);
    let missing = app::handle(&mut state, Command::CopyPath { relative_path: "none.txt".into() }).await;
    assert_eq!(failed_kind(missing), FailKind::NotFound);
    let escape = app::handle(&mut state, Command::CopyPath { relative_path: "../outside.txt".into() }).await;
    assert_eq!(failed_kind(escape), FailKind::InvalidPath);
}

#[tokio::test]
async fn ui_act_04_reveal_and_open_with_refuse_paths_outside_the_workspace() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::create_dir_all(root.join("folder")).unwrap();

    let reveal = app::handle(&mut state, Command::RevealPath { relative_path: "../x".into() }).await;
    assert_eq!(failed_kind(reveal), FailKind::InvalidPath);
    // "Open with" is for files only, so a folder gives an invalid-path reply and starts nothing.
    let open_folder = app::handle(&mut state, Command::OpenWith { relative_path: "folder".into() }).await;
    assert_eq!(failed_kind(open_folder), FailKind::InvalidPath);
}

#[tokio::test]
async fn ui_act_05_mark_sensitive_changes_the_transfer_decision() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    // The default rule template already excludes *.key, so the sample uses a name it does not cover.
    fs::write(root.join("notes-local.txt"), "k").unwrap();
    fs::write(root.join("plain.txt"), "p").unwrap();

    match app::handle(&mut state, Command::CheckRule { relative_path: "notes-local.txt".into() }).await {
        Reply::RuleChecked { excluded, .. } => assert!(!excluded, "before the mark the file may leave"),
        other => panic!("expected RuleChecked, got {other:?}"),
    }
    match app::handle(&mut state, Command::MarkSensitive { relative_path: "notes-local.txt".into() }).await {
        Reply::Marked { relative_path } => assert_eq!(relative_path, "notes-local.txt"),
        other => panic!("expected Marked, got {other:?}"),
    }
    match app::handle(&mut state, Command::CheckRule { relative_path: "notes-local.txt".into() }).await {
        Reply::RuleChecked { excluded, .. } => assert!(excluded, "after the mark the file stays local"),
        other => panic!("expected RuleChecked, got {other:?}"),
    }
    match app::handle(&mut state, Command::CheckRule { relative_path: "plain.txt".into() }).await {
        Reply::RuleChecked { excluded, .. } => assert!(!excluded),
        other => panic!("expected RuleChecked, got {other:?}"),
    }
    match app::handle(&mut state, Command::LoadRules).await {
        Reply::Rules { text: Some(text) } => assert!(text.contains("/notes-local.txt"), "rule text: {text}"),
        other => panic!("expected Rules with text, got {other:?}"),
    }
    let rule_file = fs::read_to_string(root.join(".LADONignore")).unwrap();
    assert!(rule_file.contains("/notes-local.txt"));
}

#[tokio::test]
async fn ui_act_06_mark_sensitive_refuses_the_rule_file_itself() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    let reply = app::handle(&mut state, Command::MarkSensitive { relative_path: ".LADONignore".into() }).await;
    assert_eq!(failed_kind(reply), FailKind::Refused);
}

#[tokio::test]
async fn ui_act_07_check_rule_refuses_an_empty_path() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    let reply = app::handle(&mut state, Command::CheckRule { relative_path: String::new() }).await;
    assert_eq!(failed_kind(reply), FailKind::InvalidPath);
}

#[tokio::test]
async fn ui_act_08_load_rules_reports_a_missing_rule_file() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    match app::handle(&mut state, Command::LoadRules).await {
        Reply::Rules { text: Some(_) } => {}
        other => panic!("the workspace starts with a rule file, got {other:?}"),
    }
    fs::remove_file(root.join(".LADONignore")).unwrap();
    match app::handle(&mut state, Command::LoadRules).await {
        Reply::Rules { text: None } => {}
        other => panic!("expected Rules without text, got {other:?}"),
    }
}

#[tokio::test]
async fn ui_act_09_suggest_tags_uses_name_and_text_locally() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::write(root.join("main.rs"), "fn main() {}").unwrap();
    fs::write(root.join("requirements.md"), "要件定義の概要").unwrap();

    match app::handle(&mut state, Command::SuggestTags { relative_path: "main.rs".into() }).await {
        Reply::Tags { relative_path, tags } => {
            assert_eq!(relative_path, "main.rs");
            assert!(tags.iter().any(|tag| tag == "rust"), "tags: {tags:?}");
        }
        other => panic!("expected Tags, got {other:?}"),
    }
    match app::handle(&mut state, Command::SuggestTags { relative_path: "requirements.md".into() }).await {
        Reply::Tags { tags, .. } => assert!(tags.iter().any(|tag| tag == "requirements"), "tags: {tags:?}"),
        other => panic!("expected Tags, got {other:?}"),
    }
}

#[tokio::test]
async fn ui_act_10_suggest_tags_refuses_a_folder() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::create_dir_all(root.join("folder")).unwrap();
    let reply = app::handle(&mut state, Command::SuggestTags { relative_path: "folder".into() }).await;
    assert_eq!(failed_kind(reply), FailKind::InvalidPath);
}

#[cfg(windows)]
#[tokio::test]
async fn ui_act_11_compress_writes_a_zip_with_a_free_name() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::write(root.join("report.txt"), "zip me").unwrap();

    match app::handle(&mut state, Command::CompressPath { relative_path: "report.txt".into() }).await {
        Reply::Compressed { relative_path } => assert_eq!(relative_path, "report.zip"),
        other => panic!("expected Compressed, got {other:?}"),
    }
    assert!(fs::metadata(root.join("report.zip")).unwrap().len() > 0);

    match app::handle(&mut state, Command::CompressPath { relative_path: "report.txt".into() }).await {
        Reply::Compressed { relative_path } => assert_eq!(relative_path, "report 2.zip"),
        other => panic!("expected Compressed, got {other:?}"),
    }
    assert!(root.join("report 2.zip").is_file());
}

#[tokio::test]
async fn ui_act_20_file_space_lists_tracked_files_with_their_versions() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::write(root.join("b.txt"), "beta").unwrap();
    fs::write(root.join("a.txt"), "alpha").unwrap();
    for name in ["b.txt", "a.txt"] {
        let reply = app::handle(&mut state, Command::Capture { relative_path: name.into() }).await;
        assert!(matches!(reply, Reply::Captured { .. }), "{reply:?}");
    }

    match app::handle(&mut state, Command::LoadFileSpace).await {
        Reply::FileSpace { id, rows } => {
            assert!(!id.is_empty());
            let paths: Vec<&str> = rows.iter().map(|row| row.path.as_str()).collect();
            assert_eq!(paths, ["a.txt", "b.txt"], "sorted by path");
            assert!(rows.iter().all(|row| row.version == 1));
            assert!(rows.iter().all(|row| row.hash_prefix.len() == 12));
        }
        other => panic!("expected FileSpace, got {other:?}"),
    }
}

#[tokio::test]
async fn ui_act_21_file_space_is_empty_before_anything_is_tracked() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::write(root.join("untracked.txt"), "not captured").unwrap();

    match app::handle(&mut state, Command::LoadFileSpace).await {
        Reply::FileSpace { rows, .. } => assert!(rows.is_empty(), "{rows:?}"),
        other => panic!("expected FileSpace, got {other:?}"),
    }
}

#[tokio::test]
async fn ui_act_22_doc_tasks_of_a_new_workspace_are_empty() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;

    // A new workspace has not run the doc migration: the page says so, and nothing is written.
    match app::handle(&mut state, Command::LoadDocTasks).await {
        Reply::DocTasks { enabled, tasks, notes } => {
            assert!(!enabled);
            assert!(tasks.is_empty(), "{tasks:?}");
            assert!(notes.is_empty(), "{notes:?}");
        }
        other => panic!("expected DocTasks, got {other:?}"),
    }
    assert!(matches!(
        app::handle(&mut state, Command::LoadDocTasks).await,
        Reply::DocTasks { enabled: false, .. }
    ));
}

#[tokio::test]
async fn ui_act_23_change_plan_previews_the_return_to_the_previous_version() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::write(root.join("req.md"), "# REQ\nDraft\n").unwrap();
    assert!(matches!(
        app::handle(&mut state, Command::Capture { relative_path: "req.md".into() }).await,
        Reply::Captured { .. }
    ));
    fs::write(root.join("req.md"), "# REQ\nApproved\n").unwrap();
    assert!(matches!(
        app::handle(&mut state, Command::Capture { relative_path: "req.md".into() }).await,
        Reply::Captured { .. }
    ));

    match app::handle(&mut state, Command::GetChangePlan { relative_path: "req.md".into() }).await {
        Reply::RestorePlan { file_path, target_version, current_version, .. } => {
            assert_eq!(file_path, "req.md");
            assert_eq!(target_version, 1);
            assert_eq!(current_version, 2);
        }
        other => panic!("expected RestorePlan, got {other:?}"),
    }
    // The preview writes nothing: the file keeps the latest content.
    assert_eq!(fs::read_to_string(root.join("req.md")).unwrap(), "# REQ\nApproved\n");
}

#[tokio::test]
async fn ui_act_24_change_plan_needs_two_versions() {
    let ws = tempfile::tempdir().unwrap();
    let root = canonical(ws.path());
    let mut state = workspace_at(&root).await;
    fs::write(root.join("once.md"), "only").unwrap();
    assert!(matches!(
        app::handle(&mut state, Command::Capture { relative_path: "once.md".into() }).await,
        Reply::Captured { .. }
    ));

    assert_eq!(
        failed_kind(app::handle(&mut state, Command::GetChangePlan { relative_path: "once.md".into() }).await),
        FailKind::NotFound
    );
}

/// A window state. Unless a test has chosen its own settings folder, the settings folder is one of this test run:
/// opening a workspace records it as the workspace opened last, and that must not reach the user's own settings.
fn test_state() -> ladon_ui_prototype::app::State {
    static SETTINGS: std::sync::Once = std::sync::Once::new();
    SETTINGS.call_once(|| {
        let dir = std::env::temp_dir().join(format!("ladon-test-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("settings folder for the tests");
        if std::env::var_os("LADON_SETTINGS_DIR").is_none() {
            std::env::set_var("LADON_SETTINGS_DIR", &dir);
        }
    });
    ladon_ui_prototype::app::State::new()
}
