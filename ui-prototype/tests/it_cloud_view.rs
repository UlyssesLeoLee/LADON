//! Cloud view of the window, run against a real temporary workspace. Listing reads the index only, so
//! these tests need no Google account: the index is given an archive record for one file, the way an
//! archive run would leave it.
//!
//! Every test points the settings folder at its own temporary folder, because the cloud view reopens the
//! workspace that was opened last. The tests share one lock, since the settings folder is an environment
//! variable.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use ladon_explorer::cloud_view::CloudEntry;
use ladon_explorer::model::StorageObject;
use ladon_explorer::store::Store;
use ladon_ui_prototype::app::{self, CloudSource, Command, Reply, State};
use ladon_ui_prototype::model;

static SERIAL: Mutex<()> = Mutex::new(());

/// Holds the lock and a fresh settings folder for one test. The folder is removed with the guard.
fn isolated_settings() -> (MutexGuard<'static, ()>, tempfile::TempDir) {
    let guard = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let settings = tempfile::tempdir().unwrap();
    std::env::set_var("LADON_SETTINGS_DIR", settings.path());
    (guard, settings)
}

/// Path text passed to the handler: the drive form without the verbatim prefix.
fn arg(path: &Path) -> String {
    model::strip_extended_prefix(&path.to_string_lossy()).to_string()
}

/// Opens `root` as a new workspace, which also records it as the workspace opened last.
async fn init_workspace(state: &mut State, root: &Path) {
    let reply = app::handle(state, Command::Init { path: arg(root), confirmed: true }).await;
    assert!(matches!(reply, Reply::Opened { .. }), "init must open the workspace: {reply:?}");
}

/// Makes `docs/a.txt` and `local.txt`, captures both, and records only `docs/a.txt` as archived on
/// Google Drive, the way an archive run leaves the index. Returns the captured record of `docs/a.txt`.
async fn archive_one_file(state: &mut State, root: &Path) -> ladon_explorer::model::FileRecord {
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs").join("a.txt"), b"archived text").unwrap();
    fs::write(root.join("local.txt"), b"never archived").unwrap();
    for relative in ["docs/a.txt", "local.txt"] {
        let reply = app::handle(state, Command::Capture { relative_path: relative.to_string() }).await;
        assert!(!matches!(reply, Reply::Failed { .. }), "capture {relative}: {reply:?}");
    }
    let store = Store::new(root.join(".ladon").join("meta.turso"));
    let captured = store.find_path("docs/a.txt").await.unwrap().expect("captured file");
    store
        .archive_record(&StorageObject {
            content_hash: captured.current_hash.clone(),
            provider: "google_drive".to_string(),
            provider_locator: "drive-file-1".to_string(),
            encrypted: true,
            verified_at: "2026-12-27T00:00:00Z".to_string(),
        })
        .await
        .unwrap();
    captured
}

#[tokio::test]
async fn cloud_listing_without_any_workspace_is_empty() {
    let (_serial, _settings) = isolated_settings();
    let mut state = State::new();
    match app::handle(&mut state, Command::ListCloud { dir: String::new(), source: CloudSource::GoogleDrive }).await {
        Reply::CloudListing { workspace, dir, entries, opened, .. } => {
            assert!(workspace.is_empty(), "no workspace is named: {workspace:?}");
            assert!(dir.is_empty());
            assert!(entries.is_empty(), "nothing to list");
            assert!(!opened, "no workspace was opened");
        }
        other => panic!("no workspace is an empty listing, not an error: {other:?}"),
    }
}

#[tokio::test]
async fn cloud_listing_shows_only_archived_files_and_folders_one_level_at_a_time() {
    let (_serial, _settings) = isolated_settings();
    let dir = tempfile::tempdir().unwrap();
    let mut state = State::new();
    init_workspace(&mut state, dir.path()).await;
    let captured = archive_one_file(&mut state, dir.path()).await;

    let top = match app::handle(&mut state, Command::ListCloud { dir: String::new(), source: CloudSource::GoogleDrive }).await {
        Reply::CloudListing { dir, entries, opened, .. } => {
            assert_eq!(dir, "");
            assert!(!opened, "the workspace was already open, so the listing did not reopen it");
            entries
        }
        other => panic!("expected a cloud listing, got {other:?}"),
    };
    assert_eq!(top.len(), 1, "local.txt was never archived, so the top shows only the docs folder: {top:?}");
    assert!(matches!(&top[0], CloudEntry::Folder { path, .. } if path == "docs"));

    let inside = match app::handle(&mut state, Command::ListCloud { dir: "docs".to_string(), source: CloudSource::GoogleDrive }).await {
        Reply::CloudListing { entries, .. } => entries,
        other => panic!("expected a cloud listing, got {other:?}"),
    };
    match inside.as_slice() {
        [CloudEntry::File { name, file }] => {
            assert_eq!(name, "a.txt");
            assert_eq!(file.relative_path, "docs/a.txt");
            assert_eq!(file.version_no, 1);
            assert_eq!(file.content_hash, captured.current_hash, "the listed version is the archived content");
            assert!(!file.version_id.is_empty());
        }
        other => panic!("expected one archived file inside docs, got {other:?}"),
    }
}

