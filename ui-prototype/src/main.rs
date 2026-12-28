#![windows_subsystem = "windows"]
//! LADON Explorer window: the Slint markup in `ui/app.slint` wired to one `app::Worker`.
//!
//! The window sends at most one `app::Command` for each accepted user action and applies the
//! `app::Reply` that answers it on the user-interface thread. State that exists only on that
//! thread lives in the thread-local `UI`.

use std::cell::RefCell;

use ladon_explorer::cloud_view;
use ladon_ui_prototype::{app, fileicon, model};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

slint::slint! {
    #[edition = "1.19"]
    import { AppWindow, FileItem, VersionItem, DiffItem, DriveItem, TreeItem, FileSpaceItem, DocTaskItem, DocNoteItem, NasItem, ApiItem, CloudItem } from "ui/app.slint";
    export { AppWindow, FileItem, VersionItem, DiffItem, DriveItem, TreeItem, FileSpaceItem, DocTaskItem, DocNoteItem, NasItem, ApiItem, CloudItem }
}

const BUSY_STATUS: &str = "正在处理，请稍候。";
const OPENED_STATUS: &str = "已打开工作区";
const SETTINGS_SAVED_STATUS: &str = "设置已保存。";
const SIGN_IN_WAITING_STATUS: &str = "已打开浏览器，请在浏览器中完成 Google 授权（最多等待五分钟）。";
const UNCHANGED_STATUS: &str = "内容与最新版本相同，未新增版本";
const NO_VERSIONS_NOTE: &str = "该文件还没有版本。";
/// Status text of an untracked file in `model::browse_rows`.
const UNTRACKED_STATUS: &str = "未记录";
/// Status text shown on the This PC page after the drive list arrives.
const DRIVES_STATUS: &str = "双击驱动器即可打开；未初始化的驱动器会自动初始化。";
/// Status text of the cloud view when the open workspace has no archived files.
const CLOUD_EMPTY_STATUS: &str = "这个工作区还没有归档到 Google Drive 的文件。归档请在历史页使用“归档到 Google Drive”。";
/// Status text of the NAS view when the open workspace has no files archived to the NAS folder.
const CLOUD_NAS_EMPTY_STATUS: &str = "这个工作区还没有归档到 NAS 文件夹的文件。归档请在历史页使用“归档到 NAS”。";
/// Status text of the cloud view when no workspace has been opened yet, so there is nothing to list.
const CLOUD_NO_WORKSPACE_STATUS: &str = "还没有打开过工作区，所以这里没有文件。打开工作区并归档到 Google Drive 后，双击云端硬盘即可看到文件。";
/// Status text of the cloud view when it lists files.
const CLOUD_HINT_STATUS: &str = "双击文件即可取回并打开；程序和脚本会先请你确认。";

/// State that exists only on the user-interface thread.
#[derive(Default)]
struct UiState {
    worker: Option<app::Worker>,
    /// Rows shown in `folder-items`, in the same order.
    rows: Vec<model::BrowseRow>,
    /// Versions shown in `versions`, in the same order.
    versions: Vec<model::VersionRow>,
    /// Set by `open-history` until its reply arrives. Only that reply switches to the history page.
    history_pending: bool,
    /// Set by `refresh-folder` until its reply arrives. A silent listing does not set `busy`.
    silent_refresh: bool,
    /// Nodes of the folder tree, in the same order as `tree-items`.
    tree: Vec<model::TreeRow>,
    /// Relative folder that the next `Opened` reply lists. Set by `tree-open` for a drive root that
    /// is not the open workspace.
    pending_folder: Option<String>,
    /// Relative path of the file whose versions the history page shows.
    history_path: Option<String>,
    /// Set by a restore until the history reload that it queues is answered. Commands sent meanwhile are refused.
    history_reload: bool,
    /// For each row of `folder-items`, the position of that row in `rows`. The search text picks the rows.
    visible: Vec<usize>,
    /// Index into `versions` of the version whose restore preview is on its way. Set by `request-restore`.
    pending_restore: Option<i32>,
    /// Set when a settings change is sent, until its reply arrives. A plain load leaves the status bar alone.
    settings_change: bool,
    /// Rows of the cloud view, in the same order as `cloud-items`.
    cloud_entries: Vec<cloud_view::CloudEntry>,
    /// Folder shown in the cloud view, relative to the workspace ("" for the top).
    cloud_dir: String,
    /// Source of the rows in the cloud view: the Google Drive archive or the NAS folder archive.
    cloud_source: app::CloudSource,
    /// Folders visited before and after the current one, for the back and forward steps.
    history: model::FolderHistory,
    /// Version of a cloud program that waits for the run confirmation.
    cloud_pending: Option<String>,
    /// Set when an update check or install is sent, until its reply arrives. A failure is then shown on the update card too.
    update_pending: bool,
}

thread_local! {
    static UI: RefCell<UiState> = RefCell::new(UiState::default());
}

/// Copy of the selected browse row. Holding a copy keeps `UI` unborrowed while the window is updated.
struct Selection {
    index: i32,
    name: String,
    path: String,
    status: String,
    size: String,
    modified: String,
    is_folder: bool,
    tracked: bool,
    can_record: bool,
    sensitive: bool,
}

