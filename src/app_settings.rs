//! Application settings shown on the GUI settings page: NAS roots, folder defaults, the read-only
//! Agent API capability list and the Google Drive sign-in state.
//!
//! The settings are one JSON file in the LADON settings directory. A missing file means the
//! defaults; a file that cannot be parsed is reported as an error and never overwritten silently.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent_api::{self, ApiCapability};
use crate::google_oauth;
use crate::hermes::atomic_write_utf8;
use crate::provider::NasProvider;
use crate::storage_rules::ArchiveMode;

pub const SETTINGS_FILE: &str = "app_settings.json";
const MAX_NAS_ENTRIES: usize = 16;

/// A NAS directory that holds encrypted content objects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NasEntry {
    pub name: String,
    pub root: PathBuf,
}

/// Defaults applied to folders in a new workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderDefaults {
    pub archive_mode: ArchiveMode,
    pub allow_remote: bool,
}

impl Default for FolderDefaults {
    fn default() -> Self {
        Self { archive_mode: ArchiveMode::LocalOnly, allow_remote: false }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub nas: Vec<NasEntry>,
    #[serde(default)]
    pub folder: FolderDefaults,
}

fn default_version() -> u32 {
    1
}

impl Default for AppSettings {
    fn default() -> Self {
        Self { version: 1, nas: Vec::new(), folder: FolderDefaults::default() }
    }
}

/// The settings file path inside a settings directory.
pub fn settings_path(settings_dir: &Path) -> PathBuf {
    settings_dir.join(SETTINGS_FILE)
}

/// Loads the settings. A missing file yields the defaults; a broken file is an error.
pub fn load(settings_dir: &Path) -> Result<AppSettings> {
    let path = settings_path(settings_dir);
    if !path.exists() {
        return Ok(AppSettings::default());
    }
    let text = fs::read_to_string(&path)
        .with_context(|| format!("无法读取设置文件 {}", path.display()))?;
    let settings: AppSettings = serde_json::from_str(&text)
        .with_context(|| format!("设置文件格式错误 {}", path.display()))?;
    settings.validate()?;
    Ok(settings)
}

/// Writes the settings atomically, after validating them.
pub fn save(settings_dir: &Path, settings: &AppSettings) -> Result<()> {
    settings.validate()?;
    fs::create_dir_all(settings_dir)
        .with_context(|| format!("无法创建设置目录 {}", settings_dir.display()))?;
    let text = serde_json::to_string_pretty(settings)?;
    atomic_write_utf8(&settings_path(settings_dir), &text)
}

impl AppSettings {
    /// Adds a NAS root after checking its name and that the directory accepts writes.
    pub fn add_nas(&mut self, name: &str, root: &Path) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("NAS 名称不能为空");
        }
        if name.chars().count() > 64 {
            bail!("NAS 名称不能超过 64 个字符");
        }
        if self.nas.iter().any(|entry| entry.name == name) {
            bail!("已存在名为 {name} 的 NAS");
        }
        if self.nas.len() >= MAX_NAS_ENTRIES {
            bail!("NAS 数量已达上限 {MAX_NAS_ENTRIES}");
        }
        NasProvider::new(name, root.to_path_buf()).verify_mount()?;
        self.nas.push(NasEntry { name: name.to_string(), root: root.to_path_buf() });
        Ok(())
    }

    /// Removes a NAS entry by name. Returns false when no such entry exists.
    pub fn remove_nas(&mut self, name: &str) -> bool {
        let before = self.nas.len();
        self.nas.retain(|entry| entry.name != name);
        self.nas.len() != before
    }

    fn validate(&self) -> Result<()> {
        let mut seen = std::collections::HashSet::new();
        for entry in &self.nas {
            if entry.name.trim().is_empty() {
                bail!("设置文件中存在空名称的 NAS");
            }
            if !seen.insert(entry.name.as_str()) {
                bail!("设置文件中 NAS 名称重复: {}", entry.name);
            }
        }
        Ok(())
    }
}

/// Google Drive sign-in state, read from the stored refresh token.
pub fn google_signed_in(settings_dir: &Path) -> Result<bool> {
    Ok(google_oauth::load_refresh_token(settings_dir)?.is_some())
}

/// Removes the stored Google Drive sign-in.
pub fn google_sign_out(settings_dir: &Path) -> Result<()> {
    google_oauth::delete_refresh_token(settings_dir)
}

/// The Agent API capabilities, in the order they are listed in the kernel.
pub fn api_capabilities() -> Vec<ApiCapability> {
    agent_api::capabilities()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_yields_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let settings = load(dir.path()).unwrap();
        assert_eq!(settings, AppSettings::default());
        assert_eq!(settings.folder.archive_mode, ArchiveMode::LocalOnly);
        assert!(!settings.folder.allow_remote);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = AppSettings::default();
        settings.folder.allow_remote = true;
        settings.nas.push(NasEntry { name: "office".into(), root: dir.path().join("nas") });
        save(dir.path(), &settings).unwrap();
        assert_eq!(load(dir.path()).unwrap(), settings);
    }

    #[test]
    fn broken_file_is_an_error_and_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = settings_path(dir.path());
        fs::write(&path, "{ not json").unwrap();
        assert!(load(dir.path()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn add_nas_needs_an_existing_writable_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = AppSettings::default();
        let missing = dir.path().join("missing");
        assert!(settings.add_nas("office", &missing).is_err());
        assert!(settings.nas.is_empty());

        let nas = dir.path().join("nas");
        fs::create_dir_all(&nas).unwrap();
        settings.add_nas("office", &nas).unwrap();
        assert_eq!(settings.nas.len(), 1);
        assert!(settings.add_nas("office", &nas).is_err(), "duplicate names are refused");
    }

    #[test]
    fn remove_nas_reports_whether_it_removed_anything() {
        let dir = tempfile::tempdir().unwrap();
        let nas = dir.path().join("nas");
        fs::create_dir_all(&nas).unwrap();
        let mut settings = AppSettings::default();
        settings.add_nas("office", &nas).unwrap();
        assert!(settings.remove_nas("office"));
        assert!(!settings.remove_nas("office"));
    }

    // The refresh token is kept in protected storage, which exists on Windows only.
    #[cfg(windows)]
    #[test]
    fn google_state_follows_the_stored_token() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!google_signed_in(dir.path()).unwrap());
        google_oauth::save_refresh_token(dir.path(), "token").unwrap();
        assert!(google_signed_in(dir.path()).unwrap());
        google_sign_out(dir.path()).unwrap();
        assert!(!google_signed_in(dir.path()).unwrap());
    }
}