#[tokio::test]
async fn cloud_listing_reopens_the_workspace_opened_last_after_a_restart() {
    let (_serial, _settings) = isolated_settings();
    let dir = tempfile::tempdir().unwrap();
    {
        let mut before_restart = State::new();
        init_workspace(&mut before_restart, dir.path()).await;
        archive_one_file(&mut before_restart, dir.path()).await;
    }

    // A new window starts with no workspace open. The Google Drive row still lists its files.
    let mut after_restart = State::new();
    match app::handle(&mut after_restart, Command::ListCloud { dir: String::new(), source: CloudSource::GoogleDrive }).await {
        Reply::CloudListing { entries, opened, .. } => {
            assert!(opened, "the listing reopened the workspace opened last");
            assert_eq!(entries.len(), 1, "the archived docs folder is listed: {entries:?}");
            assert!(matches!(&entries[0], CloudEntry::Folder { path, .. } if path == "docs"));
        }
        other => panic!("expected the remembered workspace to open, got {other:?}"),
    }
}

#[tokio::test]
async fn cloud_listing_is_empty_when_the_remembered_workspace_is_gone() {
    let (_serial, _settings) = isolated_settings();
    let gone: PathBuf = {
        let root = tempfile::tempdir().unwrap();
        let mut state = State::new();
        init_workspace(&mut state, root.path()).await;
        root.path().to_path_buf()
    };
    // The temporary folder was removed when `root` dropped, so the remembered path no longer exists.
    assert!(!gone.exists(), "the remembered folder must be gone for this test");

    let mut state = State::new();
    match app::handle(&mut state, Command::ListCloud { dir: String::new(), source: CloudSource::GoogleDrive }).await {
        Reply::CloudListing { entries, opened, .. } => {
            assert!(entries.is_empty(), "a missing workspace lists nothing");
            assert!(!opened, "a missing workspace must not open");
        }
        other => panic!("a missing workspace is an empty listing: {other:?}"),
    }
}

#[tokio::test]
async fn nas_listing_shows_only_files_archived_to_the_nas_folder() {
    let (_serial, _settings) = isolated_settings();
    let root = tempfile::tempdir().unwrap();
    let nas = tempfile::tempdir().unwrap();
    let mut state = State::new();
    init_workspace(&mut state, root.path()).await;
    let captured = archive_one_file(&mut state, root.path()).await;

    // No NAS folder is set up yet, so the NAS view lists nothing, even though a Google Drive copy exists.
    match app::handle(&mut state, Command::ListCloud { dir: "docs".to_string(), source: CloudSource::Nas }).await {
        Reply::CloudListing { entries, source, .. } => {
            assert!(entries.is_empty(), "no NAS folder, nothing to list");
            assert_eq!(source, CloudSource::Nas);
        }
        other => panic!("expected an empty NAS listing: {other:?}"),
    }

    // Set up the NAS folder and record the file as archived there.
    let reply = app::handle(&mut state, Command::AddNas { name: "office".to_string(), path: arg(nas.path()) }).await;
    assert!(matches!(reply, Reply::Settings(_)), "the NAS folder is saved: {reply:?}");
    let store = Store::new(root.path().join(".ladon").join("meta.turso"));
    store
        .archive_record(&StorageObject {
            content_hash: captured.current_hash.clone(),
            provider: "nas".to_string(),
            provider_locator: "a.txt".to_string(),
            encrypted: true,
            verified_at: "2026-12-27T00:00:00Z".to_string(),
        })
        .await
        .unwrap();

    match app::handle(&mut state, Command::ListCloud { dir: "docs".to_string(), source: CloudSource::Nas }).await {
        Reply::CloudListing { entries, source, .. } => {
            assert_eq!(source, CloudSource::Nas);
            let names: Vec<&str> = entries.iter().map(|entry| entry.name()).collect();
            assert_eq!(names, vec!["a.txt"], "the NAS view lists the archived file");
        }
        other => panic!("expected the NAS listing: {other:?}"),
    }
    match app::handle(&mut state, Command::ListCloud { dir: String::new(), source: CloudSource::Nas }).await {
        Reply::CloudListing { entries, .. } => {
            let names: Vec<&str> = entries.iter().map(|entry| entry.name()).collect();
            assert_eq!(names, vec!["docs"], "the top of the NAS view shows the folder of the file");
        }
        other => panic!("expected the NAS listing: {other:?}"),
    }
}