impl Selection {
    fn of(index: i32, row: &model::BrowseRow) -> Self {
        Self {
            index,
            name: row.name.clone(),
            path: row.relative_path.clone(),
            status: row.status_text.clone(),
            size: row.size_text.clone(),
            modified: row.modified_text.clone(),
            is_folder: row.is_directory,
            tracked: row.tracked,
            can_record: can_record(row),
            sensitive: row.sensitive,
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    // Panic payloads never reach the console. The worker reports internal errors as replies.
    std::panic::set_hook(Box::new(|_| {}));

    let window = AppWindow::new()?;
    window.set_status(app::MSG_NO_WORKSPACE.into());
    window.set_app_version(env!("CARGO_PKG_VERSION").into());
    wire_callbacks(&window);

    let weak = window.as_weak();
    let worker = app::Worker::spawn(move |reply| {
        // Runs on the worker thread and only forwards the reply. A reply that arrives
        // after the window has closed is dropped.
        let _ = weak.upgrade_in_event_loop(move |ui| {
            apply_reply(&ui, reply);
            sync_location(&ui);
        });
    });
    UI.with(|state| state.borrow_mut().worker = Some(worker));

    // The window opens on the This PC page, which lists the drive roots.
    window.set_page(2);
    send_command(&window, app::Command::ListDrives);

    window.run()
}

/// Runs `action` with the window when the window still exists.
fn with_window(weak: &slint::Weak<AppWindow>, action: impl FnOnce(&AppWindow)) {
    if let Some(ui) = weak.upgrade() {
        action(&ui);
    }
}

fn wire_callbacks(window: &AppWindow) {
    let weak = window.as_weak();

    window.on_open_drive({
        let weak = weak.clone();
        move |path| {
            with_window(&weak, |ui| {
                if model::is_google_drive_root(&path) {
                    send_command(ui, app::Command::ListCloud { dir: String::new(), source: app::CloudSource::GoogleDrive });
                    return;
                }
                if model::is_nas_root(&path) {
                    send_command(ui, app::Command::ListCloud { dir: String::new(), source: app::CloudSource::Nas });
                    return;
                }
                send_command(ui, app::Command::OpenDrive { path: path.to_string() });
            });
        }
    });

    window.on_cloud_activate({
        let weak = weak.clone();
        move |index| with_window(&weak, |ui| cloud_activate(ui, index))
    });

    window.on_cloud_download({
        let weak = weak.clone();
        move |index| with_window(&weak, |ui| cloud_download(ui, index))
    });

    window.on_cloud_up({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                let dir = UI.with(|state| cloud_view::parent_dir(&state.borrow().cloud_dir));
                send_command(ui, app::Command::ListCloud { dir, source: current_cloud_source() });
            });
        }
    });

    window.on_cloud_close({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                ui.set_cloud_view(false);
                set_status(ui, DRIVES_STATUS, false);
            });
        }
    });

    window.on_cloud_run({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                let pending = UI.with(|state| state.borrow_mut().cloud_pending.take());
                if let Some(version_id) = pending {
                    send_command(ui, app::Command::FetchCloud { version_id, purpose: app::CloudPurpose::Open, source: current_cloud_source() });
                }
            });
        }
    });

    window.on_check_update({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                ui.set_update_status("正在检查更新…".into());
                UI.with(|state| state.borrow_mut().update_pending = true);
                send_command(ui, app::Command::CheckUpdate);
            });
        }
    });

    window.on_install_update({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                // The confirmation dialog has already named the version; the button text carries it.
                let version = ui.get_update_latest().to_string();
                if version.is_empty() {
                    return;
                }
                ui.set_update_status(format!("正在下载并核对 LADON {version}…").into());
                UI.with(|state| state.borrow_mut().update_pending = true);
                send_command(ui, app::Command::InstallUpdate { version });
            });
        }
    });

    window.on_tree_toggle({
        let weak = weak.clone();
        move |index| with_window(&weak, |ui| tree_toggle(ui, index))
    });

    window.on_tree_open({
        let weak = weak.clone();
        move |index| with_window(&weak, |ui| tree_open(ui, index))
    });

    window.on_open_file({
        let weak = weak.clone();
        move |path| {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::OpenFile { relative_path: path.to_string() });
            });
        }
    });

    window.on_create_folder({
        let weak = weak.clone();
        move |name| {
            with_window(&weak, |ui| {
                let relative_dir = ui.get_current_dir().to_string();
                send_command(ui, app::Command::CreateFolder { relative_dir, name: name.to_string() });
            });
        }
    });

    window.on_rename_selected({
        let weak = weak.clone();
        move |new_name| {
            with_window(&weak, |ui| {
                let relative_path = ui.get_selected_path().to_string();
                send_command(ui, app::Command::RenamePath { relative_path, new_name: new_name.to_string() });
            });
        }
    });

    window.on_delete_selected({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                let relative_path = ui.get_selected_path().to_string();
                send_command(ui, app::Command::DeletePath { relative_path });
            });
        }
    });

    window.on_add_nas({
        let weak = weak.clone();
        move |name, path| {
            with_window(&weak, |ui| {
                send_settings_change(ui, app::Command::AddNas { name: name.to_string(), path: path.to_string() });
            });
        }
    });

    window.on_remove_nas({
        let weak = weak.clone();
        move |name| {
            with_window(&weak, |ui| {
                send_settings_change(ui, app::Command::RemoveNas { name: name.to_string() });
            });
        }
    });

    window.on_set_folder_defaults({
        let weak = weak.clone();
        move |archive_mode, allow_remote| {
            with_window(&weak, |ui| {
                send_settings_change(
                    ui,
                    app::Command::SetFolderDefaults { archive_mode: archive_mode.to_string(), allow_remote },
                );
            });
        }
    });

    window.on_apply_folder_defaults({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::ApplyFolderDefaults);
            });
        }
    });

    window.on_google_sign_in({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                let idle = !ui.get_busy() && !ui.get_worker_stopped();
                send_settings_change(ui, app::Command::GoogleSignIn);
                if idle && ui.get_busy() {
                    set_status(ui, SIGN_IN_WAITING_STATUS, false);
                }
            });
        }
    });

    window.on_google_sign_out({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                send_settings_change(ui, app::Command::GoogleSignOut);
            });
        }
    });

    window.on_archive_version({
        let weak = weak.clone();
        move |index, target| with_window(&weak, |ui| archive_version(ui, index, &target))
    });

    window.on_archive_file({
        let weak = weak.clone();
        move |path, target| with_window(&weak, |ui| archive_file(ui, &path, &target))
    });

    window.on_restore_version({
        let weak = weak.clone();
        move |index| with_window(&weak, |ui| restore_version(ui, index))
    });

    window.on_show_this_pc({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::ListDrives);
            });
        }
    });

    window.on_enter_folder({
        let weak = weak.clone();
        move |path| {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::ListFolder { relative_dir: path.to_string() });
            });
        }
    });

    window.on_go_up({
        let weak = weak.clone();
        move || with_window(&weak, go_up)
    });

    window.on_select_row({
        let weak = weak.clone();
        move |index| with_window(&weak, |ui| select_row(ui, index))
    });

    window.on_open_history({
        let weak = weak.clone();
        move || with_window(&weak, open_history)
    });

    window.on_capture_selected({
        let weak = weak.clone();
        move || with_window(&weak, capture_selected)
    });

    window.on_compare_with_previous({
        let weak = weak.clone();
        move |index| with_window(&weak, |ui| compare_with_previous(ui, index))
    });

    window.on_back_to_browse({
        let weak = weak.clone();
        move || with_window(&weak, |ui| ui.set_page(0))
    });

    window.on_open_about({
        let weak = weak.clone();
        move || with_window(&weak, |ui| ui.set_about_visible(true))
    });

    window.on_refresh_folder({
        let weak = weak.clone();
        move || with_window(&weak, refresh_folder)
    });

    window.on_history_back({
        let weak = weak.clone();
        move || with_window(&weak, |ui| step_history(ui, false))
    });

    window.on_history_forward({
        let weak = weak.clone();
        move || with_window(&weak, |ui| step_history(ui, true))
    });

    window.on_close_about({
        let weak = weak.clone();
        move || with_window(&weak, |ui| ui.set_about_visible(false))
    });

    window.on_search_changed({
        let weak = weak.clone();
        move |_text| with_window(&weak, search_changed)
    });

    window.on_request_restore({
        let weak = weak.clone();
        move |index| with_window(&weak, |ui| request_restore(ui, index))
    });

    window.on_copy_selected({
        let weak = weak.clone();
        move || with_window(&weak, |ui| send_for_selection(ui, |relative_path| app::Command::CopyPath { relative_path }))
    });

    window.on_reveal_selected({
        let weak = weak.clone();
        move || with_window(&weak, |ui| send_for_selection(ui, |relative_path| app::Command::RevealPath { relative_path }))
    });

    window.on_open_with_selected({
        let weak = weak.clone();
        move || with_window(&weak, |ui| send_for_selection(ui, |relative_path| app::Command::OpenWith { relative_path }))
    });

    window.on_compress_selected({
        let weak = weak.clone();
        move || with_window(&weak, |ui| send_for_selection(ui, |relative_path| app::Command::CompressPath { relative_path }))
    });

    window.on_mark_sensitive_selected({
        let weak = weak.clone();
        move || with_window(&weak, |ui| send_for_selection(ui, |relative_path| app::Command::MarkSensitive { relative_path }))
    });

    window.on_suggest_tags({
        let weak = weak.clone();
        move |relative_path| {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::SuggestTags { relative_path: relative_path.to_string() });
            });
        }
    });

    window.on_load_rules({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                queue_command(ui, app::Command::LoadRules);
            });
        }
    });

    window.on_check_rule({
        let weak = weak.clone();
        move |relative_path| {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::CheckRule { relative_path: relative_path.to_string() });
            });
        }
    });

    window.on_load_file_space({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::LoadFileSpace);
            });
        }
    });

    window.on_load_doc_tasks({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::LoadDocTasks);
            });
        }
    });

    window.on_plan_change_selected({
        let weak = weak.clone();
        move || with_window(&weak, |ui| send_for_selection(ui, |relative_path| app::Command::GetChangePlan { relative_path }))
    });

    window.on_open_in_hermes({
        let weak = weak.clone();
        move || {
            with_window(&weak, |ui| {
                send_command(ui, app::Command::OpenInHermes);
            });
        }
    });
}

