//! Command handler and worker thread of the LADON Explorer window.
//!
//! This is the only module of the window that calls the kernel. It requires the
//! `kernel` feature. Every command yields exactly one reply.

use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::io::{self, Read};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{FixedOffset, Local};
use ladon_explorer::app_settings::{self, AppSettings};
use ladon_explorer::engine::Engine;
use ladon_explorer::storage_rules::ArchiveMode;
use ladon_explorer::{cloud_view, folder_policy, google_agent, google_oauth, policy, shell, tagging, updater};

use crate::model;
use ladon_explorer::app_settings::FolderDefaults;
use ladon_explorer::provider::{provider_for_policy, FilesystemProvider, StorageProvider, TEAM_FOLDER_MISSING};
use std::ffi::c_void;
use std::ptr;

/// Largest version content loaded for a text diff, in bytes.
pub const DIFF_LIMIT_BYTES: u64 = 2 * 1024 * 1024;
/// Most diff lines kept in one reply.
pub const DIFF_MAX_LINES: usize = 4000;
/// Time budget of one text diff.
pub const DIFF_TIMEOUT: Duration = Duration::from_secs(2);
/// Most folder rows kept in one reply.
pub const LIST_LIMIT: usize = 5000;

pub const MSG_NO_WORKSPACE: &str = "请先打开或初始化一个工作区。";
pub const MSG_INVALID_PATH: &str =
    "该路径无效，或包含链接、重解析点，或位于工作区之外，已拒绝访问。";
pub const MSG_NOT_FOUND: &str = "找不到该文件、文件夹或版本。";
pub const MSG_NOT_CONFIRMED: &str = "需要先确认才能初始化该文件夹。";
pub const MSG_ROOT_REFUSED: &str =
    "不能把用户主目录本身作为工作区，请选择其中的子文件夹。";
pub const MSG_RULE_FILE_REFUSED: &str = "规则文件 .LADONignore 不作为历史记录对象。";
pub const MSG_INTERNAL_REFUSED: &str = "内部目录 .ladon 和 .git 不作为历史记录对象。";
pub const MSG_RULE_PARSE_FAILED: &str =
    "规则文件 .LADONignore 无法解析，已停止记录。请先修正该文件。";
pub const MSG_OPEN_FAILED: &str =
    "无法打开该工作区。请检查 .ladon 目录和 .LADONignore 规则文件是否完整。";
pub const MSG_INIT_FAILED: &str = "无法初始化该文件夹。请检查该文件夹的写入权限。";
pub const MSG_CLOUD_LIST_FAILED: &str = "无法读取云端文件列表。";
pub const MSG_CLOUD_FETCH_FAILED: &str =
    "无法从 Google Drive 取回这个文件。请确认已登录，并且本机设置了归档密钥（LADON_ARCHIVE_KEY_HEX）。";
pub const MSG_CLOUD_TOO_LARGE: &str = "文件超过 512 MiB，暂不支持从云端取回。";
pub const MSG_UPDATE_CHECK_FAILED: &str = "无法检查更新。请确认网络可以访问 GitHub，稍后再试。";
pub const MSG_UPDATE_DOWNLOAD_FAILED: &str = "无法下载更新，或下载的文件与发布页的校验值不符，已放弃安装。请稍后再试。";
pub const MSG_UPDATE_UNAVAILABLE: &str = "这个版本已不能用于更新，请重新检查更新。";
pub const MSG_UPDATE_START_FAILED: &str = "无法启动安装程序。LADON 没有做任何更改。";
pub const MSG_UPDATE_NO_FOLDER: &str = "找不到 LADON 的设置文件夹，无法保存更新。";
/// File in the settings folder that holds the root of the workspace opened last.
const LAST_WORKSPACE_FILE: &str = "last-workspace.txt";
pub const MSG_CLOUD_MARK_FAILED: &str = "无法为取回的文件加上来自网络的标记，已取消保存。";
/// The provider name the archive records use for Google Drive.
const CLOUD_PROVIDER: &str = "google_drive";
pub const MSG_DRIVE_INIT_FAILED: &str =
    "无法初始化该驱动器。请检查写入权限；访问系统盘等受保护位置时，请以管理员身份运行 LADON。";
pub const MSG_LIST_FAILED: &str = "无法读取该文件夹。";
pub const MSG_CAPTURE_FAILED: &str = "无法记录该文件，请稍后重试。";
pub const MSG_HISTORY_FAILED: &str = "无法读取该文件的历史。";
pub const MSG_DIFF_FAILED: &str = "无法读取这两个版本的内容。";
pub const MSG_INTERNAL: &str = "内部错误，操作未能完成。请重试；若再次出现，请重新打开应用。";
pub const MSG_DIFF_BINARY: &str = "二进制文件，不显示文本差异。";
pub const MSG_DIFF_NOT_UTF8: &str = "文件不是 UTF-8 文本，不显示文本差异。";
pub const MSG_DIFF_TOO_LARGE: &str = "文件超过 2 MiB，不显示文本差异。";
pub const MSG_DIFF_COLD: &str = "该版本的内容不在本地，暂不能比较。";
pub const MSG_DIFF_APPROXIMATE: &str = "差异计算超过 2 秒，结果可能不是最小改动。";
pub const MSG_DIFF_TRUNCATED: &str = "差异超过 4000 行，仅显示前 4000 行。";
pub const MSG_OPEN_FILE_FAILED: &str = "无法用关联程序打开该文件。";
pub const MSG_NAME_EXISTS: &str = "同名的文件或文件夹已存在。";
pub const MSG_RENAME_TRACKED: &str = "已记录历史的文件或文件夹暂不能重命名。";
pub const MSG_DELETE_FAILED: &str = "无法移入回收站，请稍后重试。";
pub const MSG_NAS_FOLDER_INVALID: &str = "请输入一个已存在的 NAS 文件夹的绝对路径。";
pub const MSG_SETTINGS_FAILED: &str = "无法保存设置，请检查 LADON 设置文件夹的写入权限。";
pub const MSG_ARCHIVE_KEY_MISSING: &str = "未设置归档密钥（环境变量 LADON_ARCHIVE_KEY_HEX）。";
pub const MSG_TOKEN_MISSING: &str =
    "尚未连接 Google Drive：请在“设置”页登录 Google 账户，或设置环境变量 LADON_GOOGLE_ACCESS_TOKEN。";
pub const MSG_SIGN_IN_FAILED: &str = "Google 登录未完成。请重试；需要详细原因时，可在终端运行 ladon google-login。";
pub const MSG_ARCHIVE_REFUSED: &str = "该内容被标记为敏感，不能发送到外部位置。";
pub const MSG_ARCHIVE_POLICY_REFUSED: &str =
    "该工作区的归档策略不允许发送到外部位置。可在“设置 → 文件夹常规设置”中修改并应用到当前工作区。";
pub const MSG_TEAM_FOLDER_MISSING: &str =
    "该工作区归档到团队云盘文件夹，但未设置环境变量 LADON_GOOGLE_FOLDER_ID。设置后请重新启动 LADON。";
pub const MSG_POLICY_READ_FAILED: &str = "无法读取该工作区的归档策略，外部归档已停止。重新应用默认值可修复。";
pub const MSG_POLICY_SAVE_FAILED: &str = "无法保存该工作区的归档策略，请检查 .ladon 文件夹的写入权限。";
pub const MSG_SETTINGS_BROKEN: &str = "LADON 设置文件无法读取，未初始化工作区。请先修正或删除 app_settings.json。";
pub const MSG_ARCHIVE_FAILED: &str = "无法归档该版本，请稍后重试。";
pub const MSG_RESTORE_DIVERGED: &str = "当前文件在工作区之外被修改，已停止恢复。请先记录当前版本后再恢复。";
pub const MSG_RESTORE_COLD: &str = "该版本的内容不在本地，请先选择归档位置。";
pub const MSG_RESTORE_FAILED: &str = "无法恢复该版本。";
pub const MSG_COPY_FAILED: &str = "无法复制该文件或文件夹，请检查该位置的写入权限。";
pub const MSG_REVEAL_FAILED: &str = "无法在资源管理器中显示该位置。";
pub const MSG_OPEN_WITH_FAILED: &str = "无法打开“打开方式”对话框。";
pub const MSG_COMPRESS_FAILED: &str = "无法压缩该文件或文件夹，请稍后重试。";
pub const MSG_SENSITIVE_FAILED: &str = "无法写入 .LADONignore 规则文件，请检查其写入权限。";
pub const MSG_RULES_FAILED: &str = "无法读取 .LADONignore 规则文件。";
pub const MSG_TAGS_FAILED: &str = "无法读取该文件，无法给出标签。";
pub const MSG_WINDOWS_ONLY: &str = "该操作只在 Windows 上可用。";

/// Name of the rule file in the workspace root.
const RULE_FILE: &str = model::RULE_FILE_NAME;
/// Metadata database of a workspace, relative to its root.
const META_DB: &str = ".ladon/meta.turso";
/// Entries that the kernel owns under a workspace root, checked in this order.
const OWNED_ENTRIES: [&str; 4] = [".ladon", META_DB, ".ladon/cas", RULE_FILE];
/// FILE_ATTRIBUTE_REPARSE_POINT from the Windows file attribute set.
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
/// FILE_ATTRIBUTE_HIDDEN and FILE_ATTRIBUTE_SYSTEM. Explorer leaves both out of its default view.
#[cfg(windows)]
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
#[cfg(windows)]
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;

/// Where a version is archived to, or restored from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveTarget {
    /// A folder that the filesystem provider writes encrypted objects into.
    Nas { folder: String },
    /// Google Drive, with the access token read from `LADON_GOOGLE_ACCESS_TOKEN`.
    GoogleDrive,
}

/// Where the cloud view reads its files from: the Google Drive archive, or the NAS folder archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloudSource {
    #[default]
    GoogleDrive,
    Nas,
}

impl CloudSource {
    /// The provider name that the archive records use for this source.
    pub fn provider_name(self) -> &'static str {
        match self {
            CloudSource::GoogleDrive => CLOUD_PROVIDER,
            CloudSource::Nas => NAS_PROVIDER,
        }
    }
}

/// The provider name the archive records use for the NAS folder.
const NAS_PROVIDER: &str = "nas";

/// What a cloud fetch is for: a copy in the Downloads folder, or a file to open from the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudPurpose {
    Download,
    Open,
}

