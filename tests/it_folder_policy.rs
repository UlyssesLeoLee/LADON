//! The workspace archive policy through the command line and the engine gate.
use std::fs;
use std::path::Path;
use std::process::Command;

use ladon_explorer::app_settings::{self, AppSettings, FolderDefaults};
use ladon_explorer::engine::Engine;
use ladon_explorer::folder_policy;
use ladon_explorer::provider::FilesystemProvider;
use ladon_explorer::storage_rules::ArchiveMode;

fn cli_init(root: &Path, settings: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ladon"))
        .env("LADON_SETTINGS_DIR", settings)
        .arg("--root")
        .arg(root)
        .arg("init")
        .output()
        .unwrap()
}

#[tokio::test]
async fn cli_init_applies_the_defaults_and_the_engine_enforces_them() {
    std::env::set_var("LADON_ARCHIVE_KEY_HEX", "11".repeat(32));
    let settings = tempfile::tempdir().unwrap();
    let nas = tempfile::tempdir().unwrap();
    let provider = FilesystemProvider::new("nas", nas.path().join("objects"));
    for (archive_mode, allow_remote, allowed) in
        [(ArchiveMode::LocalOnly, true, false), (ArchiveMode::PersonalAppData, true, true)]
    {
        let folder = FolderDefaults { archive_mode, allow_remote };
        app_settings::save(settings.path(), &AppSettings { folder: folder.clone(), ..Default::default() }).unwrap();
        let ws = tempfile::tempdir().unwrap();
        assert!(cli_init(ws.path(), settings.path()).status.success());
        assert_eq!(folder_policy::load(ws.path()).unwrap(), Some(folder));

        fs::write(ws.path().join("a.txt"), "content").unwrap();
        let engine = Engine::open(ws.path()).await.unwrap();
        let version = engine.capture(Path::new("a.txt"), "test", "test").await.unwrap().version_id.unwrap();
        let archived = engine.archive_version(&version, &provider, false).await;
        assert_eq!(archived.is_ok(), allowed, "{archived:?}");
        assert_eq!(engine.enqueue_backup(&version, &provider, false).await.is_ok(), allowed);
        assert_eq!(nas.path().join("objects").exists(), allowed, "a refused archive writes nothing");
    }
}

#[test]
fn cli_init_stops_on_broken_settings() {
    let settings = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    fs::write(app_settings::settings_path(settings.path()), "{ not json").unwrap();
    assert!(!cli_init(ws.path(), settings.path()).status.success());
    assert!(!ws.path().join(".ladon").exists());
}