/// Sends one command for the selected row. Nothing is sent when no row is selected.
fn send_for_selection(ui: &AppWindow, make: fn(String) -> app::Command) {
    if ui.get_selected() < 0 {
        return;
    }
    send_command(ui, make(ui.get_selected_path().to_string()));
}

/// Shows the rows that match the search text. The list keeps the selection when the selected row is still shown.
fn search_changed(ui: &AppWindow) {
    let selected_path = ui.get_selected_path().to_string();
    fill_folder_items(ui);
    keep_selection(ui, &selected_path);
}

/// Sends the restore plan of the version at `index`. The restore confirmation opens when the plan arrives,
/// so the user sees the difference before anything is replaced.
fn request_restore(ui: &AppWindow, index: i32) {
    let Ok(position) = usize::try_from(index) else {
        return;
    };
    let version_id = UI.with(|state| state.borrow().versions.get(position).map(|row| row.version_id.clone()));
    let Some(version_id) = version_id else {
        return;
    };
    UI.with(|state| state.borrow_mut().pending_restore = Some(index));
    if !send_command(ui, app::Command::GetRestorePlan { version_id }) {
        UI.with(|state| state.borrow_mut().pending_restore = None);
    }
}

/// Sends one command when the window is idle and the worker runs. Returns whether it was sent.
///
/// When the worker has stopped, nothing changes because the banner already shows that state.
/// When `busy` is set, the status shows the busy text and nothing is sent.
fn send_command(ui: &AppWindow, command: app::Command) -> bool {
    if ui.get_worker_stopped() {
        return false;
    }
    if ui.get_busy() || follow_up_in_flight() {
        set_status(ui, BUSY_STATUS, false);
        return false;
    }
    let sent = UI.with(|state| {
        state.borrow().worker.as_ref().is_some_and(|worker| worker.send(command))
    });
    if sent {
        ui.set_busy(true);
    } else {
        ui.set_busy(false);
        ui.set_worker_stopped(true);
    }
    sent
}

/// Chinese label of an Agent API capability status, as the settings page shows it.
fn api_status_label(status: &str) -> &'static str {
    match status {
        "implemented" => "已实现",
        "cli-implemented" => "命令行可用",
        "library" => "库内可用",
        "not_exposed" => "未暴露",
        "design-only" => "规划中",
        _ => "未知",
    }
}

/// Sends a command that changes the settings. Its success is shown in the status bar.
fn send_settings_change(ui: &AppWindow, command: app::Command) {
    if send_command(ui, command) {
        UI.with(|state| state.borrow_mut().settings_change = true);
    }
}

fn set_status(ui: &AppWindow, text: &str, error: bool) {
    ui.set_status(text.into());
    ui.set_status_error(error);
}

/// Shows the drive rows on the This PC page and rebuilds the folder tree from them.
fn apply_drive_rows(ui: &AppWindow, drives: Vec<model::DriveRow>) {
    let tree = model::drive_tree_rows(&drives);
    let items: Vec<DriveItem> = drives
        .iter()
        .map(|row| DriveItem {
            path: row.root.as_str().into(),
            label: row.label.as_str().into(),
            status_text: model::drive_row_status(row).into(),
            capacity_text: model::drive_row_capacity(row).into(),
        })
        .collect();
    ui.set_drives(ModelRc::new(VecModel::from(items)));
    UI.with(|state| state.borrow_mut().tree = tree);
    set_tree_items(ui);
    ui.set_drive_selected(-1);
}

/// Shows the cloud files of one folder in the cloud view, which takes the place of the drive list.
fn show_cloud_listing(ui: &AppWindow, workspace: String, dir: String, entries: Vec<cloud_view::CloudEntry>, source: app::CloudSource) {
    let empty = entries.is_empty();
    let no_workspace = workspace.is_empty();
    let nas = source == app::CloudSource::Nas;
    ui.set_cloud_title(if nas { "NAS 文件夹".into() } else { "Google 云端硬盘".into() });
    let items: Vec<CloudItem> = entries
        .iter()
        .map(|entry| match entry {
            cloud_view::CloudEntry::Folder { name, path } => CloudItem {
                name: name.as_str().into(),
                path: path.as_str().into(),
                is_dir: true,
                version_id: SharedString::new(),
                version_text: SharedString::new(),
                time_text: SharedString::new(),
                executable: false,
            },
            cloud_view::CloudEntry::File { name, file } => CloudItem {
                name: name.as_str().into(),
                path: file.relative_path.as_str().into(),
                is_dir: false,
                version_id: file.version_id.as_str().into(),
                version_text: model::cloud_version_text(file.version_no, file.byte_size).into(),
                time_text: model::cloud_time_text(&file.created_at).into(),
                executable: cloud_view::is_executable(name),
            },
        })
        .collect();
    ui.set_cloud_workspace(workspace.into());
    ui.set_cloud_dir(dir.as_str().into());
    ui.set_cloud_items(ModelRc::new(VecModel::from(items)));
    ui.set_cloud_selected(-1);
    ui.set_cloud_view(true);
    ui.set_page(2);
    UI.with(|state| {
        let mut state = state.borrow_mut();
        state.cloud_entries = entries;
        state.cloud_dir = dir;
        state.cloud_source = source;
    });
    let text = if no_workspace {
        CLOUD_NO_WORKSPACE_STATUS
    } else if empty && nas {
        CLOUD_NAS_EMPTY_STATUS
    } else if empty {
        CLOUD_EMPTY_STATUS
    } else {
        CLOUD_HINT_STATUS
    };
    set_status(ui, text, false);
}