/// One request from the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Open { path: String },
    Init { path: String, confirmed: bool },
    ListFolder { relative_dir: String },
    Capture { relative_path: String },
    LoadHistory { relative_path: String },
    LoadDiff { older_version_id: String, newer_version_id: String },
    ListDrives,
    /// Lists the drive rows again without changing the page. Used after a Google sign-in or sign-out.
    RefreshDrives,
    /// Lists the files of the open workspace that are archived to `source`, in one folder ("" for the top).
    /// Reads the index only.
    ListCloud { dir: String, source: CloudSource },
    /// Fetches one archived version from `source`: to the Downloads folder, or to the cache to open.
    FetchCloud { version_id: String, purpose: CloudPurpose, source: CloudSource },
    /// Asks GitHub for a newer LADON build. Reads the release list only; nothing is downloaded.
    CheckUpdate,
    /// Downloads the named release, checks it against its SHA-256, and starts the installer, which waits for
    /// this window to close. The window must close when `UpdateStarted` arrives.
    InstallUpdate { version: String },
    /// Opens a drive root as the workspace, initialising it first when it holds no database.
    OpenDrive { path: String },
    /// Lists the folders directly under one absolute directory path.
    ListSubfolders { path: String },
    /// Opens a file of the workspace with the program associated with its extension.
    OpenFile { relative_path: String },
    /// Creates one folder in an existing folder of the workspace.
    CreateFolder { relative_dir: String, name: String },
    /// Renames a file or folder within its parent folder.
    RenamePath { relative_path: String, new_name: String },
    /// Moves a file or folder of the workspace to the Recycle Bin.
    DeletePath { relative_path: String },
    /// Reads the settings page: NAS roots, folder defaults, Google Drive sign-in and API capabilities.
    LoadSettings,
    /// Adds a named NAS root. The directory must exist and accept writes.
    AddNas { name: String, path: String },
    /// Removes the NAS root with this name.
    RemoveNas { name: String },
    /// Stores the folder defaults. `archive_mode` is `local_only`, `personal_app_data` or `team_drive_folder`.
    SetFolderDefaults { archive_mode: String, allow_remote: bool },
    /// Reads the archive policy of the open workspace.
    LoadFolderPolicy,
    /// Replaces the archive policy of the open workspace with the saved folder defaults.
    ApplyFolderDefaults,
    /// Signs in to Google Drive through the login agent: the browser opens the Google page and the sign-in is stored.
    GoogleSignIn,
    /// Removes the stored Google Drive sign-in.
    GoogleSignOut,
    /// Archives one version to a target.
    ArchiveVersion { version_id: String, target: ArchiveTarget },
    /// Archives the latest recorded version of a file to a target: the right-click "add to" items.
    ArchiveFile { relative_path: String, target: ArchiveTarget },
    /// Restores one version over its file. `target` is the archive to read cold content from.
    RestoreVersion { version_id: String, target: Option<ArchiveTarget> },
    /// Gets the restore plan for preview (diff, authorization check).
    GetRestorePlan { version_id: String },
    /// Copies a file or folder into the same folder under a new name.
    CopyPath { relative_path: String },
    /// Selects a file or folder in Windows Explorer.
    RevealPath { relative_path: String },
    /// Shows the Windows "Open with" dialog for a file.
    OpenWith { relative_path: String },
    /// Compresses a file or folder into a ZIP archive in the same folder.
    CompressPath { relative_path: String },
    /// Adds a file or folder to the root `.LADONignore`, so that it is never sent outside the workspace.
    MarkSensitive { relative_path: String },
    /// Reads the root `.LADONignore` rule file.
    LoadRules,
    /// Tells whether the transfer rules exclude a workspace path.
    CheckRule { relative_path: String },
    /// Suggests tags for a file from its name and its text. Nothing leaves the machine.
    SuggestTags { relative_path: String },
    /// Builds a snapshot of the workspace files, as the FileSpace page shows it.
    LoadFileSpace,
    /// Reads the doc tasks and the doc annotations of the open workspace.
    LoadDocTasks,
    /// Previews the change made by the latest version of a file: the restore plan that would
    /// return it to the version before. Nothing is written.
    GetChangePlan { relative_path: String },
    /// Starts an interactive Hermes session for the open workspace, in a new console window.
    OpenInHermes,
}

/// One NAS root as the settings page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NasRow {
    pub name: String,
    pub root: String,
}

/// One Agent API capability as the settings page shows it. Listed only; nothing here changes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRow {
    pub name: String,
    pub status: String,
    pub requires_approval: bool,
}

/// The settings page. The Google Drive token itself is never part of it, only whether it is present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsView {
    pub nas: Vec<NasRow>,
    pub archive_mode: String,
    pub allow_remote: bool,
    /// A refresh token saved by `ladon google-login` is present.
    pub google_signed_in: bool,
    /// The environment variable `LADON_GOOGLE_ACCESS_TOKEN` is set. The archive uses this token.
    pub google_token_set: bool,
    pub api: Vec<ApiRow>,
}

/// Why a text diff is not shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffBlock {
    Binary,
    NotUtf8,
    TooLarge,
    Cold,
}

/// Category of a failed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailKind {
    NoWorkspace,
    InvalidPath,
    NotFound,
    NotConfirmed,
    Refused,
    Kernel,
    Internal,
}

/// Exactly one reply per command.
#[derive(Debug)]
pub enum Reply {
    Opened { root: String },
    NeedsInit { path: String },
    Folder { relative_dir: String, rows: Vec<model::BrowseRow>, truncated: bool },
    Captured { relative_path: String, version_no: i64, changed: bool },
    History {
        relative_path: String,
        versions: Vec<model::VersionRow>,
        chain_valid: bool,
        event_count: usize,
    },
    Diff { older_version_id: String, newer_version_id: String, diff: model::DiffResult },
    DiffUnavailable { older_version_id: String, newer_version_id: String, reason: DiffBlock },
    Drives { drives: Vec<model::DriveRow> },
    /// The reply to `RefreshDrives`: the same rows as `Drives`, without the page change.
    DriveRows { drives: Vec<model::DriveRow> },
    /// The reply to `ListCloud`: the folder shown and its rows. `opened` is set when the listing
    /// reopened the workspace that was opened last, because none was open.
    CloudListing { workspace: String, dir: String, entries: Vec<cloud_view::CloudEntry>, opened: bool, source: CloudSource },
    /// The reply to `FetchCloud`: the path the file was saved to, or the file that was opened.
    CloudFetched { purpose: CloudPurpose, path: String },
    /// The reply to `CheckUpdate`: the running version, and the newer version when GitHub has one.
    UpdateChecked { current: String, latest: Option<String> },
    /// The reply to `InstallUpdate`: the installer waits for this window to close, so the window closes now.
    UpdateStarted { version: String },
    /// The reply to `ListSubfolders`: the request path as given and the folder names, sorted by
    /// their lowercased text.
    Subfolders { path: String, names: Vec<String> },
    /// Reply to `OpenFile`: the program was started.
    FileOpened { relative_path: String },
    /// Reply to `CreateFolder`.
    Created { relative_path: String },
    /// Reply to `RenamePath`, with the new relative path.
    Renamed { relative_path: String },
    /// Reply to `DeletePath`.
    Deleted { relative_path: String },
    /// Reply to `ArchiveVersion`.
    Archived { version_id: String, provider: String, locator: String },
    /// Reply to `RestoreVersion`, with the version number now current.
    Restored { relative_path: String, version_no: i64 },
    /// Reply to `GetRestorePlan` with preview and authorization info.
    RestorePlan {
        file_path: String,
        target_version: i64,
        target_version_id: String,
        current_version: i64,
        target_exists: bool,
        hash_changed: bool,
        diff_preview: Option<(String, String)>,
        changed_sections: Vec<String>,
        requires_approval: bool,
        authorization_valid: bool,
        authorization_message: Option<String>,
    },
    /// Reply to every settings command: the whole settings page.
    Settings(SettingsView),
    /// Reply to `LoadFolderPolicy` and `ApplyFolderDefaults`. `archive_mode` is `None` for a workspace
    /// without a policy, which is not restricted.
    FolderPolicy { archive_mode: Option<String>, allow_remote: bool, applied: bool },
    /// Reply to `CopyPath`, with the relative path of the copy.
    Copied { relative_path: String },
    /// Reply to `RevealPath`.
    Revealed { relative_path: String },
    /// Reply to `OpenWith`: the dialog was started.
    OpenedWith { relative_path: String },
    /// Reply to `CompressPath`, with the relative path of the ZIP archive.
    Compressed { relative_path: String },
    /// Reply to `MarkSensitive`: the rule was added to the root rule file.
    Marked { relative_path: String },
    /// Reply to `LoadRules`: the text of the root rule file, or `None` when the file does not exist.
    Rules { text: Option<String> },
    /// Reply to `CheckRule`: `excluded` is true when the rules keep the path from transfers.
    RuleChecked { relative_path: String, excluded: bool },
    /// Reply to `SuggestTags`: the tags found, in the order of the rules.
    Tags { relative_path: String, tags: Vec<String> },
    /// Reply to `LoadFileSpace`: the snapshot id and its files, sorted by path.
    FileSpace { id: String, rows: Vec<model::FileSpaceRow> },
    /// Reply to `LoadDocTasks`: the tasks and the annotations, each in its own number order.
    /// `enabled` is false when the workspace has not had the doc tables migrated; the lists are
    /// then empty, and nothing is written to enable them.
    DocTasks { enabled: bool, tasks: Vec<model::DocTaskRow>, notes: Vec<model::DocNoteRow> },
    /// Reply to `OpenInHermes`: the console window with the Hermes launch was started. The
    /// session itself runs in that window, which asks for the disclosure consent.
    HermesOpened,
    Failed { kind: FailKind, message: String, detail: Option<String> },
}

/// Workspace state owned by the worker thread: the open engine, and the rule file
/// modification time that the engine's rules were loaded with.
pub struct State {
    engine: Option<Engine>,
    rule_mtime: Option<SystemTime>,
}

impl State {
    /// A state without an open workspace.
    pub fn new() -> State {
        State { engine: None, rule_mtime: None }
    }
}

/// Handle to the worker thread. Commands sent through it run one after another.
pub struct Worker {
    sender: Sender<Command>,
}

impl Worker {
    /// Starts the worker thread. `on_reply` receives every reply on that thread.
    pub fn spawn<F: Fn(Reply) + Send + 'static>(on_reply: F) -> Worker {
        let (sender, receiver) = mpsc::channel::<Command>();
        thread::spawn(move || run_worker(receiver, on_reply));
        Worker { sender }
    }

    /// Queues a command. Returns false when the worker thread has stopped.
    pub fn send(&self, command: Command) -> bool {
        self.sender.send(command).is_ok()
    }
}

fn run_worker<F: Fn(Reply)>(receiver: Receiver<Command>, on_reply: F) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok();
    let mut state = State::new();
    while let Ok(command) = receiver.recv() {
        let reply = match runtime.as_ref() {
            Some(runtime) => guard(|| runtime.block_on(handle(&mut state, command))),
            None => failed(FailKind::Internal, MSG_INTERNAL),
        };
        on_reply(reply);
    }
}

/// Runs one command and returns its reply. It does not catch panics; `guard` does.
pub async fn handle(state: &mut State, command: Command) -> Reply {
    match command {
        Command::Open { path } => open_workspace(state, &path).await,
        Command::Init { path, confirmed } => init_workspace(state, &path, confirmed).await,
        Command::ListFolder { relative_dir } => list_folder(state, &relative_dir).await,
        Command::Capture { relative_path } => capture_file(state, &relative_path).await,
        Command::LoadHistory { relative_path } => load_history(state, &relative_path).await,
        Command::LoadDiff { older_version_id, newer_version_id } => {
            load_diff(state, &older_version_id, &newer_version_id).await
        }
        Command::ListDrives => list_drives(),
        Command::RefreshDrives => Reply::DriveRows { drives: drive_rows_now() },
        Command::ListCloud { dir, source } => list_cloud(state, &dir, source).await,
        Command::CheckUpdate => check_update().await,
        Command::InstallUpdate { version } => install_update(&version).await,
        Command::FetchCloud { version_id, purpose, source } => fetch_cloud(state, &version_id, purpose, source).await,
        Command::OpenDrive { path } => open_drive(state, &path).await,
        Command::ListSubfolders { path } => list_subfolders(&path),
        Command::OpenFile { relative_path } => open_file(state, &relative_path),
        Command::CreateFolder { relative_dir, name } => create_folder(state, &relative_dir, &name),
        Command::RenamePath { relative_path, new_name } => rename_path(state, &relative_path, &new_name).await,
        Command::DeletePath { relative_path } => delete_path(state, &relative_path).await,
        Command::LoadSettings => in_settings_dir(|dir| finish(dir, load_with_migration(dir))),
        Command::AddNas { name, path } => mutate_settings(move |settings| {
            if !Path::new(&path).is_absolute() || !Path::new(&path).is_dir() {
                anyhow::bail!("{MSG_NAS_FOLDER_INVALID}");
            }
            settings.add_nas(&name, Path::new(&path))
        }),
        Command::RemoveNas { name } => mutate_settings(move |settings| {
            settings.remove_nas(&name);
            Ok(())
        }),
        Command::SetFolderDefaults { archive_mode, allow_remote } => mutate_settings(move |settings| {
            settings.folder.archive_mode = parse_archive_mode(&archive_mode)
                .ok_or_else(|| anyhow::anyhow!("未知的归档方式: {archive_mode}"))?;
            settings.folder.allow_remote = allow_remote;
            Ok(())
        }),
        Command::LoadFolderPolicy => load_folder_policy(state),
        Command::ApplyFolderDefaults => apply_folder_defaults(state),
        Command::GoogleSignOut => in_settings_dir(|dir| {
            finish(dir, app_settings::google_sign_out(dir).and_then(|()| load_with_migration(dir)))
        }),
        Command::GoogleSignIn => google_sign_in().await,
        Command::ArchiveVersion { version_id, target } => archive_version(state, &version_id, &target).await,
        Command::ArchiveFile { relative_path, target } => archive_file(state, &relative_path, &target).await,
        Command::RestoreVersion { version_id, target } => restore_version(state, &version_id, target.as_ref()).await,
        Command::GetRestorePlan { version_id } => get_restore_plan(state, &version_id).await,
        Command::CopyPath { relative_path } => copy_path(state, &relative_path),
        Command::RevealPath { relative_path } => reveal_path(state, &relative_path),
        Command::OpenWith { relative_path } => open_with(state, &relative_path),
        Command::CompressPath { relative_path } => compress_path(state, &relative_path),
        Command::MarkSensitive { relative_path } => mark_sensitive(state, &relative_path),
        Command::LoadRules => load_rules(state),
        Command::CheckRule { relative_path } => check_rule(state, &relative_path).await,
        Command::SuggestTags { relative_path } => suggest_tags(state, &relative_path),
        Command::LoadFileSpace => load_file_space(state).await,
        Command::LoadDocTasks => load_doc_tasks(state).await,
        Command::GetChangePlan { relative_path } => get_change_plan(state, &relative_path).await,
        Command::OpenInHermes => open_in_hermes(state),
    }
}

