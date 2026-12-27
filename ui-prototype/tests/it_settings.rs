//! Settings page of the window: NAS roots, folder defaults, Google Drive sign-in and the migration of
//! the NAS file kept by earlier versions. The test sets process-wide environment variables, so the
//! whole flow runs in one test function, in order, in its own test process.
use std::fs;

use ladon_ui_prototype::app::{self, Command, FailKind, Reply, State};

#[tokio::test]
async fn it_659_settings_page_flow() {
    let settings = tempfile::tempdir().unwrap();
    let nas_a = tempfile::tempdir().unwrap();
    let nas_b = tempfile::tempdir().unwrap();
    std::env::set_var("LADON_SETTINGS_DIR", settings.path());
    std::env::remove_var("LADON_GOOGLE_ACCESS_TOKEN");
    let mut state = test_state();

    // A NAS folder saved by an earlier version is moved into the settings once.
    let legacy_folder = nas_a.path().canonicalize().unwrap().to_string_lossy().into_owned();
    fs::write(settings.path().join("nas-folder.txt"), format!("{legacy_folder}\n")).unwrap();
    let view = match app::handle(&mut state, Command::LoadSettings).await {
        Reply::Settings(view) => view,
        other => panic!("expected Settings, got {other:?}"),
    };
    assert_eq!(view.nas.len(), 1);
    assert_eq!(view.nas[0].root, legacy_folder);
    assert!(!settings.path().join("nas-folder.txt").exists(), "the legacy file is renamed");
    assert!(settings.path().join("nas-folder.txt.migrated").exists());
    assert_eq!(view.archive_mode, "local_only");
    assert!(!view.allow_remote);
    assert!(!view.google_signed_in);
    assert!(!view.google_token_set);
    assert!(!view.api.is_empty(), "the Agent API capabilities are listed");

    // Removing the migrated NAS must not bring it back on the next load.
    match app::handle(&mut state, Command::RemoveNas { name: "默认 NAS".into() }).await {
        Reply::Settings(view) => assert!(view.nas.is_empty()),
        other => panic!("expected Settings, got {other:?}"),
    }
    match app::handle(&mut state, Command::LoadSettings).await {
        Reply::Settings(view) => assert!(view.nas.is_empty()),
        other => panic!("expected Settings, got {other:?}"),
    }

    // A relative path and a missing folder are refused, and nothing is saved.
    match app::handle(&mut state, Command::AddNas { name: "x".into(), path: "nas".into() }).await {
        Reply::Failed { kind, message, .. } => {
            assert_eq!(kind, FailKind::Kernel);
            assert_eq!(message, app::MSG_NAS_FOLDER_INVALID);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    let missing = nas_b.path().join("missing").to_string_lossy().into_owned();
    match app::handle(&mut state, Command::AddNas { name: "x".into(), path: missing }).await {
        Reply::Failed { message, .. } => assert_eq!(message, app::MSG_NAS_FOLDER_INVALID),
        other => panic!("expected Failed, got {other:?}"),
    }

    // A valid folder is added, and the name must be unique.
    let folder_b = nas_b.path().canonicalize().unwrap().to_string_lossy().into_owned();
    match app::handle(&mut state, Command::AddNas { name: " 办公 NAS ".into(), path: folder_b.clone() }).await {
        Reply::Settings(view) => {
            assert_eq!(view.nas.len(), 1);
            assert_eq!(view.nas[0].name, "办公 NAS");
            assert_eq!(view.nas[0].root, folder_b);
        }
        other => panic!("expected Settings, got {other:?}"),
    }
    assert!(matches!(
        app::handle(&mut state, Command::AddNas { name: "办公 NAS".into(), path: folder_b.clone() }).await,
        Reply::Failed { .. }
    ));

    // Folder defaults are saved; an unknown archive mode is refused and the saved value stays.
    match app::handle(
        &mut state,
        Command::SetFolderDefaults { archive_mode: "team_drive_folder".into(), allow_remote: true },
    )
    .await
    {
        Reply::Settings(view) => {
            assert_eq!(view.archive_mode, "team_drive_folder");
            assert!(view.allow_remote);
        }
        other => panic!("expected Settings, got {other:?}"),
    }
    assert!(matches!(
        app::handle(&mut state, Command::SetFolderDefaults { archive_mode: "bogus".into(), allow_remote: false }).await,
        Reply::Failed { .. }
    ));
    match app::handle(&mut state, Command::LoadSettings).await {
        Reply::Settings(view) => assert_eq!(view.archive_mode, "team_drive_folder"),
        other => panic!("expected Settings, got {other:?}"),
    }

    // The environment token is shown as present, but its value never appears in a reply.
    std::env::set_var("LADON_GOOGLE_ACCESS_TOKEN", "token-value-for-test");
    let reply = app::handle(&mut state, Command::LoadSettings).await;
    assert!(matches!(&reply, Reply::Settings(view) if view.google_token_set));
    assert!(!format!("{reply:?}").contains("token-value-for-test"), "the token value must not appear in a reply");
    std::env::remove_var("LADON_GOOGLE_ACCESS_TOKEN");

    // Sign-out removes the stored refresh token; with none stored it is still a success.
    match app::handle(&mut state, Command::GoogleSignOut).await {
        Reply::Settings(view) => assert!(!view.google_signed_in),
        other => panic!("expected Settings, got {other:?}"),
    }

    // A broken settings file is reported and never overwritten.
    fs::write(settings.path().join("app_settings.json"), "{ not json").unwrap();
    match app::handle(&mut state, Command::LoadSettings).await {
        Reply::Failed { kind, .. } => assert_eq!(kind, FailKind::Kernel),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(settings.path().join("app_settings.json")).unwrap(), "{ not json");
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