/// The cloud row at `index` of the cloud view, copied so that `UI` is not borrowed while the window changes.
fn cloud_entry(index: i32) -> Option<cloud_view::CloudEntry> {
    let index = usize::try_from(index).ok()?;
    UI.with(|state| state.borrow().cloud_entries.get(index).cloned())
}

/// The source the cloud view is showing: Google Drive or the NAS folder.
fn current_cloud_source() -> app::CloudSource {
    UI.with(|state| state.borrow().cloud_source)
}

/// Acts on a cloud row: a folder is listed; a file is fetched and opened. A program or script asks first.
fn cloud_activate(ui: &AppWindow, index: i32) {
    match cloud_entry(index) {
        Some(cloud_view::CloudEntry::Folder { path, .. }) => {
            send_command(ui, app::Command::ListCloud { dir: path, source: current_cloud_source() });
        }
        Some(cloud_view::CloudEntry::File { name, file }) => {
            if cloud_view::is_executable(&name) {
                UI.with(|state| state.borrow_mut().cloud_pending = Some(file.version_id));
                ui.set_cloud_pending_name(name.as_str().into());
                ui.set_confirm_mode(3);
            } else {
                send_command(ui, app::Command::FetchCloud { version_id: file.version_id, purpose: app::CloudPurpose::Open, source: current_cloud_source() });
            }
        }
        None => {}
    }
}

/// Saves a cloud file to the Downloads folder. Folders have nothing to save.
fn cloud_download(ui: &AppWindow, index: i32) {
    if let Some(cloud_view::CloudEntry::File { file, .. }) = cloud_entry(index) {
        send_command(ui, app::Command::FetchCloud { version_id: file.version_id, purpose: app::CloudPurpose::Download, source: current_cloud_source() });
    }
}