const MSG_FILE_SPACE_FAILED: &str = "无法读取工作区文件列表。";
const MSG_DOC_TASKS_FAILED: &str = "无法读取文档任务。";
const MSG_NO_CHANGE_TO_PLAN: &str = "该文件只有一个版本，没有可预览的变更。";
const MSG_HERMES_NOT_FOUND: &str = "找不到 ladon.exe。它需要与 ladon-gui.exe 放在同一文件夹。";
const MSG_HERMES_START_FAILED: &str = "无法启动 Hermes 控制台窗口。";

/// The `ladon.exe` beside this window, which runs the Hermes launch.
fn ladon_cli_path() -> Option<PathBuf> {
    let candidate = std::env::current_exe().ok()?.parent()?.join("ladon.exe");
    candidate.is_file().then_some(candidate)
}

/// Starts `ladon --root <workspace> hermes launch` in a new console window and does not wait for
/// it. The Hermes session, and its consent question, run in that window.
fn open_in_hermes(state: &State) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let Some(cli) = ladon_cli_path() else {
        return failed(FailKind::Kernel, MSG_HERMES_NOT_FOUND);
    };
    let mut command = std::process::Command::new(cli);
    command.arg("--root").arg(display_path(&engine.root)).arg("hermes").arg("launch");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        command.creation_flags(CREATE_NEW_CONSOLE);
    }
    match command.spawn() {
        Ok(child) => {
            // The window runs on its own; dropping the handle does not stop it.
            drop(child);
            Reply::HermesOpened
        }
        Err(_) => failed(FailKind::Kernel, MSG_HERMES_START_FAILED),
    }
}

/// The workspace files as a FileSpace snapshot. Each call takes a new snapshot id.
async fn load_file_space(state: &State) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let files = match engine.store.list_files().await {
        Ok(files) => files,
        Err(_) => return failed(FailKind::Kernel, MSG_FILE_SPACE_FAILED),
    };
    let space = ladon_explorer::workspace::FileSpace::from_files(&files);
    let mut rows: Vec<model::FileSpaceRow> = space
        .scope
        .iter()
        .map(|entry| model::FileSpaceRow {
            path: entry.path.clone(),
            version: entry.version,
            hash_prefix: entry.content_hash.chars().take(12).collect(),
        })
        .collect();
    rows.sort_by(|a, b| a.path.to_lowercase().cmp(&b.path.to_lowercase()));
    Reply::FileSpace { id: space.id, rows }
}

/// The doc tasks and annotations of the open workspace, in their numeric order.
async fn load_doc_tasks(state: &State) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let docs = ladon_explorer::doctask_store::DocStore::new(engine.store.clone());
    match docs.schema_current().await {
        Ok(true) => {}
        Ok(false) => return Reply::DocTasks { enabled: false, tasks: Vec::new(), notes: Vec::new() },
        Err(_) => return failed(FailKind::Kernel, MSG_DOC_TASKS_FAILED),
    }
    let mut tasks = match docs.tasks().await {
        Ok(tasks) => tasks,
        Err(_) => return failed(FailKind::Kernel, MSG_DOC_TASKS_FAILED),
    };
    let mut annotations = match docs.annotations().await {
        Ok(annotations) => annotations,
        Err(_) => return failed(FailKind::Kernel, MSG_DOC_TASKS_FAILED),
    };
    tasks.sort_by_key(|task| task.task_no);
    annotations.sort_by_key(|note| note.annotation_no);
    Reply::DocTasks {
        enabled: true,
        tasks: tasks
            .into_iter()
            .map(|task| model::DocTaskRow {
                number: task.task_no,
                title: task.title,
                status: task.status,
                owner: task.owner,
                priority: task.priority,
                section: task.anchor_section,
            })
            .collect(),
        notes: annotations
            .into_iter()
            .map(|note| model::DocNoteRow {
                number: note.annotation_no,
                author: note.author,
                section: note.section_key,
                text: note.text,
            })
            .collect(),
    }
}

/// The restore plan that would take a file from its latest version back to the one before it.
async fn get_change_plan(state: &State, relative_path: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative_path) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let file = match engine.store.find_path(&relative).await {
        Ok(Some(file)) if !file.deleted => file,
        Ok(_) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
        Err(_) => return failed(FailKind::Kernel, MSG_HISTORY_FAILED),
    };
    let mut versions = match engine.store.versions(&file.id).await {
        Ok(versions) => versions,
        Err(_) => return failed(FailKind::Kernel, MSG_HISTORY_FAILED),
    };
    versions.sort_by_key(|version| std::cmp::Reverse(version.number));
    match versions.get(1) {
        Some(previous) => get_restore_plan(state, &previous.id).await,
        None => failed(FailKind::NotFound, MSG_NO_CHANGE_TO_PLAN),
    }
}

/// Runs `f`; a panic becomes an internal failure reply without detail.
pub fn guard<F: FnOnce() -> Reply>(f: F) -> Reply {
    panic::catch_unwind(AssertUnwindSafe(f))
        .unwrap_or_else(|_| failed(FailKind::Internal, MSG_INTERNAL))
}

/// Message shown in place of a text diff that is not available.
pub fn diff_block_message(reason: DiffBlock) -> &'static str {
    match reason {
        DiffBlock::Binary => MSG_DIFF_BINARY,
        DiffBlock::NotUtf8 => MSG_DIFF_NOT_UTF8,
        DiffBlock::TooLarge => MSG_DIFF_TOO_LARGE,
        DiffBlock::Cold => MSG_DIFF_COLD,
    }
}

fn failed(kind: FailKind, message: &str) -> Reply {
    Reply::Failed { kind, message: message.to_string(), detail: None }
}

fn invalid_path() -> Reply {
    failed(FailKind::InvalidPath, MSG_INVALID_PATH)
}

fn workspace(state: &State) -> Result<&Engine, Reply> {
    state
        .engine
        .as_ref()
        .ok_or_else(|| failed(FailKind::NoWorkspace, MSG_NO_WORKSPACE))
}

/// Validates a workspace-relative path with `model::validate_relative`.
fn checked_relative(input: &str) -> Result<String, Reply> {
    model::validate_relative(input).map_err(|problem| match problem {
        model::PathProblem::Internal => failed(FailKind::Refused, MSG_INTERNAL_REFUSED),
        model::PathProblem::Absolute
        | model::PathProblem::Traversal
        | model::PathProblem::Invalid => invalid_path(),
    })
}

/// Components of a validated relative path; the empty path has none.
fn components_of(relative: &str) -> Vec<String> {
    if relative.is_empty() {
        Vec::new()
    } else {
        relative.split('/').map(str::to_owned).collect()
    }
}

/// Splits a validated relative path into its parent and its last component.
fn split_parent(relative: &str) -> (&str, &str) {
    relative.rsplit_once('/').unwrap_or(("", relative))
}

/// Path text for replies, without the verbatim prefix.
fn display_path(path: &Path) -> String {
    model::strip_extended_prefix(&path.to_string_lossy()).to_string()
}

/// Workspace-relative key with `/` separators for a path under `root`.
fn relative_key(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root)
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
}

/// Local UTC offset at the time of the command.
fn local_offset() -> FixedOffset {
    *Local::now().offset()
}

/// Modification time of the rule file, or None when it cannot be read.
fn rule_file_mtime(root: &Path) -> Option<SystemTime> {
    fs::metadata(root.join(RULE_FILE))
        .and_then(|meta| meta.modified())
        .ok()
}

#[cfg(windows)]
fn has_reparse_point(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn has_reparse_point(_meta: &Metadata) -> bool {
    false
}

/// True for entries with the Windows hidden or system attribute.
#[cfg(windows)]
fn is_hidden_or_system(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    (meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0
}

#[cfg(not(windows))]
fn is_hidden_or_system(_meta: &Metadata) -> bool {
    false
}

/// True for symbolic links and for entries with the reparse-point attribute.
fn is_link_or_reparse(meta: &Metadata) -> bool {
    meta.file_type().is_symlink() || has_reparse_point(meta)
}

/// Seconds since the Unix epoch of the modification time, when representable.
fn unix_seconds(meta: &Metadata) -> Option<i64> {
    let since_epoch = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_secs()).ok()
}

/// True when `canonical` is the user profile directory. The value of USERPROFILE is
/// compared in its canonical form; the value as set is compared when it cannot be
/// canonicalised. An unset USERPROFILE matches nothing.
fn is_profile_dir(canonical: &str) -> bool {
    let Some(profile) = std::env::var_os("USERPROFILE") else {
        return false;
    };
    let profile_text = match fs::canonicalize(Path::new(&profile)) {
        Ok(resolved) => resolved.to_string_lossy().into_owned(),
        Err(_) => profile.to_string_lossy().into_owned(),
    };
    model::same_directory(canonical, &profile_text)
}

/// A workspace root that passed the root candidate checks.
struct Candidate {
    root: PathBuf,
    initialised: bool,
}

/// Checks every component after the drive or root prefix with `model::check_component`.
///
/// The text after the prefix is split in the same way as a relative path: one leading
/// separator and one trailing separator are removed, and the rest is split on `\` and
/// `/`. Empty components are therefore checked too and give InvalidPath.
fn check_root_components(input: &str, path: &Path) -> Result<(), Reply> {
    let prefix_len = match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            if matches!(prefix.kind(), Prefix::DeviceNS(_)) {
                return Err(invalid_path());
            }
            match prefix.as_os_str().to_str() {
                Some(text) => text.len(),
                None => return Err(invalid_path()),
            }
        }
        _ => 0,
    };
    let rest = input.get(prefix_len..).ok_or_else(invalid_path)?;
    let is_separator = |c: char| c == '\\' || c == '/';
    let body = rest.strip_prefix(is_separator).unwrap_or(rest);
    let body = body.strip_suffix(is_separator).unwrap_or(body);
    if body.is_empty() {
        return Ok(());
    }
    for component in body.split(is_separator) {
        match model::check_component(component) {
            Ok(()) => {}
            Err(model::PathProblem::Internal) => {
                return Err(failed(FailKind::Refused, MSG_INTERNAL_REFUSED));
            }
            Err(_) => return Err(invalid_path()),
        }
    }
    Ok(())
}

