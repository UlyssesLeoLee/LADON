//! Archive policy of one workspace: whether its content may leave the machine, and which Google
//! Drive location it uses.
//!
//! A new workspace receives a copy of the folder defaults of the settings page. The copy is the
//! file `.ladon/folder_policy.json`, so a later change of the defaults does not alter workspaces
//! that already exist. A workspace without the file was created before the policy existed and is
//! not restricted by it. A file that cannot be read refuses every external transfer.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::app_settings::{self, FolderDefaults};
use crate::hermes::atomic_write_utf8;
use crate::storage_rules::ArchiveMode;

pub const POLICY_FILE: &str = "folder_policy.json";
/// Start of the error text when the policy refuses a transfer.
pub const POLICY_REFUSED: &str = "workspace archive policy refuses external storage";

/// The policy file of a workspace.
pub fn policy_path(root: &Path) -> PathBuf {
    root.join(".ladon").join(POLICY_FILE)
}

/// Loads the policy. `None` means that the workspace has no policy file.
pub fn load(root: &Path) -> Result<Option<FolderDefaults>> {
    let path = policy_path(root);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("cannot read {}", path.display())),
    };
    let policy = serde_json::from_str(&text).with_context(|| format!("invalid policy file {}", path.display()))?;
    Ok(Some(policy))
}

/// Writes the policy of a workspace, replacing an earlier one.
pub fn save(root: &Path, policy: &FolderDefaults) -> Result<()> {
    atomic_write_utf8(&policy_path(root), &serde_json::to_string_pretty(policy)?)
}

/// Gives a workspace that is about to be initialised the folder defaults of the settings. Call it
/// before `Engine::init`, so that no workspace exists without its policy. A root that is already a
/// workspace, or is not a folder, is left alone. A broken settings file is an error.
pub fn prepare_new_workspace(root: &Path, settings_dir: Option<&Path>) -> Result<()> {
    if !root.is_dir() || root.join(".ladon").join("meta.turso").exists() {
        return Ok(());
    }
    let defaults = match settings_dir {
        Some(dir) => app_settings::load(dir)?.folder,
        None => FolderDefaults::default(),
    };
    save(root, &defaults)
}

/// Whether the policy lets content leave the machine, by the same rule as `StorageRules::route`.
pub fn allows_external(policy: &FolderDefaults) -> bool {
    policy.allow_remote && policy.archive_mode != ArchiveMode::LocalOnly
}

/// Fails when the policy of the workspace refuses external transfers or cannot be read.
pub fn check_external(root: &Path) -> Result<Option<FolderDefaults>> {
    let policy = load(root).context(POLICY_REFUSED)?;
    if policy.as_ref().is_some_and(|policy| !allows_external(policy)) {
        bail!("{POLICY_REFUSED}: allow it for this workspace on the settings page, or edit .ladon/{POLICY_FILE}");
    }
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_settings::AppSettings;

    fn policy(archive_mode: ArchiveMode, allow_remote: bool) -> FolderDefaults {
        FolderDefaults { archive_mode, allow_remote }
    }

    #[test]
    fn external_needs_remote_and_a_non_local_mode() {
        for (mode, remote, expected) in [
            (ArchiveMode::LocalOnly, false, false),
            (ArchiveMode::LocalOnly, true, false),
            (ArchiveMode::PersonalAppData, false, false),
            (ArchiveMode::PersonalAppData, true, true),
            (ArchiveMode::TeamDriveFolder, false, false),
            (ArchiveMode::TeamDriveFolder, true, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            save(dir.path(), &policy(mode, remote)).unwrap();
            assert_eq!(check_external(dir.path()).is_ok(), expected, "{mode:?} {remote}");
        }
    }

    #[test]
    fn missing_file_is_unrestricted_and_broken_file_refuses() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(check_external(dir.path()).unwrap(), None);
        fs::create_dir_all(dir.path().join(".ladon")).unwrap();
        fs::write(policy_path(dir.path()), "{ not json").unwrap();
        let err = check_external(dir.path()).unwrap_err();
        assert!(format!("{err:#}").starts_with(POLICY_REFUSED));
    }

    #[test]
    fn new_workspace_copies_the_defaults_once() {
        let settings_dir = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let mut settings = AppSettings { folder: policy(ArchiveMode::TeamDriveFolder, true), ..Default::default() };
        app_settings::save(settings_dir.path(), &settings).unwrap();
        prepare_new_workspace(root.path(), Some(settings_dir.path())).unwrap();
        assert_eq!(load(root.path()).unwrap(), Some(settings.folder.clone()));

        // Once the database exists, neither a present nor an absent policy is touched.
        fs::write(root.path().join(".ladon/meta.turso"), "").unwrap();
        settings.folder = FolderDefaults::default();
        app_settings::save(settings_dir.path(), &settings).unwrap();
        prepare_new_workspace(root.path(), Some(settings_dir.path())).unwrap();
        assert_eq!(load(root.path()).unwrap(), Some(policy(ArchiveMode::TeamDriveFolder, true)));
        fs::remove_file(policy_path(root.path())).unwrap();
        prepare_new_workspace(root.path(), Some(settings_dir.path())).unwrap();
        assert_eq!(load(root.path()).unwrap(), None);
    }

    #[test]
    fn broken_settings_stop_the_preparation() {
        let settings_dir = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        fs::write(app_settings::settings_path(settings_dir.path()), "{ not json").unwrap();
        assert!(prepare_new_workspace(root.path(), Some(settings_dir.path())).is_err());
        assert!(!root.path().join(".ladon").exists());
    }

    #[test]
    fn missing_root_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("missing");
        prepare_new_workspace(&root, None).unwrap();
        assert!(!root.exists());
    }
}