/// Applies the reply to one command on the user-interface thread.
fn apply_reply(ui: &AppWindow, reply: app::Reply) {
    ui.set_busy(false);
    let history_pending = UI.with(|state| std::mem::take(&mut state.borrow_mut().history_pending));
    let silent = UI.with(|state| std::mem::take(&mut state.borrow_mut().silent_refresh));
    // The history reload follows the silent listing, so the first reply after that listing answers it.
    let reload = !silent && UI.with(|state| std::mem::take(&mut state.borrow_mut().history_reload));
    let pending_folder = UI.with(|state| state.borrow_mut().pending_folder.take());
    let settings_change = UI.with(|state| std::mem::take(&mut state.borrow_mut().settings_change));
    let update_pending = UI.with(|state| std::mem::take(&mut state.borrow_mut().update_pending));
    let restore_pending = UI.with(|state| state.borrow_mut().pending_restore.take());

    match reply {
        app::Reply::Opened { root } => {
            UI.with(|state| state.borrow_mut().history.clear());
            ui.set_workspace_root(root.into());
            ui.set_workspace_open(true);
            ui.invoke_show_files();
            clear_history(ui);
            clear_folder(ui);
            set_status(ui, OPENED_STATUS, false);
            send_command(ui, app::Command::ListFolder { relative_dir: pending_folder.unwrap_or_default() });
            ui.set_workspace_policy_text("".into());
            queue_command(ui, app::Command::LoadFolderPolicy);
        }
        app::Reply::NeedsInit { .. } => set_status(ui, app::MSG_NO_WORKSPACE, false),
        app::Reply::Folder { relative_dir, rows, truncated } => {
            if silent && ui.get_current_dir().as_str() == relative_dir.as_str() {
                apply_silent_listing(ui, rows, truncated);
            } else {
                // Another folder starts with an empty search, so that no row stays hidden for an old query.
                if ui.get_current_dir().as_str() != relative_dir.as_str() {
                    ui.set_search_text("".into());
                }
                let previous = ui.get_current_dir().to_string();
                UI.with(|state| state.borrow_mut().history.arrived(&previous, &relative_dir));
                ui.set_current_dir(relative_dir.into());
                ui.set_truncated(truncated);
                clear_selection(ui);
                set_status(ui, &format!("共 {} 项", rows.len()), false);
                UI.with(|state| state.borrow_mut().rows = rows);
                fill_folder_items(ui);
            }
        }
        app::Reply::Captured { version_no, changed, .. } => {
            if changed {
                set_status(ui, &format!("已记录为 v{version_no}"), false);
            } else {
                set_status(ui, UNCHANGED_STATUS, false);
            }
            let folder = ui.get_current_dir().to_string();
            send_command(ui, app::Command::ListFolder { relative_dir: folder });
        }
        app::Reply::History { relative_path, versions, chain_valid, event_count } => {
            if history_pending || reload {
                show_history_page(ui, relative_path, versions, chain_valid, event_count);
            } else {
                show_current_version(ui, &relative_path, &versions, chain_valid, event_count);
            }
        }
        app::Reply::Diff { older_version_id, newer_version_id, diff } => {
            ui.set_diff_title(pair_title(&older_version_id, &newer_version_id).into());
            ui.set_diff_totals(format!("+{} −{}", diff.added, diff.removed).into());
            let note = if diff.approximate {
                app::MSG_DIFF_APPROXIMATE
            } else if diff.truncated {
                app::MSG_DIFF_TRUNCATED
            } else {
                ""
            };
            ui.set_diff_note(note.into());
            let lines: Vec<DiffItem> = diff.lines.iter().map(diff_item).collect();
            ui.set_diff_lines(ModelRc::new(VecModel::from(lines)));
        }
        app::Reply::DiffUnavailable { older_version_id, newer_version_id, reason } => {
            ui.set_diff_title(pair_title(&older_version_id, &newer_version_id).into());
            ui.set_diff_totals("".into());
            ui.set_diff_note(app::diff_block_message(reason).into());
            ui.set_diff_lines(ModelRc::new(VecModel::from(Vec::<DiffItem>::new())));
        }
        app::Reply::RestorePlan {
            file_path,
            target_version,
            target_version_id: _,
            current_version,
            target_exists,
            hash_changed,
            diff_preview,
            changed_sections,
            requires_approval: _,
            authorization_valid,
            authorization_message,
        } => {
            // Show restore plan preview in the diff panel
            ui.set_diff_title(format!("恢复预览：{} → v{}", file_path, target_version).into());
            let sections_text = if changed_sections.is_empty() {
                "—".to_string()
            } else {
                changed_sections.join("、")
            };
            let auth_text = if authorization_valid {
                "授权：有效".to_string()
            } else {
                format!("授权：无效 ({})", authorization_message.unwrap_or_else(|| "未知原因".to_string()))
            };
            ui.set_diff_totals(format!("当前版本：v{} | 目标版本：v{} | 目标存在：{} | 内容变化：{}", current_version, target_version, target_exists, if hash_changed { "是" } else { "否" }).into());
            ui.set_diff_note(format!("变更段落：{} · {}", sections_text, auth_text).into());
            
            // If diff preview is available, show it
            if let Some((current_text, target_text)) = diff_preview {
                let diff = model::diff_lines(&current_text, &target_text, app::DIFF_MAX_LINES, app::DIFF_TIMEOUT);
                let lines: Vec<DiffItem> = diff.lines.iter().map(diff_item).collect();
                ui.set_diff_lines(ModelRc::new(VecModel::from(lines)));
            } else {
                ui.set_diff_lines(ModelRc::new(VecModel::from(Vec::<DiffItem>::new())));
            }
            // The plan answers a restore that the user asked for. The confirmation opens now, after the preview.
            if let Some(index) = restore_pending {
                ui.set_restore_index(index);
                ui.set_confirm_mode(2);
            }
        }
        app::Reply::Copied { relative_path } => {
            set_status(ui, &format!("已创建副本：{relative_path}"), false);
            refresh_folder(ui);
        }
        app::Reply::HermesOpened => {
            set_status(ui, "已在新的控制台窗口中启动 Hermes。首次使用需要在那个窗口里确认披露同意。", false);
        }
        app::Reply::FileSpace { id, rows } => {
            let short_id: String = id.chars().take(8).collect();
            ui.set_file_space_id(format!("快照 {short_id}").into());
            let items: Vec<FileSpaceItem> = rows
                .into_iter()
                .map(|row| FileSpaceItem {
                    path: row.path.into(),
                    version_text: format!("v{}", row.version).into(),
                    hash_text: row.hash_prefix.into(),
                })
                .collect();
            ui.set_file_space_rows(ModelRc::new(VecModel::from(items)));
        }
        app::Reply::DocTasks { enabled, tasks, notes } => {
            ui.set_doc_enabled(enabled);
            let task_items: Vec<DocTaskItem> = tasks
                .into_iter()
                .map(|task| DocTaskItem {
                    number_text: format!("T-{}", task.number).into(),
                    title: task.title.into(),
                    status: task.status.into(),
                    owner_text: task.owner.into(),
                    section: task.section.into(),
                })
                .collect();
            ui.set_doc_tasks(ModelRc::new(VecModel::from(task_items)));
            let note_items: Vec<DocNoteItem> = notes
                .into_iter()
                .map(|note| DocNoteItem {
                    number_text: format!("N-{}", note.number).into(),
                    author: note.author.into(),
                    section: note.section.into(),
                    text: note.text.into(),
                })
                .collect();
            ui.set_doc_notes(ModelRc::new(VecModel::from(note_items)));
        }
        app::Reply::Revealed { .. } => set_status(ui, "已在资源管理器中显示", false),
        app::Reply::OpenedWith { .. } => set_status(ui, "已打开“打开方式”对话框", false),
        app::Reply::Compressed { relative_path } => {
            set_status(ui, &format!("已压缩为 {relative_path}"), false);
            refresh_folder(ui);
        }
        app::Reply::Marked { relative_path } => {
            set_status(ui, &format!("已加入 .LADONignore：{relative_path}。之后的外部传输将被阻止。"), false);
            refresh_folder(ui);
            queue_command(ui, app::Command::LoadRules);
        }
        app::Reply::Rules { text } => {
            ui.set_rules_present(text.is_some());
            ui.set_rules_text(text.unwrap_or_default().into());
        }
        app::Reply::RuleChecked { relative_path, excluded } => {
            ui.set_rule_check_path(relative_path.into());
            ui.set_rule_check_state(if excluded { 2 } else { 1 });
        }
        app::Reply::Tags { tags, .. } => {
            let items: Vec<SharedString> = tags.iter().map(|tag| SharedString::from(tag.as_str())).collect();
            ui.set_tag_list(ModelRc::new(VecModel::from(items)));
        }
        app::Reply::FileOpened { .. } => set_status(ui, "已用关联程序打开", false),
        app::Reply::Created { .. } => {
            set_status(ui, "已新建文件夹", false);
            refresh_folder(ui);
        }
        app::Reply::Renamed { .. } => {
            set_status(ui, "已重命名", false);
            refresh_folder(ui);
        }
        app::Reply::Deleted { .. } => {
            set_status(ui, "已移入回收站", false);
            refresh_folder(ui);
        }
        app::Reply::Archived { provider, .. } => {
            set_status(ui, &format!("已归档到 {provider}"), false);
            // The archive may have recorded the file first, so the listing is read again to show it as tracked.
            refresh_folder(ui);
        }
        app::Reply::Restored { relative_path, version_no } => {
            set_status(ui, &format!("已恢复为 v{version_no}"), false);
            refresh_folder(ui);
            reload_history_after_restore(ui, relative_path);
        }
        app::Reply::Settings(view) => {
            // The archive and restore buttons use the first NAS root.
            let first = view.nas.first().map(|row| row.root.clone()).unwrap_or_default();
            ui.set_nas_folder(first.into());
            ui.set_google_token_set(view.google_token_set || view.google_signed_in);
            ui.set_google_env_token_set(view.google_token_set);
            ui.set_google_signed_in(view.google_signed_in);
            ui.set_folder_archive_mode(view.archive_mode.into());
            ui.set_folder_allow_remote(view.allow_remote);
            let nas: Vec<NasItem> = view
                .nas
                .into_iter()
                .map(|row| NasItem { name: row.name.into(), root: row.root.into() })
                .collect();
            ui.set_nas_list(ModelRc::new(VecModel::from(nas)));
            let api: Vec<ApiItem> = view
                .api
                .into_iter()
                .map(|row| ApiItem {
                    name: row.name.into(),
                    status: api_status_label(&row.status).into(),
                    approval: if row.requires_approval { "需要确认".into() } else { "无需确认".into() },
                })
                .collect();
            ui.set_api_list(ModelRc::new(VecModel::from(api)));
            if settings_change {
                set_status(ui, SETTINGS_SAVED_STATUS, false);
                // The sign-in state decides whether the Google Drive row is listed.
                queue_command(ui, app::Command::RefreshDrives);
            }
        }
        app::Reply::FolderPolicy { archive_mode, allow_remote, applied } => {
            ui.set_workspace_policy_text(model::folder_policy_text(archive_mode.as_deref(), allow_remote).into());
            if applied {
                set_status(ui, "已把默认值应用到当前工作区。", false);
            }
        }
        app::Reply::Failed { message, .. } => {
            UI.with(|state| state.borrow_mut().history.cancel());
            if update_pending {
                ui.set_update_status(message.as_str().into());
            }
            set_status(ui, &message, true);
        }
        app::Reply::Drives { drives } => {
            apply_drive_rows(ui, drives);
            ui.set_cloud_view(false);
            ui.set_page(2);
            set_status(ui, DRIVES_STATUS, false);
            send_command(ui, app::Command::LoadSettings);
        }
        // A refresh after sign-in or sign-out keeps the page the user is on.
        app::Reply::DriveRows { drives } => apply_drive_rows(ui, drives),
        app::Reply::UpdateChecked { current, latest } => match latest {
            Some(version) => {
                ui.set_update_latest(version.as_str().into());
                ui.set_update_status(format!("发现新版本 {version}（当前 {current}）。可以下载并安装。").into());
                set_status(ui, &format!("发现新版本 {version}"), false);
            }
            None => {
                ui.set_update_latest("".into());
                ui.set_update_status(format!("已是最新版本（{current}）。").into());
                set_status(ui, "已是最新版本", false);
            }
        },
        app::Reply::UpdateStarted { version } => {
            // The installer starts with this window's process id and waits for it to close, so closing now lets it run.
            ui.set_update_status(format!("正在安装 LADON {version}，LADON 即将关闭并自动重新启动。").into());
            set_status(ui, &format!("正在安装 {version}"), false);
            let _ = slint::quit_event_loop();
        }
        app::Reply::CloudListing { workspace, dir, entries, opened, source } => {
            if opened {
                ui.set_workspace_root(workspace.as_str().into());
                ui.set_workspace_open(true);
            }
            show_cloud_listing(ui, workspace, dir, entries, source);
        }
        app::Reply::CloudFetched { purpose, path } => match purpose {
            app::CloudPurpose::Download => set_status(ui, &format!("已保存到 {path}"), false),
            app::CloudPurpose::Open => {
                set_status(ui, &format!("已打开 {path}（来自网络的文件，系统可能会再次确认）"), false);
            }
        },
        app::Reply::Subfolders { path, names } => {
            let changed = UI.with(|state| {
                let mut state = state.borrow_mut();
                match model::tree_index(&state.tree, &path) {
                    Some(index) => model::tree_expand(&mut state.tree, index, &names),
                    None => false,
                }
            });
            if changed {
                set_tree_items(ui);
            }
        }
    }
}

