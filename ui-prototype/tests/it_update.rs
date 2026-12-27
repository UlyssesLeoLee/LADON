//! Update command of the window, run without the network: an unreadable version is refused before any
//! request is made, so the release list is never fetched.

use ladon_ui_prototype::app::{self, Command, FailKind, Reply, State};

#[tokio::test]
async fn install_refuses_a_version_it_cannot_read_before_any_request() {
    let mut state = State::new();
    match app::handle(&mut state, Command::InstallUpdate { version: "later".to_string() }).await {
        Reply::Failed { kind, message, .. } => {
            assert!(matches!(kind, FailKind::Refused), "the request is refused: {kind:?}");
            assert_eq!(message, app::MSG_UPDATE_UNAVAILABLE);
        }
        other => panic!("an unreadable version must not start an update: {other:?}"),
    }
}
