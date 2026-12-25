//! End-to-end flows through the built `ladon` binary. Each test runs in its own temporary
//! workspace and checks what a user would see: the versions recorded, the chain verified, the
//! restore plan shown before anything is written, and the file content after an approved restore.
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

/// Runs `ladon --root <root> <args>` inside the workspace. The settings folder is an absent one in
/// the workspace, so the defaults apply and no setting of the machine is read.
fn ladon(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ladon"))
        .current_dir(root)
        .env("LADON_SETTINGS_DIR", root.join(".test-settings"))
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("ladon binary runs")
}

/// Runs a command that must succeed and returns its standard output.
fn ok(root: &Path, args: &[&str]) -> String {
    let output = ladon(root, args);
    assert!(
        output.status.success(),
        "`ladon {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("stdout is UTF-8")
}

/// The id of the version with the given number, read from `ladon history` output.
fn version_id(history: &str, number: i64) -> String {
    let value: Value = serde_json::from_str(history).expect("history is JSON");
    value["versions"]
        .as_array()
        .expect("versions array")
        .iter()
        .find(|version| version["number"] == number)
        .and_then(|version| version["id"].as_str())
        .expect("version id")
        .to_string()
}

#[test]
fn e2e_capture_edit_history_and_verify_keep_a_valid_chain() {
    let dir = tempfile::tempdir().expect("temporary workspace");
    let root = dir.path();
    ok(root, &["init"]);
    fs::create_dir_all(root.join("docs")).expect("docs folder");
    fs::write(root.join("docs/req.md"), "# REQ-001\nDraft\n").expect("first draft");
    ok(root, &["scan"]);

    fs::write(root.join("docs/req.md"), "# REQ-001\nApproved\n").expect("second draft");
    ok(root, &["capture", "docs/req.md", "--actor", "tester", "--reason", "approved"]);

    let history: Value =
        serde_json::from_str(&ok(root, &["history", "docs/req.md"])).expect("history is JSON");
    assert_eq!(history["versions"].as_array().expect("versions").len(), 2);
    assert_eq!(history["chain_valid"], true);

    let verify = ok(root, &["verify", "docs/req.md"]);
    assert!(verify.contains("event chain VALID"), "{verify}");
    assert!(!verify.contains("MISMATCH"), "{verify}");
}

#[test]
fn e2e_grep_finds_text_in_the_workspace() {
    let dir = tempfile::tempdir().expect("temporary workspace");
    let root = dir.path();
    ok(root, &["init"]);
    fs::create_dir_all(root.join("docs")).expect("docs folder");
    fs::write(root.join("docs/req.md"), "# REQ-001\nApproved\n").expect("requirement");
    fs::write(root.join("notes.txt"), "meeting notes\n").expect("notes");
    ok(root, &["scan"]);

    let found = ok(root, &["grep", "Approved"]);
    assert!(found.contains("req.md"), "{found}");
    assert!(!found.contains("notes.txt"), "{found}");
}

#[test]
fn e2e_restore_shows_a_plan_then_writes_only_when_approved() {
    let dir = tempfile::tempdir().expect("temporary workspace");
    let root = dir.path();
    ok(root, &["init"]);
    fs::create_dir_all(root.join("docs")).expect("docs folder");
    fs::write(root.join("docs/req.md"), "# REQ-001\nDraft\n").expect("first draft");
    ok(root, &["scan"]);
    let first = version_id(&ok(root, &["history", "docs/req.md"]), 1);

    fs::write(root.join("docs/req.md"), "# REQ-001\nApproved\n").expect("second draft");
    ok(root, &["capture", "docs/req.md", "--actor", "tester", "--reason", "approved"]);

    // The plan describes the change and leaves the file alone.
    let plan = ok(root, &["plan", first.as_str()]);
    assert!(plan.contains("RESTORE PLAN: docs/req.md -> 1"), "{plan}");
    assert!(plan.contains("Current version: 2, Target version: 1"), "{plan}");
    assert!(plan.contains("Changed sections: H1:REQ-001"), "{plan}");
    assert_eq!(
        fs::read_to_string(root.join("docs/req.md")).expect("file"),
        "# REQ-001\nApproved\n"
    );

    // Only an approved restore writes the earlier content back.
    ok(root, &["restore", first.as_str(), "--approve"]);
    assert_eq!(
        fs::read_to_string(root.join("docs/req.md")).expect("file"),
        "# REQ-001\nDraft\n"
    );
}

// Other systems have no console check: there every standard handle counts as a console.
#[cfg(windows)]
#[test]
fn e2e_hermes_launch_refuses_without_a_real_console() {
    // `hermes launch` runs an interactive session in a console window. Started with piped
    // standard handles it must stop at the console check: no session, and no consent question.
    let dir = tempfile::tempdir().expect("temporary workspace");
    let root = dir.path();
    ok(root, &["init"]);

    let output = ladon(root, &["hermes", "launch"]);
    assert!(!output.status.success(), "launch must not run without a console");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("真实") && text.contains("控制台"), "{text}");
    assert!(!text.contains("同意"), "no consent question is asked: {text}");
}