/// Archives the latest recorded version of the file at `path`, from the right-click menu. The NAS target needs a
/// NAS folder that is set.
fn archive_file(ui: &AppWindow, path: &str, target: &str) {
    let target = if target == "nas" {
        let folder = ui.get_nas_folder().to_string();
        if folder.is_empty() {
            return;
        }
        app::ArchiveTarget::Nas { folder }
    } else {
        app::ArchiveTarget::GoogleDrive
    };
    send_command(ui, app::Command::ArchiveFile { relative_path: path.to_string(), target });
}

/// Archives the version at `index` of the history page. The NAS target needs a NAS folder that is set.
fn archive_version(ui: &AppWindow, index: i32, target: &str) {
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    let version_id = UI.with(|state| state.borrow().versions.get(index).map(|row| row.version_id.clone()));
    let Some(version_id) = version_id else {
        return;
    };
    let target = if target == "nas" {
        let folder = ui.get_nas_folder().to_string();
        if folder.is_empty() {
            return;
        }
        app::ArchiveTarget::Nas { folder }
    } else {
        app::ArchiveTarget::GoogleDrive
    };
    send_command(ui, app::Command::ArchiveVersion { version_id, target });
}

/// Restores the version at `index` of the history page. When a NAS folder is set, cold content is read from it.
fn restore_version(ui: &AppWindow, index: i32) {
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    let version_id = UI.with(|state| state.borrow().versions.get(index).map(|row| row.version_id.clone()));
    let Some(version_id) = version_id else {
        return;
    };
    let folder = ui.get_nas_folder().to_string();
    let target = (!folder.is_empty()).then(|| app::ArchiveTarget::Nas { folder });
    send_command(ui, app::Command::RestoreVersion { version_id, target });
}

/// Rebuilds the `tree-items` model of the window from `UiState.tree`.
fn set_tree_items(ui: &AppWindow) {
    let items: Vec<TreeItem> = UI.with(|state| {
        state
            .borrow()
            .tree
            .iter()
            .map(|row| TreeItem {
                name: row.name.as_str().into(),
                path: row.path.as_str().into(),
                depth: i32::try_from(row.depth).unwrap_or(i32::MAX),
                expanded: row.expanded,
                expandable: model::tree_row_expandable(&row.path),
            })
            .collect()
    });
    ui.set_tree_items(ModelRc::new(VecModel::from(items)));
}

/// Expands a node of the folder tree by asking the worker for its subfolders, or collapses it.
fn tree_toggle(ui: &AppWindow, index: i32) {
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    let to_list = UI.with(|state| {
        let mut state = state.borrow_mut();
        let row = state.tree.get(index).cloned()?;
        if !model::tree_row_expandable(&row.path) {
            return None;
        }
        if row.expanded {
            model::tree_collapse(&mut state.tree, index);
            None
        } else {
            Some(row.path)
        }
    });
    match to_list {
        Some(path) => {
            send_command(ui, app::Command::ListSubfolders { path });
        }
        None => set_tree_items(ui),
    }
}

/// Opens the folder of a tree node in the list. A node on the open workspace is listed directly.
/// A node on another drive opens that drive first, and then lists the folder.
fn tree_open(ui: &AppWindow, index: i32) {
    let row = usize::try_from(index)
        .ok()
        .and_then(|index| UI.with(|state| state.borrow().tree.get(index).cloned()));
    let Some(row) = row else {
        return;
    };
    if model::is_google_drive_root(&row.path) {
        send_command(ui, app::Command::ListCloud { dir: String::new(), source: app::CloudSource::GoogleDrive });
        return;
    }
    if model::is_nas_root(&row.path) {
        send_command(ui, app::Command::ListCloud { dir: String::new(), source: app::CloudSource::Nas });
        return;
    }
    let Some(root) = model::drive_root_of(&row.path) else {
        return;
    };
    let Some(relative) = model::relative_in_root(&root, &row.path) else {
        return;
    };
    if ui.get_workspace_open() && model::same_directory(ui.get_workspace_root().as_str(), &root) {
        if send_command(ui, app::Command::ListFolder { relative_dir: relative }) {
            ui.invoke_show_files();
        }
    } else {
        UI.with(|state| state.borrow_mut().pending_folder = Some(relative));
        if !send_command(ui, app::Command::OpenDrive { path: root }) {
            UI.with(|state| state.borrow_mut().pending_folder = None);
        }
    }
}

/// Lists the open folder again without a message, when no command is in flight.
fn refresh_folder(ui: &AppWindow) {
    let busy = ui.get_busy() || follow_up_in_flight();
    if !model::should_refresh(busy, ui.get_worker_stopped(), ui.get_workspace_open()) {
        return;
    }
    let command = app::Command::ListFolder { relative_dir: ui.get_current_dir().to_string() };
    UI.with(|state| state.borrow_mut().silent_refresh = true);
    if !queue_command(ui, command) {
        UI.with(|state| state.borrow_mut().silent_refresh = false);
    }
}

/// Reloads the versions of the history page after a restore of the file that page shows. The reload is
/// queued behind the listing that `refresh_folder` queued, so the worker answers the listing first.
fn reload_history_after_restore(ui: &AppWindow, relative_path: String) {
    let shown = UI.with(|state| state.borrow().history_path.as_deref() == Some(relative_path.as_str()));
    if ui.get_page() != 1 || !shown {
        return;
    }
    UI.with(|state| state.borrow_mut().history_reload = true);
    if !queue_command(ui, app::Command::LoadHistory { relative_path }) {
        UI.with(|state| state.borrow_mut().history_reload = false);
    }
}