/// Checks a directory path for `root_candidate` and `list_subfolders`: the path is absolute,
/// has no NUL character, passes `check_root_components`, and every entry from the top down to
/// the path is neither a link nor a reparse point. The path must be a directory. Returns the
/// rebuilt path. `io_message` is the message for an unexpected I/O failure of the command.
fn directory_path(input: &str, io_message: &'static str) -> Result<PathBuf, Reply> {
    if input.contains('\0') || !Path::new(input).is_absolute() {
        return Err(invalid_path());
    }
    check_root_components(input, Path::new(input))?;
    // Rebuilding the path from its components drops a trailing separator, so the
    // entry named by the path is the one that is checked.
    let path: PathBuf = Path::new(input).components().collect();
    let mut chain: Vec<&Path> = path
        .ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .filter(|ancestor| !matches!(ancestor.components().next_back(), Some(Component::Prefix(_))))
        .collect();
    chain.reverse();
    let mut last = None;
    for step in chain {
        match fs::symlink_metadata(step) {
            Ok(meta) => {
                if is_link_or_reparse(&meta) {
                    return Err(invalid_path());
                }
                last = Some(meta);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(failed(FailKind::NotFound, MSG_NOT_FOUND));
            }
            Err(_) => return Err(failed(FailKind::Kernel, io_message)),
        }
    }
    if !last.is_some_and(|meta| meta.is_dir()) {
        return Err(invalid_path());
    }
    Ok(path)
}

/// Root candidate checks used by Open, Init and OpenDrive. `io_message` is the message for an
/// unexpected I/O failure of the command.
fn root_candidate(input: &str, io_message: &'static str) -> Result<Candidate, Reply> {
    let path = directory_path(input, io_message)?;
    let root = fs::canonicalize(&path).map_err(|_| failed(FailKind::Kernel, io_message))?;
    let shown = root.to_string_lossy().into_owned();
    if is_profile_dir(&shown) {
        return Err(failed(FailKind::Refused, MSG_ROOT_REFUSED));
    }
    let initialised = owned_entries_state(&root, io_message)?;
    Ok(Candidate { root, initialised })
}

/// Checks the entries that the kernel owns under a candidate root. None may be a
/// symbolic link or reparse point. Returns whether the metadata database exists.
fn owned_entries_state(root: &Path, io_message: &'static str) -> Result<bool, Reply> {
    let mut initialised = false;
    for relative in OWNED_ENTRIES {
        match fs::symlink_metadata(root.join(relative)) {
            Ok(meta) => {
                if is_link_or_reparse(&meta) {
                    return Err(invalid_path());
                }
                if relative == META_DB {
                    initialised = true;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(failed(FailKind::Kernel, io_message)),
        }
    }
    Ok(initialised)
}

/// Walks `components` below `root`. Each component must exist, must not be a link or
/// reparse point, and must be a directory.
fn walk(root: &Path, components: &[String], io_message: &'static str) -> Result<PathBuf, Reply> {
    let mut current = root.to_path_buf();
    for name in components {
        current.push(name);
        let meta = match fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(failed(FailKind::NotFound, MSG_NOT_FOUND));
            }
            Err(_) => return Err(failed(FailKind::Kernel, io_message)),
        };
        if is_link_or_reparse(&meta) || !meta.is_dir() {
            return Err(invalid_path());
        }
    }
    Ok(current)
}

/// Classifies the entries of one directory without following links. An entry that cannot be
/// read, whose name is not valid Unicode, or that has the hidden or system attribute is left
/// out, and does not fail the listing. The directory itself must be readable.
fn read_entries(dir: &Path) -> Option<Vec<model::RawEntry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(dir).ok()? {
        let Ok(item) = item else { continue };
        let Ok(name) = item.file_name().into_string() else { continue };
        if name.eq_ignore_ascii_case(".ladon") || name.eq_ignore_ascii_case(".git") {
            continue;
        }
        let Ok(meta) = item.metadata() else { continue };
        if is_hidden_or_system(&meta) {
            continue;
        }
        let (kind, size, modified_unix) = if is_link_or_reparse(&meta) {
            (model::EntryKind::Link, 0, None)
        } else if meta.is_dir() {
            (model::EntryKind::Directory, 0, None)
        } else if meta.is_file() {
            (model::EntryKind::File, meta.len(), unix_seconds(&meta))
        } else {
            (model::EntryKind::Other, 0, None)
        };
        entries.push(model::RawEntry { name, kind, size, modified_unix });
    }
    Some(entries)
}

async fn open_workspace(state: &mut State, path: &str) -> Reply {
    match root_candidate(path, MSG_OPEN_FAILED) {
        Ok(candidate) => open_candidate(state, candidate).await,
        Err(reply) => reply,
    }
}

/// Opens an accepted root, or reports that it needs initialisation.
async fn open_candidate(state: &mut State, candidate: Candidate) -> Reply {
    if !candidate.initialised {
        return Reply::NeedsInit { path: display_path(&candidate.root) };
    }
    let rule_mtime = rule_file_mtime(&candidate.root);
    match Engine::open(&candidate.root).await {
        Ok(engine) => {
            let root = display_path(&engine.root);
            remember_workspace(&engine.root);
            state.engine = Some(engine);
            state.rule_mtime = rule_mtime;
            Reply::Opened { root }
        }
        Err(_) => failed(FailKind::Kernel, MSG_OPEN_FAILED),
    }
}

async fn init_workspace(state: &mut State, path: &str, confirmed: bool) -> Reply {
    if !confirmed {
        return failed(FailKind::NotConfirmed, MSG_NOT_CONFIRMED);
    }
    match root_candidate(path, MSG_INIT_FAILED) {
        Ok(candidate) => init_candidate(state, candidate, MSG_INIT_FAILED).await,
        Err(reply) => reply,
    }
}

/// Opens a drive root as the workspace. A root without a database is initialised first, without
/// a confirmation, because the double click on the drive is the request.
async fn open_drive(state: &mut State, path: &str) -> Reply {
    match root_candidate(path, MSG_OPEN_FAILED) {
        Ok(candidate) => init_candidate(state, candidate, MSG_DRIVE_INIT_FAILED).await,
        Err(reply) => reply,
    }
}

/// Opens an initialised candidate, or initialises it and opens it. `message` is the reply text
/// when the initialisation fails.
async fn init_candidate(state: &mut State, candidate: Candidate, message: &'static str) -> Reply {
    if candidate.initialised {
        return open_candidate(state, candidate).await;
    }
    let settings = settings_dir();
    if settings.as_deref().is_some_and(|dir| app_settings::load(dir).is_err()) {
        return failed(FailKind::Kernel, MSG_SETTINGS_BROKEN);
    }
    if folder_policy::prepare_new_workspace(&candidate.root, settings.as_deref()).is_err() {
        return failed(FailKind::Kernel, message);
    }
    let rule_mtime = rule_file_mtime(&candidate.root);
    match Engine::init(&candidate.root).await {
        Ok(engine) => {
            let root = display_path(&engine.root);
            remember_workspace(&engine.root);
            state.engine = Some(engine);
            state.rule_mtime = rule_mtime;
            Reply::Opened { root }
        }
        Err(_) => failed(FailKind::Kernel, message),
    }
}

/// Lists the folders directly under an absolute directory path, for the navigation tree. Files,
/// links, `.ladon`, `.git` and entries with the hidden or system attribute are left out. Nothing
/// is written and no workspace is needed.
fn list_subfolders(path: &str) -> Reply {
    let dir = match directory_path(path, MSG_LIST_FAILED) {
        Ok(dir) => dir,
        Err(reply) => return reply,
    };
    let Ok(read) = fs::read_dir(&dir) else {
        return failed(FailKind::Kernel, MSG_LIST_FAILED);
    };
    let mut names = Vec::new();
    for item in read {
        let Ok(item) = item else { continue };
        let Ok(name) = item.file_name().into_string() else { continue };
        if name.eq_ignore_ascii_case(".ladon") || name.eq_ignore_ascii_case(".git") {
            continue;
        }
        let Ok(meta) = item.metadata() else { continue };
        if is_link_or_reparse(&meta) || !meta.is_dir() || is_hidden_or_system(&meta) {
            continue;
        }
        names.push(name);
    }
    names.sort_by_key(|name| name.to_lowercase());
    Reply::Subfolders { path: path.to_string(), names }
}

/// Lists the drive letters present on this machine, with whether each drive root holds
/// an initialised workspace. Writes nothing and never fails; a drive that is not
/// present is left out.
fn list_drives() -> Reply {
    Reply::Drives { drives: drive_rows_now() }
}

/// The rows of the This PC page: the drive letters present on this machine, then the Google Drive
/// row while the account is signed in. The Google row is virtual and has no capacity to read.
fn drive_rows_now() -> Vec<model::DriveRow> {
    let mut pairs = Vec::new();
    for letter in 'A'..='Z' {
        let root_text = format!("{letter}:\\");
        let root = Path::new(&root_text);
        if root.is_dir() {
            pairs.push((letter, drive_initialised(root)));
        }
    }
    let mut drives = model::drive_rows(&pairs);
    for row in &mut drives {
        if let Some((free, total)) = drive_capacity(&row.root) {
            row.total_bytes = Some(total);
            row.free_bytes = Some(free);
        }
    }
    if google_connected() {
        drives.push(model::google_drive_row());
    }
    if nas_folder().is_some() {
        drives.push(model::nas_row());
    }
    drives
}

/// Lists the cloud files of the open workspace in one folder. Reads the local index only, so it needs no network.
/// With no workspace to read, the listing is empty rather than an error.
async fn list_cloud(state: &mut State, dir: &str, source: CloudSource) -> Reply {
    let empty = || Reply::CloudListing { workspace: String::new(), dir: String::new(), entries: Vec::new(), opened: false, source };
    // The NAS view needs a NAS folder; without one there is nothing to list.
    if source == CloudSource::Nas && nas_folder().is_none() {
        return empty();
    }
    let mut opened = false;
    if state.engine.is_none() {
        match reopen_remembered(state).await {
            Some(Reply::Opened { .. }) => opened = true,
            Some(other) => return other,
            None => return empty(),
        }
    }
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let dir = match checked_relative(dir) {
        Ok(dir) => dir,
        Err(reply) => return reply,
    };
    match cloud_view::collect(&engine.store, source.provider_name()).await {
        Ok(files) => {
            let entries = cloud_view::children(&files, &dir);
            Reply::CloudListing { workspace: display_path(&engine.root), dir, entries, opened, source }
        }
        Err(_) => failed(FailKind::Kernel, MSG_CLOUD_LIST_FAILED),
    }
}

/// The NAS folder that the archive buttons use: the first NAS root in the settings, when it is still a folder.
pub fn nas_folder() -> Option<String> {
    let dir = settings_dir()?;
    let settings = app_settings::load(&dir).ok()?;
    let root = settings.nas.first()?.root.clone();
    root.is_dir().then(|| root.display().to_string())
}

/// Opens the workspace that was opened last, so that the Google Drive row works after a restart.
/// `None` when there is none, or its folder is gone or not initialised: the row then lists nothing.
async fn reopen_remembered(state: &mut State) -> Option<Reply> {
    let root = remembered_workspace()?;
    match root_candidate(&root.to_string_lossy(), MSG_OPEN_FAILED) {
        Ok(candidate) if candidate.initialised => Some(open_candidate(state, candidate).await),
        _ => None,
    }
}

/// The version of this window. The update checks compare the releases with it.
fn running_version() -> updater::Version {
    updater::Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(updater::Version(0, 0, 0))
}

/// Folder that the installer puts LADON in. The update script starts the window from here afterwards.
fn install_folder() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("Programs").join("LADON"))
}

fn update_failed(message: &str, err: impl std::fmt::Display) -> Reply {
    Reply::Failed { kind: FailKind::Kernel, message: message.to_string(), detail: Some(format!("{err:#}")) }
}

/// Reads the release list and reports the newer version, if there is one.
async fn check_update() -> Reply {
    let current = running_version();
    match updater::latest_update(current).await {
        Ok(latest) => Reply::UpdateChecked {
            current: current.to_string(),
            latest: latest.map(|release| release.version.to_string()),
        },
        Err(err) => update_failed(MSG_UPDATE_CHECK_FAILED, err),
    }
}

