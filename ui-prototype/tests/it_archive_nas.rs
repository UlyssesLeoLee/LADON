//! Archive and restore of versions through the window's commands. The tests set the archive key
//! and the Google token in this process, so the file runs in its own process and the tests are
//! serialised with a lock.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ladon_explorer::archive::CasStore;
use ladon_explorer::store::Store;
use ladon_ui_prototype::app::{self, ArchiveTarget, Command, FailKind, Reply, State};

static SERIAL: Mutex<()> = Mutex::new(());

const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap()
}

fn arg(path: &Path) -> String {
    canonical(path).to_string_lossy().into_owned()
}

/// Uses an own settings folder whose defaults allow external archives, so that no setting or Google
/// sign-in of the machine is read. New workspaces take these defaults.
async fn use_settings(state: &mut State, dir: &Path, archive_mode: &str, allow_remote: bool) {
    std::env::set_var("LADON_SETTINGS_DIR", dir);
    let command = Command::SetFolderDefaults { archive_mode: archive_mode.into(), allow_remote };
    assert!(matches!(app::handle(state, command).await, Reply::Settings(_)));
}

async fn init(state: &mut State, dir: &Path) {
    let reply = app::handle(state, Command::OpenDrive { path: arg(dir) }).await;
    assert!(matches!(reply, Reply::Opened { .. }), "open the workspace: {reply:?}");
}

async fn capture(state: &mut State, relative: &str) {
    let reply = app::handle(state, Command::Capture { relative_path: relative.to_string() }).await;
    assert!(matches!(reply, Reply::Captured { .. }), "capture {relative}: {reply:?}");
}

async fn first_version(state: &mut State, relative: &str) -> String {
    match app::handle(state, Command::LoadHistory { relative_path: relative.to_string() }).await {
        Reply::History { versions, .. } => versions[0].version_id.clone(),
        other => panic!("expected History, got {other:?}"),
    }
}

fn assert_failed(reply: Reply, kind: FailKind, message: &str) {
    match reply {
        Reply::Failed { kind: got_kind, message: got_message, .. } => {
            assert_eq!(got_kind, kind);
            assert_eq!(got_message, message);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

fn files_under(dir: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files_under(&path));
        } else {
            out.push(fs::read(&path).unwrap());
        }
    }
    out
}

#[tokio::test]
async fn it_660_archive_version_targets() {
    let _guard = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let ws = tempfile::tempdir().unwrap();
    let dir = canonical(ws.path());
    let nas = tempfile::tempdir().unwrap();
    let nas_dir = canonical(nas.path());
    fs::write(dir.join("plain.txt"), "plain secret words").unwrap();
    fs::write(dir.join("secret.txt"), "classified").unwrap();
    fs::write(dir.join(".LADONignore"), "secret.txt\n").unwrap();
    let settings = tempfile::tempdir().unwrap();
    std::env::remove_var("LADON_ARCHIVE_KEY_HEX");
    std::env::remove_var("LADON_GOOGLE_ACCESS_TOKEN");
    let mut state = test_state();
    use_settings(&mut state, settings.path(), "personal_app_data", true).await;
    init(&mut state, &dir).await;
    capture(&mut state, "plain.txt").await;
    capture(&mut state, "secret.txt").await;
    let plain = first_version(&mut state, "plain.txt").await;
    let secret = first_version(&mut state, "secret.txt").await;
    let nas_target = ArchiveTarget::Nas { folder: nas_dir.to_string_lossy().into_owned() };

    assert_failed(
        app::handle(&mut state, Command::ArchiveVersion { version_id: plain.clone(), target: nas_target.clone() }).await,
        FailKind::Kernel,
        app::MSG_ARCHIVE_KEY_MISSING,
    );

    std::env::set_var("LADON_ARCHIVE_KEY_HEX", KEY);
    match app::handle(&mut state, Command::ArchiveVersion { version_id: plain, target: nas_target.clone() }).await {
        Reply::Archived { provider, .. } => assert_eq!(provider, "nas"),
        other => panic!("expected Archived, got {other:?}"),
    }
    let stored = files_under(&nas_dir);
    assert!(!stored.is_empty(), "the archive object is written to the NAS folder");
    assert!(
        stored.iter().all(|bytes| !bytes.windows(b"plain secret words".len()).any(|w| w == b"plain secret words")),
        "the archive object holds no plain text"
    );

    assert_failed(
        app::handle(&mut state, Command::ArchiveVersion { version_id: secret, target: nas_target }).await,
        FailKind::Refused,
        app::MSG_ARCHIVE_REFUSED,
    );

    let plain_again = first_version(&mut state, "plain.txt").await;
    assert_failed(
        app::handle(
            &mut state,
            Command::ArchiveVersion { version_id: plain_again, target: ArchiveTarget::GoogleDrive },
        )
        .await,
        FailKind::Kernel,
        app::MSG_TOKEN_MISSING,
    );
    std::env::remove_var("LADON_ARCHIVE_KEY_HEX");
}