/// Queues a command without waiting for `busy` to clear. Returns whether it was queued. A command that
/// cannot be queued means the worker has stopped.
fn queue_command(ui: &AppWindow, command: app::Command) -> bool {
    let sent = UI.with(|state| state.borrow().worker.as_ref().is_some_and(|worker| worker.send(command)));
    if !sent {
        ui.set_worker_stopped(true);
    }
    sent
}

/// Whether a silent refresh or a history reload is in flight. Commands sent meanwhile are refused.
fn follow_up_in_flight() -> bool {
    UI.with(|state| {
        let state = state.borrow();
        state.silent_refresh || state.history_reload
    })
}

/// Applies the listing of a silent refresh. A listing equal to the one shown changes nothing.
/// Otherwise the rows are replaced, the status keeps any text other than a listing count, and the
/// selection stays on the same path when that row still exists.
fn apply_silent_listing(ui: &AppWindow, rows: Vec<model::BrowseRow>, truncated: bool) {
    let changed = UI.with(|state| model::listing_changed(&state.borrow().rows, &rows));
    // The truncation notice also depends on the flag. A listing that gains one row past the limit keeps
    // the same kept rows, so only the flag changes.
    if !changed && ui.get_truncated() == truncated {
        return;
    }
    let details = ui.get_details_version();
    let selected_path = ui.get_selected_path().to_string();
    let count = rows.len();
    ui.set_truncated(truncated);
    let status = ui.get_status().to_string();
    if status.starts_with("共 ") || status == app::MSG_LIST_FAILED {
        set_status(ui, &format!("共 {count} 项"), false);
    }
    UI.with(|state| state.borrow_mut().rows = rows);
    fill_folder_items(ui);
    if keep_selection(ui, &selected_path) {
        ui.set_details_version(details);
    }
}

/// Fills `folder-items` with the rows whose names match the search text, in listing order. `visible`
/// records the listing position of each shown row, so that a shown position selects the right row.
fn fill_folder_items(ui: &AppWindow) {
    let query = ui.get_search_text().to_string();
    let (items, visible) = UI.with(|state| {
        let state = state.borrow();
        let visible = model::filter_rows(&state.rows, &query);
        let items: Vec<FileItem> = visible.iter().map(|&position| file_item(&state.rows[position])).collect();
        (items, visible)
    });
    ui.set_folder_items(ModelRc::new(VecModel::from(items)));
    UI.with(|state| state.borrow_mut().visible = visible);
}

/// Keeps the selection on the shown row whose path is `path`. Returns false, and clears the selection,
/// when no shown row has that path.
fn keep_selection(ui: &AppWindow, path: &str) -> bool {
    let selection = UI.with(|state| {
        let state = state.borrow();
        if path.is_empty() {
            return None;
        }
        state.visible.iter().enumerate().find_map(|(shown, &position)| {
            let row = state.rows.get(position)?;
            (row.relative_path == path).then(|| Selection::of(i32::try_from(shown).unwrap_or(-1), row))
        })
    });
    match selection {
        Some(selection) => {
            apply_selection(ui, &selection);
            true
        }
        None => {
            clear_selection(ui);
            false
        }
    }
}

/// Fills the history page for a pending `open-history` request and switches to the page.
fn show_history_page(
    ui: &AppWindow,
    relative_path: String,
    versions: Vec<model::VersionRow>,
    chain_valid: bool,
    event_count: usize,
) {
    let count = versions.len();
    let items: Vec<VersionItem> = versions
        .iter()
        .enumerate()
        .map(|(position, row)| version_item(row, position + 1 < count))
        .collect();
    let note = if versions.is_empty() { NO_VERSIONS_NOTE } else { "" };

    ui.set_history_available(true);
    ui.set_history_title(format!("版本历史：{relative_path}").into());
    ui.set_chain_text(format!("事件 {event_count} 条 · {}", chain_check(chain_valid)).into());
    ui.set_history_note(note.into());
    ui.set_versions(ModelRc::new(VecModel::from(items)));
    clear_diff(ui);
    UI.with(|state| {
        let mut state = state.borrow_mut();
        state.versions = versions;
        state.history_path = Some(relative_path);
    });
    ui.set_page(1);
}

/// Fills the details line of the selected row from a history reply to a select-row request.
/// The line is set only when the reply path equals the selected path.
fn show_current_version(
    ui: &AppWindow,
    relative_path: &str,
    versions: &[model::VersionRow],
    chain_valid: bool,
    event_count: usize,
) {
    let selected_here = ui.get_selected() >= 0 && ui.get_selected_path().as_str() == relative_path;
    if !selected_here {
        return;
    }
    let details = match versions.first() {
        Some(current) => format!(
            "当前版本：v{} · 事件 {event_count} 条 · {}",
            current.number,
            chain_check(chain_valid)
        ),
        None => String::new(),
    };
    ui.set_details_version(details.into());
}

fn chain_check(chain_valid: bool) -> &'static str {
    if chain_valid {
        "事件链校验：通过"
    } else {
        "事件链校验：失败"
    }
}

/// Clears the folder listing, the selection and the breadcrumb until the next listing arrives.
fn clear_folder(ui: &AppWindow) {
    clear_selection(ui);
    ui.set_current_dir("".into());
    ui.set_truncated(false);
    ui.set_search_text("".into());
    ui.set_folder_items(ModelRc::new(VecModel::from(Vec::<FileItem>::new())));
    UI.with(|state| {
        let mut state = state.borrow_mut();
        state.rows.clear();
        state.visible.clear();
    });
}

fn clear_selection(ui: &AppWindow) {
    ui.set_selected(-1);
    ui.set_selected_name("".into());
    ui.set_selected_path("".into());
    ui.set_selected_status("".into());
    ui.set_selected_size("".into());
    ui.set_selected_modified("".into());
    ui.set_selected_is_folder(false);
    ui.set_selected_tracked(false);
    ui.set_selected_sensitive(false);
    ui.set_selected_can_record(false);
    ui.set_details_version("".into());
}

fn clear_history(ui: &AppWindow) {
    ui.set_history_available(false);
    ui.set_history_title("".into());
    ui.set_chain_text("".into());
    ui.set_history_note("".into());
    ui.set_versions(ModelRc::new(VecModel::from(Vec::<VersionItem>::new())));
    UI.with(|state| {
        let mut state = state.borrow_mut();
        state.versions.clear();
        state.history_path = None;
    });
    clear_diff(ui);
}

fn clear_diff(ui: &AppWindow) {
    ui.set_diff_title("".into());
    ui.set_diff_totals("".into());
    ui.set_diff_note("".into());
    ui.set_diff_lines(ModelRc::new(VecModel::from(Vec::<DiffItem>::new())));
}

/// Selects one browse row. `index` is the position in `folder-items`, which the search text may shorten.
/// Only a tracked file asks the worker for its history.
fn select_row(ui: &AppWindow, index: i32) {
    let selection = UI.with(|state| {
        let state = state.borrow();
        let shown = usize::try_from(index).ok()?;
        let position = *state.visible.get(shown)?;
        Some(Selection::of(index, state.rows.get(position)?))
    });
    match selection {
        Some(selection) => show_selection(ui, selection),
        None => clear_selection(ui),
    }
}