/// Downloads the release named by `version` and checks it. Only then does the update script start, and it
/// installs after this window closes. Nothing is installed when a check or a download fails.
async fn install_update(version: &str) -> Reply {
    let Some(wanted) = updater::Version::parse(version) else {
        return failed(FailKind::Refused, MSG_UPDATE_UNAVAILABLE);
    };
    let release = match updater::latest_update(running_version()).await {
        Ok(Some(release)) if release.version == wanted => release,
        Ok(_) => return failed(FailKind::Refused, MSG_UPDATE_UNAVAILABLE),
        Err(err) => return update_failed(MSG_UPDATE_CHECK_FAILED, err),
    };
    let Some(settings) = settings_dir() else {
        return failed(FailKind::Kernel, MSG_UPDATE_NO_FOLDER);
    };
    let Some(install) = install_folder() else {
        return failed(FailKind::Kernel, MSG_UPDATE_NO_FOLDER);
    };
    let updates = settings.join("updates");
    let folder = updates.join(wanted.to_string());
    let zip = match updater::download_verified(&release, &folder).await {
        Ok(zip) => zip,
        Err(err) => return update_failed(MSG_UPDATE_DOWNLOAD_FAILED, err),
    };
    let script = match updater::write_apply_script(&updates) {
        Ok(script) => script,
        Err(err) => return update_failed(MSG_UPDATE_START_FAILED, err),
    };
    let stage = folder.join("stage");
    let log = updates.join(updater::UPDATE_LOG_NAME);
    let args = updater::ApplyArgs {
        window_pid: std::process::id(),
        zip: &zip,
        stage: &stage,
        install_dir: &install,
        log: &log,
    };
    match updater::start_apply(&script, &args) {
        Ok(()) => Reply::UpdateStarted { version: wanted.to_string() },
        Err(err) => update_failed(MSG_UPDATE_START_FAILED, err),
    }
}

/// Fetches one archived version from Google Drive. A download is saved to the Downloads folder. A file to open is
/// saved to the cache and started with Explorer, as a double click would start it. Either way the file is marked as
/// downloaded from the internet before it is used.
async fn fetch_cloud(state: &State, version_id: &str, purpose: CloudPurpose, source: CloudSource) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let version = match engine.store.version(version_id).await {
        Ok(Some(version)) => version,
        Ok(None) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
        Err(_) => return failed(FailKind::Kernel, MSG_CLOUD_FETCH_FAILED),
    };
    let relative = match engine.store.list_files().await {
        Ok(files) => files.into_iter().find(|file| file.id == version.file_id).map(|file| file.relative_path),
        Err(_) => None,
    };
    let Some(relative) = relative else {
        return failed(FailKind::NotFound, MSG_NOT_FOUND);
    };
    if version.byte_size > cloud_view::MAX_CLOUD_FETCH_BYTES {
        return failed(FailKind::Refused, MSG_CLOUD_TOO_LARGE);
    }
    let policy = match folder_policy::check_external(&engine.root) {
        Ok(policy) => policy,
        Err(_) => return failed(FailKind::Refused, MSG_ARCHIVE_POLICY_REFUSED),
    };
    let target = match source {
        CloudSource::GoogleDrive => ArchiveTarget::GoogleDrive,
        CloudSource::Nas => match nas_folder() {
            Some(folder) => ArchiveTarget::Nas { folder },
            None => return failed(FailKind::InvalidPath, MSG_NAS_FOLDER_INVALID),
        },
    };
    let provider = match provider_for(&target, policy.as_ref()) {
        Ok(provider) => provider,
        Err(reply) => return reply,
    };
    let bytes = match engine.load_version(version_id, Some(provider.as_ref())).await {
        Ok(bytes) => bytes,
        Err(_) => return failed(FailKind::Kernel, MSG_CLOUD_FETCH_FAILED),
    };
    let name = relative.rsplit('/').next().unwrap_or_default().to_string();
    let target = match purpose {
        CloudPurpose::Download => downloads_dir().map(|dir| unique_path(&dir, &name)),
        CloudPurpose::Open => cloud_cache_dir(&version.content_hash).map(|dir| dir.join(&name)),
    };
    let Some(target) = target else {
        return failed(FailKind::Kernel, MSG_CLOUD_FETCH_FAILED);
    };
    let written = match target.parent() {
        Some(parent) => fs::create_dir_all(parent),
        None => Ok(()),
    }
    .and_then(|()| fs::write(&target, &bytes));
    if written.is_err() {
        return failed(FailKind::Kernel, MSG_CLOUD_FETCH_FAILED);
    }
    if cloud_view::mark_from_internet(&target).is_err() {
        let _ = fs::remove_file(&target);
        return failed(FailKind::Kernel, MSG_CLOUD_MARK_FAILED);
    }
    let shown = display_path(&target);
    if purpose == CloudPurpose::Open {
        if !cfg!(windows) {
            return failed(FailKind::Refused, MSG_WINDOWS_ONLY);
        }
        match std::process::Command::new("explorer.exe").arg(&shown).spawn() {
            Ok(child) => drop(child),
            Err(_) => return failed(FailKind::Kernel, MSG_OPEN_FILE_FAILED),
        }
    }
    Reply::CloudFetched { purpose, path: shown }
}

/// The Downloads folder of the user, from `USERPROFILE`.
fn downloads_dir() -> Option<PathBuf> {
    let base = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty())?;
    Some(PathBuf::from(base).join("Downloads"))
}

/// Folder of the files opened from the cloud: `%LOCALAPPDATA%\LADON\cloud-cache\<start of the content hash>`.
/// Files are named by their content, so a second open of the same version reuses the same folder.
fn cloud_cache_dir(content_hash: &str) -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty())?;
    let key: String = content_hash.chars().filter(char::is_ascii_alphanumeric).take(16).collect();
    if key.is_empty() {
        return None;
    }
    Some(PathBuf::from(base).join("LADON").join("cloud-cache").join(key))
}

/// `dir\name`, or `dir\name (2).ext`, `(3)` and so on when a file with that name is already there.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|ext| ext.to_str());
    for number in 2..1000 {
        let candidate = match ext {
            Some(ext) => format!("{stem} ({number}).{ext}"),
            None => format!("{stem} ({number})"),
        };
        let path = dir.join(candidate);
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{stem} ({})", Local::now().timestamp_millis()))
}

/// True when `root` holds the metadata database as a regular file that is neither a
/// link nor a reparse point. Only that entry is checked.
fn drive_initialised(root: &Path) -> bool {
    fs::symlink_metadata(root.join(META_DB))
        .is_ok_and(|meta| meta.is_file() && !is_link_or_reparse(&meta))
}

/// Relative path of `name` inside `parent`, where `parent` is "" for the workspace root.
fn join_relative(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// Absolute path of an existing entry of the open workspace. The entry must not be a link or
/// reparse point, and its parent folder must be reachable without links. The rule file and the
/// internal folders are refused. The path is validated like every other workspace path.
fn existing_entry(engine: &Engine, relative: &str) -> Result<PathBuf, Reply> {
    let relative = checked_relative(relative)?;
    if relative.is_empty() {
        return Err(invalid_path());
    }
    let (parent, name) = split_parent(&relative);
    if name.eq_ignore_ascii_case(RULE_FILE) {
        return Err(failed(FailKind::Refused, MSG_RULE_FILE_REFUSED));
    }
    let dir = walk(&engine.root, &components_of(parent), MSG_LIST_FAILED)?;
    let path = dir.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if is_link_or_reparse(&meta) {
                return Err(invalid_path());
            }
            Ok(path)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Err(failed(FailKind::NotFound, MSG_NOT_FOUND)),
        Err(_) => Err(failed(FailKind::Kernel, MSG_LIST_FAILED)),
    }
}

/// Opens a regular file with the program that Windows associates with its extension. The
/// process is started with the file path as one argument and is not waited for.
fn open_file(state: &State, relative: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    match fs::metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return invalid_path(),
        Err(_) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
    }
    let shown = display_path(&path);
    let started = if cfg!(windows) {
        std::process::Command::new("explorer.exe").arg(&shown).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(&shown).spawn()
    };
    match started {
        Ok(child) => {
            drop(child);
            Reply::FileOpened { relative_path: relative.to_string() }
        }
        Err(_) => failed(FailKind::Kernel, MSG_OPEN_FILE_FAILED),
    }
}

/// Creates one folder in an existing folder of the open workspace. The name is checked as a
/// Windows file name, and an entry with the same name is never replaced.
fn create_folder(state: &State, relative_dir: &str, name: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative_dir) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    if let Err(message) = model::check_new_name(name) {
        return failed(FailKind::InvalidPath, message);
    }
    if name.eq_ignore_ascii_case(".ladon") || name.eq_ignore_ascii_case(".git") {
        return failed(FailKind::Refused, MSG_INTERNAL_REFUSED);
    }
    let dir = match walk(&engine.root, &components_of(&relative), MSG_LIST_FAILED) {
        Ok(dir) => dir,
        Err(reply) => return reply,
    };
    let target = dir.join(name);
    match fs::symlink_metadata(&target) {
        Ok(_) => return failed(FailKind::Refused, MSG_NAME_EXISTS),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return failed(FailKind::Kernel, MSG_LIST_FAILED),
    }
    match fs::create_dir(&target) {
        Ok(()) => Reply::Created { relative_path: join_relative(&relative, name) },
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => failed(FailKind::Refused, MSG_NAME_EXISTS),
        Err(_) => failed(FailKind::Kernel, MSG_LIST_FAILED),
    }
}

/// True when the ledger holds a current file at `relative` or below it.
async fn tracked_at_or_below(engine: &Engine, relative: &str) -> Result<bool, Reply> {
    let prefix = format!("{relative}/");
    let files = engine
        .store
        .list_files()
        .await
        .map_err(|_| failed(FailKind::Kernel, MSG_LIST_FAILED))?;
    Ok(files
        .iter()
        .any(|f| !f.deleted && (f.relative_path == relative || f.relative_path.starts_with(&prefix))))
}

/// Renames a file or folder within its parent folder. A path with a tracked file at or below it is
/// refused, because the ledger is keyed by path.
async fn rename_path(state: &State, relative: &str, new_name: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, &relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    if let Err(message) = model::check_new_name(new_name) {
        return failed(FailKind::InvalidPath, message);
    }
    if new_name.eq_ignore_ascii_case(".ladon") || new_name.eq_ignore_ascii_case(".git") {
        return failed(FailKind::Refused, MSG_INTERNAL_REFUSED);
    }
    match tracked_at_or_below(engine, &relative).await {
        Ok(false) => {}
        Ok(true) => return failed(FailKind::Refused, MSG_RENAME_TRACKED),
        Err(reply) => return reply,
    }
    let (parent, _) = split_parent(&relative);
    let Some(dir) = path.parent() else {
        return invalid_path();
    };
    let target = dir.join(new_name);
    match fs::symlink_metadata(&target) {
        Ok(_) => return failed(FailKind::Refused, MSG_NAME_EXISTS),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return failed(FailKind::Kernel, MSG_LIST_FAILED),
    }
    match fs::rename(&path, &target) {
        Ok(()) => Reply::Renamed { relative_path: join_relative(parent, new_name) },
        Err(_) => failed(FailKind::Kernel, MSG_LIST_FAILED),
    }
}

#[cfg(windows)]
#[repr(C)]
struct ShFileOpStructW {
    hwnd: *mut c_void,
    w_func: u32,
    p_from: *const u16,
    p_to: *const u16,
    f_flags: u16,
    f_any_operations_aborted: i32,
    h_name_mappings: *mut c_void,
    lpsz_progress_title: *const u16,
}

#[cfg(windows)]
#[link(name = "shell32")]
extern "system" {
    fn SHFileOperationW(lp_file_op: *mut ShFileOpStructW) -> i32;
}

#[cfg(windows)]
const FO_DELETE: u32 = 0x0003;
#[cfg(windows)]
const FOF_ALLOWUNDO: u16 = 0x0040;
#[cfg(windows)]
const FOF_NOCONFIRMATION: u16 = 0x0010;
#[cfg(windows)]
const FOF_SILENT: u16 = 0x0004;
#[cfg(windows)]
const FOF_WANTNUKEWARNING: u16 = 0x4000;
#[cfg(windows)]
const RECYCLE_FLAGS: u16 = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_WANTNUKEWARNING;