#[tokio::test]
async fn it_661_restore_version() {
    let _guard = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let ws = tempfile::tempdir().unwrap();
    let dir = canonical(ws.path());
    let nas = tempfile::tempdir().unwrap();
    let nas_dir = canonical(nas.path());
    fs::write(dir.join("plain.txt"), "version one").unwrap();
    let settings = tempfile::tempdir().unwrap();
    std::env::set_var("LADON_ARCHIVE_KEY_HEX", KEY);
    let mut state = test_state();
    use_settings(&mut state, settings.path(), "personal_app_data", true).await;
    init(&mut state, &dir).await;
    capture(&mut state, "plain.txt").await;
    let version = first_version(&mut state, "plain.txt").await;
    let nas_target = ArchiveTarget::Nas { folder: nas_dir.to_string_lossy().into_owned() };
    assert!(matches!(
        app::handle(&mut state, Command::ArchiveVersion { version_id: version.clone(), target: nas_target.clone() }).await,
        Reply::Archived { .. }
    ));

    fs::write(dir.join("plain.txt"), "edited outside the ledger").unwrap();
    assert_failed(
        app::handle(&mut state, Command::RestoreVersion { version_id: version.clone(), target: None }).await,
        FailKind::Refused,
        app::MSG_RESTORE_DIVERGED,
    );

    fs::write(dir.join("plain.txt"), "version one").unwrap();
    let store = Store::new(dir.join(".ladon/meta.turso"));
    let content_hash = store.version(&version).await.unwrap().unwrap().content_hash;
    CasStore::new(dir.join(".ladon/cas")).evict(&content_hash).unwrap();
    assert_failed(
        app::handle(&mut state, Command::RestoreVersion { version_id: version.clone(), target: None }).await,
        FailKind::Refused,
        app::MSG_RESTORE_COLD,
    );

    match app::handle(&mut state, Command::RestoreVersion { version_id: version, target: Some(nas_target) }).await {
        Reply::Restored { relative_path, .. } => assert_eq!(relative_path, "plain.txt"),
        other => panic!("expected Restored, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(dir.join("plain.txt")).unwrap(), "version one");
    std::env::remove_var("LADON_ARCHIVE_KEY_HEX");
}

#[tokio::test]
async fn it_662_archive_applies_rule_edited_after_open() {
    let _guard = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let ws = tempfile::tempdir().unwrap();
    let dir = canonical(ws.path());
    let nas = tempfile::tempdir().unwrap();
    let nas_dir = canonical(nas.path());
    fs::write(dir.join("note.txt"), "captured before the rule change").unwrap();
    fs::write(dir.join(".LADONignore"), "other.txt\n").unwrap();
    let settings = tempfile::tempdir().unwrap();
    std::env::set_var("LADON_ARCHIVE_KEY_HEX", KEY);
    std::env::remove_var("LADON_GOOGLE_ACCESS_TOKEN");
    let mut state = test_state();
    use_settings(&mut state, settings.path(), "personal_app_data", true).await;
    init(&mut state, &dir).await;
    capture(&mut state, "note.txt").await;
    let version = first_version(&mut state, "note.txt").await;

    // The root rule file gains a rule after the workspace was opened and the last capture ran.
    fs::write(dir.join(".LADONignore"), "other.txt\nnote.txt\n").unwrap();
    let nas_target = ArchiveTarget::Nas { folder: nas_dir.to_string_lossy().into_owned() };
    assert_failed(
        app::handle(&mut state, Command::ArchiveVersion { version_id: version, target: nas_target }).await,
        FailKind::Refused,
        app::MSG_ARCHIVE_REFUSED,
    );
    assert!(files_under(&nas_dir).is_empty(), "no archive object is written for the excluded file");
    std::env::remove_var("LADON_ARCHIVE_KEY_HEX");
}

fn assert_policy(reply: Reply, mode: Option<&str>, remote: bool) {
    match reply {
        Reply::FolderPolicy { archive_mode, allow_remote, .. } => {
            assert_eq!(archive_mode.as_deref(), mode);
            assert_eq!(allow_remote, remote);
        }
        other => panic!("expected FolderPolicy, got {other:?}"),
    }
}

#[tokio::test]
async fn it_663_folder_defaults_take_effect() {
    let _guard = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let ws = tempfile::tempdir().unwrap();
    let dir = canonical(ws.path());
    let nas = tempfile::tempdir().unwrap();
    let nas_dir = canonical(nas.path());
    let settings = tempfile::tempdir().unwrap();
    fs::write(dir.join("plain.txt"), "content").unwrap();
    std::env::set_var("LADON_ARCHIVE_KEY_HEX", KEY);
    std::env::set_var("LADON_GOOGLE_ACCESS_TOKEN", "token-for-test");
    std::env::remove_var("LADON_GOOGLE_FOLDER_ID");
    let mut state = test_state();

    // Broken settings stop the initialisation, and nothing is written.
    std::env::set_var("LADON_SETTINGS_DIR", settings.path());
    let settings_file = settings.path().join("app_settings.json");
    fs::write(&settings_file, "{ not json").unwrap();
    let reply = app::handle(&mut state, Command::OpenDrive { path: arg(&dir) }).await;
    assert_failed(reply, FailKind::Kernel, app::MSG_SETTINGS_BROKEN);
    assert!(!dir.join(".ladon").exists());
    fs::remove_file(&settings_file).unwrap();

    // A new workspace takes the local-only default: the archive is refused and writes nothing.
    init(&mut state, &dir).await;
    assert_policy(app::handle(&mut state, Command::LoadFolderPolicy).await, Some("local_only"), false);
    capture(&mut state, "plain.txt").await;
    let version_id = first_version(&mut state, "plain.txt").await;
    let to_nas = Command::ArchiveVersion {
        version_id: version_id.clone(),
        target: ArchiveTarget::Nas { folder: nas_dir.to_string_lossy().into_owned() },
    };
    let refused = app::handle(&mut state, to_nas.clone()).await;
    assert_failed(refused, FailKind::Refused, app::MSG_ARCHIVE_POLICY_REFUSED);

    // Changed defaults leave this workspace alone, also when it is opened again.
    use_settings(&mut state, settings.path(), "team_drive_folder", true).await;
    init(&mut state, &dir).await;
    assert_policy(app::handle(&mut state, Command::LoadFolderPolicy).await, Some("local_only"), false);
    let refused = app::handle(&mut state, to_nas.clone()).await;
    assert_failed(refused, FailKind::Refused, app::MSG_ARCHIVE_POLICY_REFUSED);
    assert!(files_under(&nas_dir).is_empty());

    // Applying them to the workspace allows the archive. The team mode needs its Drive folder.
    assert_policy(app::handle(&mut state, Command::ApplyFolderDefaults).await, Some("team_drive_folder"), true);
    let to_drive = Command::ArchiveVersion { version_id, target: ArchiveTarget::GoogleDrive };
    let reply = app::handle(&mut state, to_drive).await;
    assert_failed(reply, FailKind::Kernel, app::MSG_TEAM_FOLDER_MISSING);
    assert!(matches!(app::handle(&mut state, to_nas.clone()).await, Reply::Archived { .. }));

    // A workspace without a policy file is not restricted; a broken one refuses.
    let policy_file = dir.join(".ladon/folder_policy.json");
    fs::remove_file(&policy_file).unwrap();
    assert_policy(app::handle(&mut state, Command::LoadFolderPolicy).await, None, true);
    assert!(matches!(app::handle(&mut state, to_nas.clone()).await, Reply::Archived { .. }));
    fs::write(&policy_file, "{ not json").unwrap();
    assert_failed(app::handle(&mut state, to_nas).await, FailKind::Refused, app::MSG_POLICY_READ_FAILED);
    std::env::remove_var("LADON_ARCHIVE_KEY_HEX");
    std::env::remove_var("LADON_GOOGLE_ACCESS_TOKEN");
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

#[tokio::test]
async fn it_664_archive_file_records_an_untracked_file_first() {
    let _guard = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let ws = tempfile::tempdir().unwrap();
    let dir = canonical(ws.path());
    let nas = tempfile::tempdir().unwrap();
    let nas_dir = canonical(nas.path());
    fs::write(dir.join("fresh.txt"), "never recorded before").unwrap();
    fs::write(dir.join("secret.txt"), "classified").unwrap();
    fs::write(dir.join(".LADONignore"), "secret.txt\n").unwrap();
    let settings = tempfile::tempdir().unwrap();
    std::env::set_var("LADON_ARCHIVE_KEY_HEX", KEY);
    let mut state = test_state();
    use_settings(&mut state, settings.path(), "personal_app_data", true).await;
    init(&mut state, &dir).await;
    let nas_target = ArchiveTarget::Nas { folder: nas_dir.to_string_lossy().into_owned() };

    // The file has no record yet: the archive records it first, then archives that version.
    match app::handle(
        &mut state,
        Command::ArchiveFile { relative_path: "fresh.txt".to_string(), target: nas_target.clone() },
    )
    .await
    {
        Reply::Archived { provider, .. } => assert_eq!(provider, "nas"),
        other => panic!("expected Archived for an untracked file, got {other:?}"),
    }
    let store = Store::new(dir.join(".ladon").join("meta.turso"));
    let recorded = store.find_path("fresh.txt").await.unwrap().expect("the file is recorded by the archive");
    assert_eq!(recorded.version_no, 1);
    assert!(!files_under(&nas_dir).is_empty(), "the archive object is written to the NAS folder");

    // A sensitive file is still refused by the archive, and the refusal names the reason.
    assert_failed(
        app::handle(
            &mut state,
            Command::ArchiveFile { relative_path: "secret.txt".to_string(), target: nas_target },
        )
        .await,
        FailKind::Refused,
        app::MSG_ARCHIVE_REFUSED,
    );
    std::env::remove_var("LADON_ARCHIVE_KEY_HEX");
}