fn show_selection(ui: &AppWindow, selection: Selection) {
    apply_selection(ui, &selection);
    ui.set_details_version("".into());
    if selection.tracked && !selection.is_folder {
        send_command(ui, app::Command::LoadHistory { relative_path: selection.path });
    }
}

/// Sets the `selected-*` properties from a selection. It sends no command and keeps the details card.
fn apply_selection(ui: &AppWindow, selection: &Selection) {
    ui.set_selected(selection.index);
    ui.set_selected_name(selection.name.as_str().into());
    ui.set_selected_path(selection.path.as_str().into());
    ui.set_selected_status(selection.status.as_str().into());
    ui.set_selected_size(selection.size.as_str().into());
    ui.set_selected_modified(selection.modified.as_str().into());
    ui.set_selected_is_folder(selection.is_folder);
    ui.set_selected_tracked(selection.tracked);
    ui.set_selected_sensitive(selection.sensitive);
    ui.set_selected_can_record(selection.can_record);
}

/// Goes back or forward one folder in the history of the folder listing: the mouse back and forward buttons,
/// and Alt+Left and Alt+Right. The other pages have no history, so the step does nothing there.
fn step_history(ui: &AppWindow, forward: bool) {
    if !ui.get_workspace_open() || ui.get_page() != 0 || ui.get_section() != 0 {
        return;
    }
    let current = ui.get_current_dir().to_string();
    let target = UI.with(|state| {
        let mut state = state.borrow_mut();
        if forward {
            state.history.begin_forward(&current)
        } else {
            state.history.begin_back(&current)
        }
    });
    let Some(target) = target else {
        return;
    };
    if !send_command(ui, app::Command::ListFolder { relative_dir: target }) {
        UI.with(|state| state.borrow_mut().history.cancel());
    }
}

/// Sets what the location bar shows: the full path of the listed folder, and whether back and forward can step.
fn sync_location(ui: &AppWindow) {
    let path = model::location_path(&ui.get_workspace_root(), &ui.get_current_dir());
    if ui.get_current_path() != path.as_str() {
        ui.set_current_path(path.into());
    }
    let (back, forward) = UI.with(|state| {
        let state = state.borrow();
        (state.history.can_back(), state.history.can_forward())
    });
    ui.set_can_back(back);
    ui.set_can_forward(forward);
}

fn go_up(ui: &AppWindow) {
    let current = ui.get_current_dir().to_string();
    if current.is_empty() {
        return;
    }
    let parent = current
        .rsplit_once('/')
        .map_or_else(String::new, |(parent, _)| parent.to_string());
    send_command(ui, app::Command::ListFolder { relative_dir: parent });
}

fn open_history(ui: &AppWindow) {
    if ui.get_selected() < 0 || ui.get_selected_is_folder() || !ui.get_selected_tracked() {
        return;
    }
    UI.with(|state| state.borrow_mut().history_pending = true);
    let command = app::Command::LoadHistory { relative_path: ui.get_selected_path().to_string() };
    if !send_command(ui, command) {
        UI.with(|state| state.borrow_mut().history_pending = false);
    }
}

/// Records the selected regular file: the first version when it is untracked, a further version
/// when it is tracked. The kernel records a version only when the content changed.
fn capture_selected(ui: &AppWindow) {
    if ui.get_selected() < 0 || !ui.get_selected_can_record() {
        return;
    }
    send_command(ui, app::Command::Capture { relative_path: ui.get_selected_path().to_string() });
}

/// Compares the version at `index` with the version listed after it, which is the one before it in time.
fn compare_with_previous(ui: &AppWindow, index: i32) {
    let pair = UI.with(|state| {
        let state = state.borrow();
        let position = usize::try_from(index).ok()?;
        let newer = state.versions.get(position)?;
        let older = state.versions.get(position + 1)?;
        Some((older.version_id.clone(), newer.version_id.clone()))
    });
    if let Some((older_version_id, newer_version_id)) = pair {
        send_command(ui, app::Command::LoadDiff { older_version_id, newer_version_id });
    }
}

/// Title of a diff, such as `差异 v1 → v2`, looked up from the versions on the history page.
fn pair_title(older_version_id: &str, newer_version_id: &str) -> String {
    UI.with(|state| {
        let state = state.borrow();
        let number = |version_id: &str| {
            state
                .versions
                .iter()
                .find(|row| row.version_id == version_id)
                .map_or_else(|| String::from("v?"), |row| format!("v{}", row.number))
        };
        format!("差异 {} → {}", number(older_version_id), number(newer_version_id))
    })
}

/// A browse row is recordable when it is a regular file: not a folder, not a link, and either tracked
/// or untracked with the status `未记录`. Other entries have another status and are not recordable.
fn can_record(row: &model::BrowseRow) -> bool {
    !row.is_directory && !row.is_link && (row.tracked || row.status_text == UNTRACKED_STATUS)
}

thread_local! {
    static ICON_CACHE: RefCell<fileicon::IconCache> = RefCell::new(fileicon::IconCache::new());
}

fn row_slint_icon(row: &model::BrowseRow) -> (slint::Image, bool) {
    ICON_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        match cache.get_or_fetch(&row.name, row.is_directory) {
            Some(px) => {
                let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                    &px.rgba,
                    px.width,
                    px.height,
                );
                (slint::Image::from_rgba8(buf), true)
            }
            None => (slint::Image::default(), false),
        }
    })
}

fn file_item(row: &model::BrowseRow) -> FileItem {
    let (icon, has_icon) = row_slint_icon(row);
    FileItem {
        name: row.name.as_str().into(),
        relative_path: row.relative_path.as_str().into(),
        is_folder: row.is_directory,
        is_link: row.is_link,
        tracked: row.tracked,
        can_record: can_record(row),
        size_text: row.size_text.as_str().into(),
        modified_text: row.modified_text.as_str().into(),
        status_text: row.status_text.as_str().into(),
        icon,
        has_icon,
    }
}

fn version_item(row: &model::VersionRow, can_compare: bool) -> VersionItem {
    VersionItem {
        label: row.label.as_str().into(),
        time_text: row.time_text.as_str().into(),
        actor: row.actor.as_str().into(),
        reason: row.reason.as_str().into(),
        size_text: row.size_text.as_str().into(),
        sections_text: row.sections_text.as_str().into(),
        hash_short: row.hash_short.as_str().into(),
        availability_text: row.availability_text.as_str().into(),
        sensitive: row.sensitive,
        local: row.local,
        current: row.current,
        can_compare,
    }
}

fn diff_item(line: &model::DiffLine) -> DiffItem {
    let kind = match line.kind {
        model::LineKind::Context => 0,
        model::LineKind::Added => 1,
        model::LineKind::Removed => 2,
        model::LineKind::Gap => 3,
    };
    DiffItem {
        kind,
        old_no: line.old_no.map_or_else(String::new, |number| number.to_string()).into(),
        new_no: line.new_no.map_or_else(String::new, |number| number.to_string()).into(),
        text: line.text.as_str().into(),
    }
}