/// Moves one file or folder to the Recycle Bin. The shell confirmation is off because the window
/// asks the user before it sends the command. An item that cannot be recycled is still deleted
/// only after the shell prompt (FOF_WANTNUKEWARNING); a cancelled prompt returns false.
#[cfg(windows)]
fn move_to_recycle_bin(path: &Path) -> bool {
    let mut wide: Vec<u16> = display_path(path).encode_utf16().collect();
    wide.push(0);
    wide.push(0);
    let mut op = ShFileOpStructW {
        hwnd: ptr::null_mut(),
        w_func: FO_DELETE,
        p_from: wide.as_ptr(),
        p_to: ptr::null(),
        f_flags: RECYCLE_FLAGS,
        f_any_operations_aborted: 0,
        h_name_mappings: ptr::null_mut(),
        lpsz_progress_title: ptr::null(),
    };
    // SAFETY: `op` and the wide buffer, which is double-null-terminated, outlive the call.
    let result = unsafe { SHFileOperationW(&mut op) };
    result == 0 && op.f_any_operations_aborted == 0
}

#[cfg(not(windows))]
fn move_to_recycle_bin(_path: &Path) -> bool {
    false
}

/// Moves a file or folder of the open workspace to the Recycle Bin. Tracked files below the
/// path are marked deleted in the ledger after the move.
async fn delete_path(state: &State, relative: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, &relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    let files = match engine.store.list_files().await {
        Ok(files) => files,
        Err(_) => return failed(FailKind::Kernel, MSG_LIST_FAILED),
    };
    let prefix = format!("{relative}/");
    let tracked: Vec<_> = files
        .into_iter()
        .filter(|f| !f.deleted && (f.relative_path == relative || f.relative_path.starts_with(&prefix)))
        .collect();
    if !move_to_recycle_bin(&path) {
        return failed(FailKind::Kernel, MSG_DELETE_FAILED);
    }
    for file in &tracked {
        if engine.store.mark_deleted(file, "human", "moved to recycle bin").await.is_err() {
            return failed(FailKind::Kernel, MSG_DELETE_FAILED);
        }
    }
    Reply::Deleted { relative_path: relative }
}

/// Free and total bytes of the volume of a drive root, or None when the call fails.
#[cfg(windows)]
fn drive_capacity(root: &str) -> Option<(u64, u64)> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }
    let mut wide: Vec<u16> = root.encode_utf16().collect();
    wide.push(0);
    let mut free_to_caller: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    // SAFETY: the wide string is null-terminated and the output pointers are valid for writes.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_to_caller, &mut total, &mut total_free) };
    (ok != 0).then_some((free_to_caller, total))
}

#[cfg(not(windows))]
fn drive_capacity(_root: &str) -> Option<(u64, u64)> {
    None
}

/// Folder that holds the LADON settings: `LADON_SETTINGS_DIR` when set, otherwise `%LOCALAPPDATA%\LADON`.
fn settings_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LADON_SETTINGS_DIR") {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("LADON"))
}

/// Records the root of an opened workspace in the settings folder. Failing to record it is not an error:
/// the workspace still opens, and only the Google Drive row cannot reopen it.
fn remember_workspace(root: &Path) {
    if let Some(dir) = settings_dir() {
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join(LAST_WORKSPACE_FILE), root.to_string_lossy().as_bytes());
    }
}

/// The root of the workspace opened last, when that folder still exists.
fn remembered_workspace() -> Option<PathBuf> {
    let text = fs::read_to_string(settings_dir()?.join(LAST_WORKSPACE_FILE)).ok()?;
    let path = PathBuf::from(text.trim());
    path.is_dir().then_some(path)
}

/// Runs a settings action in the settings folder, or reports that there is none.
fn in_settings_dir(run: impl FnOnce(&Path) -> Reply) -> Reply {
    match settings_dir() {
        Some(dir) => run(&dir),
        None => failed(FailKind::Kernel, MSG_SETTINGS_FAILED),
    }
}

/// Settings key of an archive mode, as the settings page and the commands use it.
fn archive_mode_key(mode: ArchiveMode) -> &'static str {
    match mode {
        ArchiveMode::LocalOnly => "local_only",
        ArchiveMode::PersonalAppData => "personal_app_data",
        ArchiveMode::TeamDriveFolder => "team_drive_folder",
    }
}

fn parse_archive_mode(key: &str) -> Option<ArchiveMode> {
    match key {
        "local_only" => Some(ArchiveMode::LocalOnly),
        "personal_app_data" => Some(ArchiveMode::PersonalAppData),
        "team_drive_folder" => Some(ArchiveMode::TeamDriveFolder),
        _ => None,
    }
}

/// Loads the settings. A NAS folder saved by an earlier version (`nas-folder.txt`) is moved into the
/// settings once, and its file is renamed so that removing the NAS later does not bring it back.
fn load_with_migration(dir: &Path) -> anyhow::Result<AppSettings> {
    let mut settings = app_settings::load(dir)?;
    let legacy = dir.join("nas-folder.txt");
    if settings.nas.is_empty() && legacy.is_file() {
        let first = fs::read_to_string(&legacy)
            .ok()
            .and_then(|text| text.lines().next().map(|line| line.trim().to_string()))
            .unwrap_or_default();
        let path = Path::new(&first);
        if path.is_absolute() && path.is_dir() {
            // An unwritable folder is not imported; its file is kept under the new name below.
            let _ = settings.add_nas("默认 NAS", path);
        }
        app_settings::save(dir, &settings)?;
        fs::rename(&legacy, dir.join("nas-folder.txt.migrated"))?;
    }
    Ok(settings)
}

/// Whether the environment variable with the Google Drive access token is set. Only presence is read.
fn google_env_token_set() -> bool {
    std::env::var_os("LADON_GOOGLE_ACCESS_TOKEN").is_some_and(|value| !value.is_empty())
}

/// Whether Google Drive can be used: the environment token is set, or a sign-in is saved.
fn google_connected() -> bool {
    google_env_token_set() || settings_dir().is_some_and(|dir| app_settings::google_signed_in(&dir).unwrap_or(false))
}

fn settings_view(dir: &Path, settings: &AppSettings) -> anyhow::Result<SettingsView> {
    Ok(SettingsView {
        nas: settings
            .nas
            .iter()
            .map(|entry| NasRow { name: entry.name.clone(), root: entry.root.display().to_string() })
            .collect(),
        archive_mode: archive_mode_key(settings.folder.archive_mode).to_string(),
        allow_remote: settings.folder.allow_remote,
        google_signed_in: app_settings::google_signed_in(dir)?,
        google_token_set: google_env_token_set(),
        api: app_settings::api_capabilities()
            .into_iter()
            .map(|cap| ApiRow {
                name: cap.name.to_string(),
                status: cap.status.to_string(),
                requires_approval: cap.requires_approval,
            })
            .collect(),
    })
}

/// Time the browser has to finish the Google sign-in.
const SIGN_IN_WAIT: Duration = Duration::from_secs(300);

/// Signs in through the login agent and stores the refresh token in the settings folder. The browser opens the
/// Google page. The reply comes when the sign-in completes, fails or times out. The messages stay fixed: they never
/// carry provider text or tokens.
async fn google_sign_in() -> Reply {
    let Some(dir) = settings_dir() else {
        return failed(FailKind::Kernel, MSG_SETTINGS_FAILED);
    };
    let Ok(base) = google_agent::agent_base_url() else {
        return failed(FailKind::Kernel, MSG_SIGN_IN_FAILED);
    };
    let appdata = google_oauth::appdata_mode_from_env();
    match google_agent::login(&base, appdata, SIGN_IN_WAIT, open_sign_in_page).await {
        Ok(refresh_token) => match google_oauth::save_refresh_token(&dir, &refresh_token) {
            Ok(()) => finish(&dir, load_with_migration(&dir)),
            Err(_) => failed(FailKind::Kernel, MSG_SETTINGS_FAILED),
        },
        Err(_) => failed(FailKind::Kernel, MSG_SIGN_IN_FAILED),
    }
}

/// Opens the Google sign-in page in the default browser. The address is never shown.
fn open_sign_in_page(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("rundll32.exe")
            .arg("url.dll,FileProtocolHandler")
            .arg(url)
            .spawn();
    }
    #[cfg(not(windows))]
    let _ = url;
}

/// Turns the outcome of a settings action into the reply. A broken settings file is shown with its own message.
fn finish(dir: &Path, settings: anyhow::Result<AppSettings>) -> Reply {
    match settings.and_then(|settings| settings_view(dir, &settings)) {
        Ok(view) => Reply::Settings(view),
        Err(err) => failed(FailKind::Kernel, &format!("{err:#}")),
    }
}

/// Loads the settings, applies one change and saves them. Nothing is saved when the change fails.
fn mutate_settings(change: impl FnOnce(&mut AppSettings) -> anyhow::Result<()>) -> Reply {
    in_settings_dir(|dir| {
        let settings = load_with_migration(dir).and_then(|mut settings| {
            change(&mut settings)?;
            app_settings::save(dir, &settings)?;
            Ok(settings)
        });
        finish(dir, settings)
    })
}

/// The archive policy of the open workspace.
fn load_folder_policy(state: &State) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    match folder_policy::load(&engine.root) {
        Ok(policy) => folder_policy_reply(policy.as_ref(), false),
        Err(_) => failed(FailKind::Kernel, MSG_POLICY_READ_FAILED),
    }
}

/// Copies the saved folder defaults into the open workspace.
fn apply_folder_defaults(state: &State) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    in_settings_dir(|dir| {
        let defaults = match app_settings::load(dir) {
            Ok(settings) => settings.folder,
            Err(err) => return failed(FailKind::Kernel, &format!("{err:#}")),
        };
        match folder_policy::save(&engine.root, &defaults) {
            Ok(()) => folder_policy_reply(Some(&defaults), true),
            Err(_) => failed(FailKind::Kernel, MSG_POLICY_SAVE_FAILED),
        }
    })
}

fn folder_policy_reply(policy: Option<&FolderDefaults>, applied: bool) -> Reply {
    Reply::FolderPolicy {
        archive_mode: policy.map(|policy| archive_mode_key(policy.archive_mode).to_string()),
        allow_remote: policy.is_none_or(|policy| policy.allow_remote),
        applied,
    }
}

/// Provider of an archive target. A NAS folder must exist; the Google Drive token must be set.
/// The workspace policy selects the Google Drive location.
fn provider_for(target: &ArchiveTarget, policy: Option<&FolderDefaults>) -> Result<Box<dyn StorageProvider>, Reply> {
    match target {
        ArchiveTarget::Nas { folder } => {
            let path = PathBuf::from(folder);
            if !path.is_absolute() || !path.is_dir() {
                return Err(failed(FailKind::InvalidPath, MSG_NAS_FOLDER_INVALID));
            }
            Ok(Box::new(FilesystemProvider::new("nas", path)))
        }
        ArchiveTarget::GoogleDrive => {
            if !google_connected() {
                return Err(failed(FailKind::Kernel, MSG_TOKEN_MISSING));
            }
            provider_for_policy("google_drive", None, policy).map_err(|err| {
                let missing = err.to_string() == TEAM_FOLDER_MISSING;
                failed(FailKind::Kernel, if missing { MSG_TEAM_FOLDER_MISSING } else { MSG_ARCHIVE_FAILED })
            })
        }
    }
}

/// Archives one version to the target. Sensitive content is refused by the kernel policy.
/// The root rule file is reloaded first, so a rule edited after open or the last capture applies here.
async fn archive_version(state: &mut State, version_id: &str, target: &ArchiveTarget) -> Reply {
    let State { engine, rule_mtime } = state;
    let Some(engine) = engine.as_ref() else {
        return failed(FailKind::NoWorkspace, MSG_NO_WORKSPACE);
    };
    // The kernel checks the policy again; here it gives the reason before the key and the target do.
    let policy = match folder_policy::load(&engine.root) {
        Ok(policy) => policy,
        Err(_) => return failed(FailKind::Refused, MSG_POLICY_READ_FAILED),
    };
    if policy.as_ref().is_some_and(|policy| !folder_policy::allows_external(policy)) {
        return failed(FailKind::Refused, MSG_ARCHIVE_POLICY_REFUSED);
    }
    if std::env::var_os("LADON_ARCHIVE_KEY_HEX").is_none_or(|value| value.is_empty()) {
        return failed(FailKind::Kernel, MSG_ARCHIVE_KEY_MISSING);
    }
    let provider = match provider_for(target, policy.as_ref()) {
        Ok(provider) => provider,
        Err(reply) => return reply,
    };
    let mtime = rule_file_mtime(&engine.root);
    if engine.reload_policy().is_err() {
        // Cleared, so the next capture reloads the rules even if the file returns with its earlier time.
        *rule_mtime = None;
        return failed(FailKind::Refused, MSG_RULE_PARSE_FAILED);
    }
    *rule_mtime = mtime;
    match engine.archive_version(version_id, provider.as_ref(), false).await {
        Ok(object) => Reply::Archived {
            version_id: version_id.to_string(),
            provider: object.provider,
            locator: object.provider_locator,
        },
        Err(err) => {
            let text = format!("{err:#}");
            if text.contains("sensitive") || text.contains("denies external") {
                failed(FailKind::Refused, MSG_ARCHIVE_REFUSED)
            } else if text.contains("unknown version") {
                failed(FailKind::NotFound, MSG_NOT_FOUND)
            } else {
                failed(FailKind::Kernel, MSG_ARCHIVE_FAILED)
            }
        }
    }
}

/// Archives the latest version of a file. A file that is not recorded yet is recorded first, so that it
/// has a version to archive, the way the "添加到" items of the context menu expect.
async fn archive_file(state: &mut State, relative_path: &str, target: &ArchiveTarget) -> Reply {
    let relative = match checked_relative(relative_path) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let tracked = {
        let engine = match workspace(state) {
            Ok(engine) => engine,
            Err(reply) => return reply,
        };
        match engine.store.find_path(&relative).await {
            Ok(Some(file)) => !file.deleted,
            Ok(None) => false,
            Err(_) => return failed(FailKind::Kernel, MSG_ARCHIVE_FAILED),
        }
    };
    if !tracked {
        match capture_file(state, relative_path).await {
            Reply::Captured { .. } => {}
            other => return other,
        }
    }
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let file = match engine.store.find_path(&relative).await {
        Ok(Some(file)) if !file.deleted => file,
        Ok(_) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
        Err(_) => return failed(FailKind::Kernel, MSG_ARCHIVE_FAILED),
    };
    let version = match engine.store.latest_version(&file.id).await {
        Ok(Some(version)) => version,
        Ok(None) => return failed(FailKind::Kernel, MSG_ARCHIVE_FAILED),
        Err(_) => return failed(FailKind::Kernel, MSG_ARCHIVE_FAILED),
    };
    archive_version(state, &version.id, target).await
}

/// Gets the restore plan for preview (diff, authorization check).
async fn get_restore_plan(state: &State, version_id: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    match engine.restore_plan(version_id).await {
        Ok(plan) => Reply::RestorePlan {
            file_path: plan.file_path,
            target_version: plan.target_version,
            target_version_id: plan.target_version_id,
            current_version: plan.current_version,
            target_exists: plan.target_exists,
            hash_changed: plan.hash_changed,
            diff_preview: plan.diff_preview,
            changed_sections: plan.changed_sections,
            requires_approval: plan.requires_approval,
            authorization_valid: plan.authorization_valid,
            authorization_message: plan.authorization_message,
        },
        Err(err) => {
            let text = format!("{err:#}");
            if text.contains("unknown version") {
                failed(FailKind::NotFound, MSG_NOT_FOUND)
            } else {
                failed(FailKind::Kernel, MSG_RESTORE_FAILED)
            }
        }
    }
}

/// Name for a copy or an archive in `dir`: `stem marker ext`, then `stem marker 2 ext`, `stem marker 3 ext`,
/// and so on up to 999. `None` when every candidate is taken.
fn free_name(dir: &Path, stem: &str, marker: &str, ext: &str) -> Option<String> {
    for number in 1..=999u32 {
        let name = if number == 1 {
            format!("{stem}{marker}{ext}")
        } else {
            format!("{stem}{marker} {number}{ext}")
        };
        let free = matches!(
            fs::symlink_metadata(dir.join(&name)),
            Err(ref err) if err.kind() == io::ErrorKind::NotFound
        );
        if free {
            return Some(name);
        }
    }
    None
}

/// Splits a file name at its last dot: `report.txt` gives `report` and `.txt`. A name without a dot, or
/// with the dot first, is all stem.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    }
}

/// Copies a file or a folder into the same folder under a new name: `name 副本.ext`, or `name 副本 2.ext`
/// when that name is taken. Links and reparse points are not copied. The copy is not recorded, so it
/// starts as an untracked entry.
fn copy_path(state: &State, relative: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, &relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    let is_dir = match fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => true,
        Ok(meta) if meta.is_file() => false,
        Ok(_) => return invalid_path(),
        Err(_) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
    };
    let (parent, name) = split_parent(&relative);
    let Some(dir) = path.parent() else {
        return invalid_path();
    };
    let (stem, ext) = if is_dir { (name, "") } else { split_extension(name) };
    let Some(copy_name) = free_name(dir, stem, " 副本", ext) else {
        return failed(FailKind::Refused, MSG_NAME_EXISTS);
    };
    let target = dir.join(&copy_name);
    let copied = if is_dir {
        copy_tree(&path, &target)
    } else {
        fs::copy(&path, &target).map(|_| ())
    };
    match copied {
        Ok(()) => Reply::Copied { relative_path: join_relative(parent, &copy_name) },
        Err(_) => {
            // The name was free before the copy started, so only the partial copy is removed.
            let _ = if is_dir { fs::remove_dir_all(&target) } else { fs::remove_file(&target) };
            failed(FailKind::Kernel, MSG_COPY_FAILED)
        }
    }
}

/// Copies a folder tree. Links, reparse points, `.ladon` and `.git` are skipped and never followed.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let text = name.to_string_lossy();
        if text.eq_ignore_ascii_case(".ladon") || text.eq_ignore_ascii_case(".git") {
            continue;
        }
        let source = entry.path();
        let meta = fs::symlink_metadata(&source)?;
        if is_link_or_reparse(&meta) {
            continue;
        }
        let destination = to.join(&name);
        if meta.is_dir() {
            copy_tree(&source, &destination)?;
        } else if meta.is_file() {
            fs::copy(&source, &destination)?;
        }
    }
    Ok(())
}

/// Selects a file or a folder in Windows Explorer. The window does not wait for Explorer.
fn reveal_path(state: &State, relative: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, &relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    match shell::open_in_explorer(&path) {
        Ok(()) => Reply::Revealed { relative_path: relative },
        Err(_) => failed(FailKind::Kernel, MSG_REVEAL_FAILED),
    }
}

/// Shows the Windows "Open with" dialog for a file. The dialog is not waited for.
fn open_with(state: &State, relative: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, &relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    match fs::metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return invalid_path(),
        Err(_) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
    }
    if !cfg!(windows) {
        return failed(FailKind::Refused, MSG_WINDOWS_ONLY);
    }
    let shown = display_path(&path);
    match std::process::Command::new("rundll32.exe")
        .arg("shell32.dll,OpenAs_RunDLL")
        .arg(&shown)
        .spawn()
    {
        Ok(child) => {
            drop(child);
            Reply::OpenedWith { relative_path: relative }
        }
        Err(_) => failed(FailKind::Kernel, MSG_OPEN_WITH_FAILED),
    }
}

/// Compresses a file or a folder into `name.zip` in the same folder, or `name 2.zip` when that name is
/// taken. Windows PowerShell runs `Compress-Archive`. The two paths reach it as environment variables, so
/// no path text is parsed as a command.
fn compress_path(state: &State, relative: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, &relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    let is_dir = match fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => true,
        Ok(meta) if meta.is_file() => false,
        Ok(_) => return invalid_path(),
        Err(_) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
    };
    if !cfg!(windows) {
        return failed(FailKind::Refused, MSG_WINDOWS_ONLY);
    }
    let (parent, name) = split_parent(&relative);
    let Some(dir) = path.parent() else {
        return invalid_path();
    };
    let stem = if is_dir { name } else { split_extension(name).0 };
    let Some(archive_name) = free_name(dir, stem, "", ".zip") else {
        return failed(FailKind::Refused, MSG_NAME_EXISTS);
    };
    let archive = dir.join(&archive_name);
    let mut command = std::process::Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Compress-Archive -LiteralPath $env:LADON_ARCHIVE_SOURCE -DestinationPath $env:LADON_ARCHIVE_TARGET",
        ])
        .env("LADON_ARCHIVE_SOURCE", &path)
        .env("LADON_ARCHIVE_TARGET", &archive)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no PowerShell console opens over the window.
        command.creation_flags(0x0800_0000);
    }
    let done = matches!(command.status(), Ok(status) if status.success()) && archive.is_file();
    if done {
        Reply::Compressed { relative_path: join_relative(parent, &archive_name) }
    } else {
        let _ = fs::remove_file(&archive);
        failed(FailKind::Kernel, MSG_COMPRESS_FAILED)
    }
}

/// Adds a file or a folder to the root `.LADONignore`, then reloads the rules so that the next transfer
/// already sees the rule. Data that was sent before is not taken back.
fn mark_sensitive(state: &mut State, relative: &str) -> Reply {
    let State { engine, rule_mtime } = state;
    let Some(engine) = engine.as_ref() else {
        return failed(FailKind::NoWorkspace, MSG_NO_WORKSPACE);
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, &relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    if policy::add_sensitive(&engine.root, &path).is_err() {
        return failed(FailKind::Kernel, MSG_SENSITIVE_FAILED);
    }
    if engine.reload_policy().is_err() {
        *rule_mtime = None;
        return failed(FailKind::Refused, MSG_RULE_PARSE_FAILED);
    }
    *rule_mtime = rule_file_mtime(&engine.root);
    Reply::Marked { relative_path: relative }
}

/// Largest root rule file that the window reads.
const RULES_MAX_BYTES: u64 = 256 * 1024;

/// Reads the root rule file for the rules page. A missing file gives `None`, which the page reports.
fn load_rules(state: &State) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let path = engine.root.join(RULE_FILE);
    match fs::metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Reply::Rules { text: None },
        Ok(meta) if meta.is_file() && meta.len() <= RULES_MAX_BYTES => match fs::read_to_string(&path) {
            Ok(text) => Reply::Rules { text: Some(text) },
            Err(_) => failed(FailKind::Kernel, MSG_RULES_FAILED),
        },
        _ => failed(FailKind::Kernel, MSG_RULES_FAILED),
    }
}

/// Tells whether the transfer rules keep a workspace path from transfers, with the same decision that
/// the transfer gate takes. A rule file that cannot be loaded is reported as an error.
async fn check_rule(state: &State, relative: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    if relative.is_empty() {
        return invalid_path();
    }
    if engine.refresh_policy_if_stale().is_err() {
        return failed(FailKind::Refused, MSG_RULE_PARSE_FAILED);
    }
    match engine.remote_path_allowed(Path::new(&relative)).await {
        Ok(allowed) => Reply::RuleChecked { relative_path: relative, excluded: !allowed },
        Err(_) => failed(FailKind::Kernel, MSG_RULES_FAILED),
    }
}

/// Largest part of a file that the tag suggestion reads, in bytes.
const TAG_SAMPLE_BYTES: u64 = 64 * 1024;

/// Suggests tags for a file from its name and the start of its text, with the local rules of the kernel.
/// Nothing is sent anywhere.
fn suggest_tags(state: &State, relative: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let path = match existing_entry(engine, &relative) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    match fs::metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return invalid_path(),
        Err(_) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
    }
    let Some(text) = read_sample(&path) else {
        return failed(FailKind::Kernel, MSG_TAGS_FAILED);
    };
    let tags = tagging::heuristic_tags(&relative, &text);
    Reply::Tags { relative_path: relative, tags }
}

/// Reads at most `TAG_SAMPLE_BYTES` bytes of a file as text. Bytes that are not UTF-8 are replaced, so a
/// binary file gives a text that holds only the characters that were valid.
fn read_sample(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(TAG_SAMPLE_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Restores a version over its file. The window sends this only after the user confirmed it.
async fn restore_version(state: &State, version_id: &str, target: Option<&ArchiveTarget>) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let provider = match target.map(|target| provider_for(target, None)).transpose() {
        Ok(provider) => provider,
        Err(reply) => return reply,
    };
    let version = match engine.store.version(version_id).await {
        Ok(Some(version)) => version,
        Ok(None) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
        Err(_) => return failed(FailKind::Kernel, MSG_RESTORE_FAILED),
    };
    let relative = match engine.store.list_files().await {
        Ok(files) => files.into_iter().find(|f| f.id == version.file_id).map(|f| f.relative_path),
        Err(_) => None,
    };
    let Some(relative) = relative else {
        return failed(FailKind::NotFound, MSG_NOT_FOUND);
    };
    match engine.restore(version_id, true, provider.as_deref()).await {
        Ok(_) => {
            let version_no = match engine.store.find_path(&relative).await {
                Ok(Some(file)) => file.version_no,
                _ => version.number,
            };
            Reply::Restored { relative_path: relative, version_no }
        }
        Err(err) => {
            let text = format!("{err:#}");
            if text.contains("changed outside ledger") {
                failed(FailKind::Refused, MSG_RESTORE_DIVERGED)
            } else if text.contains("historical content is cold") {
                failed(FailKind::Refused, MSG_RESTORE_COLD)
            } else {
                failed(FailKind::Kernel, MSG_RESTORE_FAILED)
            }
        }
    }
}

async fn list_folder(state: &State, relative_dir: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative_dir) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let dir = match walk(&engine.root, &components_of(&relative), MSG_LIST_FAILED) {
        Ok(dir) => dir,
        Err(reply) => return reply,
    };
    let canonical = match fs::canonicalize(&dir) {
        Ok(canonical) if canonical.starts_with(&engine.root) => canonical,
        Ok(_) => return invalid_path(),
        Err(_) => return failed(FailKind::Kernel, MSG_LIST_FAILED),
    };
    let recorded = match relative_key(&engine.root, &canonical) {
        Some(recorded) => recorded,
        None => return invalid_path(),
    };
    let Some(entries) = read_entries(&canonical) else {
        return failed(FailKind::Kernel, MSG_LIST_FAILED);
    };
    let files = match engine.store.list_files().await {
        Ok(files) => files,
        Err(_) => return failed(FailKind::Kernel, MSG_LIST_FAILED),
    };
    let ledger: HashMap<String, model::LedgerRow> = files
        .into_iter()
        .map(|file| {
            let row = model::LedgerRow {
                file_id: file.id,
                version_no: file.version_no,
                deleted: file.deleted,
                sensitive: file.sensitive,
            };
            (file.relative_path, row)
        })
        .collect();
    let mut rows = model::browse_rows(&entries, &recorded, &ledger, local_offset());
    let truncated = rows.len() > LIST_LIMIT;
    rows.truncate(LIST_LIMIT);
    Reply::Folder { relative_dir: recorded, rows, truncated }
}

async fn capture_file(state: &mut State, relative_path: &str) -> Reply {
    let State { engine, rule_mtime } = state;
    let Some(engine) = engine.as_ref() else {
        return failed(FailKind::NoWorkspace, MSG_NO_WORKSPACE);
    };
    if relative_path.is_empty() {
        return invalid_path();
    }
    let relative = match checked_relative(relative_path) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let (parent, name) = split_parent(&relative);
    if name.eq_ignore_ascii_case(RULE_FILE) {
        return failed(FailKind::Refused, MSG_RULE_FILE_REFUSED);
    }
    let directory = match walk(&engine.root, &components_of(parent), MSG_CAPTURE_FAILED) {
        Ok(directory) => directory,
        Err(reply) => return reply,
    };
    let file = directory.join(name);
    let meta = match fs::symlink_metadata(&file) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return failed(FailKind::NotFound, MSG_NOT_FOUND);
        }
        Err(_) => return failed(FailKind::Kernel, MSG_CAPTURE_FAILED),
    };
    if is_link_or_reparse(&meta) || !meta.is_file() {
        return invalid_path();
    }
    let canonical = match fs::canonicalize(&file) {
        Ok(canonical) if canonical.starts_with(&engine.root) => canonical,
        Ok(_) => return invalid_path(),
        Err(_) => return failed(FailKind::Kernel, MSG_CAPTURE_FAILED),
    };
    let recorded = match relative_key(&engine.root, &canonical) {
        Some(recorded) => recorded,
        None => return invalid_path(),
    };
    let mtime = rule_file_mtime(&engine.root);
    if mtime.is_none() {
        // A missing root rule file refuses the capture. Cleared, so a restored file reloads the rules.
        *rule_mtime = None;
        return failed(FailKind::Refused, MSG_RULE_PARSE_FAILED);
    }
    if mtime != *rule_mtime {
        if engine.reload_policy().is_err() {
            return failed(FailKind::Refused, MSG_RULE_PARSE_FAILED);
        }
        *rule_mtime = mtime;
    }
    let outcome = match engine.capture(&canonical, "human", "gui-capture").await {
        Ok(outcome) => outcome,
        Err(_) => return failed(FailKind::Kernel, MSG_CAPTURE_FAILED),
    };
    let version_no = match engine.store.find_path(&recorded).await {
        Ok(Some(file)) => file.version_no,
        _ => return failed(FailKind::Kernel, MSG_CAPTURE_FAILED),
    };
    Reply::Captured {
        relative_path: recorded,
        version_no,
        changed: outcome.status != "unchanged",
    }
}

async fn load_history(state: &State, relative_path: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let relative = match checked_relative(relative_path) {
        Ok(relative) => relative,
        Err(reply) => return reply,
    };
    let (_, name) = split_parent(&relative);
    if relative.is_empty() || name.eq_ignore_ascii_case(RULE_FILE) {
        return failed(FailKind::NotFound, MSG_NOT_FOUND);
    }
    let file = match engine.store.find_path(&relative).await {
        Ok(Some(file)) if !file.deleted => file,
        Ok(_) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
        Err(_) => return failed(FailKind::Kernel, MSG_HISTORY_FAILED),
    };
    let versions = match engine.store.versions(&file.id).await {
        Ok(versions) => versions,
        Err(_) => return failed(FailKind::Kernel, MSG_HISTORY_FAILED),
    };
    let inputs: Vec<model::VersionInput> = versions
        .into_iter()
        .map(|version| {
            let local = engine.cas.has(&version.content_hash);
            model::VersionInput {
                version_id: version.id,
                number: version.number,
                content_hash: version.content_hash,
                byte_size: version.byte_size,
                sensitive: version.sensitive,
                changed_sections: version.changed_sections,
                actor: version.actor,
                reason: version.reason,
                created_at: version.created_at,
                local,
            }
        })
        .collect();
    let rows = model::version_rows(&inputs, local_offset());
    let chain_valid = match engine.store.verify_chain(&file.id).await {
        Ok(valid) => valid,
        Err(_) => return failed(FailKind::Kernel, MSG_HISTORY_FAILED),
    };
    let event_count = match engine.store.events(&file.id).await {
        Ok(events) => events.len(),
        Err(_) => return failed(FailKind::Kernel, MSG_HISTORY_FAILED),
    };
    Reply::History { relative_path: relative, versions: rows, chain_valid, event_count }
}

async fn load_diff(state: &State, older_id: &str, newer_id: &str) -> Reply {
    let engine = match workspace(state) {
        Ok(engine) => engine,
        Err(reply) => return reply,
    };
    let older = match engine.store.version(older_id).await {
        Ok(Some(version)) => version,
        Ok(None) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
        Err(_) => return failed(FailKind::Kernel, MSG_DIFF_FAILED),
    };
    let newer = match engine.store.version(newer_id).await {
        Ok(Some(version)) => version,
        Ok(None) => return failed(FailKind::NotFound, MSG_NOT_FOUND),
        Err(_) => return failed(FailKind::Kernel, MSG_DIFF_FAILED),
    };
    if older.file_id != newer.file_id {
        return failed(FailKind::NotFound, MSG_NOT_FOUND);
    }
    let unavailable = |reason: DiffBlock| Reply::DiffUnavailable {
        older_version_id: older_id.to_string(),
        newer_version_id: newer_id.to_string(),
        reason,
    };
    // Both versions pass these checks before any content is read.
    for version in [&older, &newer] {
        if !engine.cas.has(&version.content_hash) {
            return unavailable(DiffBlock::Cold);
        }
        if version.byte_size > DIFF_LIMIT_BYTES as i64 {
            return unavailable(DiffBlock::TooLarge);
        }
    }
    let older_bytes = match engine.load_version(older_id, None).await {
        Ok(bytes) => bytes,
        Err(_) => return failed(FailKind::Kernel, MSG_DIFF_FAILED),
    };
    let newer_bytes = match engine.load_version(newer_id, None).await {
        Ok(bytes) => bytes,
        Err(_) => return failed(FailKind::Kernel, MSG_DIFF_FAILED),
    };
    if older_bytes.len() as u64 > DIFF_LIMIT_BYTES || newer_bytes.len() as u64 > DIFF_LIMIT_BYTES {
        return unavailable(DiffBlock::TooLarge);
    }
    if older_bytes.contains(&0) || newer_bytes.contains(&0) {
        return unavailable(DiffBlock::Binary);
    }
    let (Ok(old_text), Ok(new_text)) = (
        std::str::from_utf8(&older_bytes),
        std::str::from_utf8(&newer_bytes),
    ) else {
        return unavailable(DiffBlock::NotUtf8);
    };
    let diff = model::diff_lines(old_text, new_text, DIFF_MAX_LINES, DIFF_TIMEOUT);
    Reply::Diff {
        older_version_id: older_id.to_string(),
        newer_version_id: newer_id.to_string(),
        diff,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn recycle_flags_keep_undo_and_ask_before_a_permanent_delete() {
        assert_ne!(RECYCLE_FLAGS & FOF_ALLOWUNDO, 0, "recycle flags must allow undo");
        assert_ne!(
            RECYCLE_FLAGS & FOF_WANTNUKEWARNING,
            0,
            "recycle flags must ask before a permanent delete"
        );
    }
}

#[cfg(test)]
mod google_connection_tests {
    use super::*;

    /// One test for the whole flow: it changes process-wide environment variables.
    #[test]
    fn google_drive_is_connected_by_env_token_or_saved_sign_in() {
        let settings = tempfile::tempdir().unwrap();
        std::env::set_var("LADON_SETTINGS_DIR", settings.path());
        std::env::remove_var("LADON_GOOGLE_ACCESS_TOKEN");
        assert!(!google_connected());
        assert!(!has_google_row(), "the Google Drive row is absent before sign-in");
        match provider_for(&ArchiveTarget::GoogleDrive, None) {
            Err(Reply::Failed { message, .. }) => assert_eq!(message, MSG_TOKEN_MISSING),
            _ => panic!("expected the not-connected message"),
        }

        ladon_explorer::google_oauth::save_refresh_token(settings.path(), "refresh-value-for-test").unwrap();
        assert!(google_connected(), "a saved sign-in counts as connected");
        assert!(has_google_row(), "a saved sign-in shows the Google Drive row");
        std::env::remove_var("LADON_GOOGLE_CLIENT_ID");
        assert!(provider_for(&ArchiveTarget::GoogleDrive, None).is_ok(), "a saved sign-in needs no client ID: it renews through the login agent");

        std::env::set_var("LADON_GOOGLE_ACCESS_TOKEN", "token-value-for-test");
        assert!(google_connected());
        assert!(provider_for(&ArchiveTarget::GoogleDrive, None).is_ok(), "the environment token needs no client ID");
        assert!(has_google_row(), "the environment token shows the Google Drive row too");
        std::env::remove_var("LADON_GOOGLE_ACCESS_TOKEN");

        ladon_explorer::google_oauth::delete_refresh_token(settings.path()).unwrap();
        assert!(!google_connected());
        assert!(!has_google_row(), "signing out removes the Google Drive row");
        std::env::remove_var("LADON_SETTINGS_DIR");
    }

    fn has_google_row() -> bool {
        drive_rows_now().iter().any(|row| model::is_google_drive_root(&row.root))
    }
}
