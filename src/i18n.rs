//! Internationalization (i18n) framework for LADON.
//!
//! Supports three languages: Simplified Chinese (zh-CN), Japanese (ja), English (en).
//! All user-facing strings, errors, and status messages are externalized here.
//! Language is selected at runtime via environment variable or configuration.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

/// Supported languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    /// Simplified Chinese.
    ZhCn,
    /// Japanese.
    Ja,
    /// English.
    En,
}

impl Language {
    /// Returns the language code (e.g., "zh-CN", "ja", "en").
    pub fn code(&self) -> &'static str {
        match self {
            Language::ZhCn => "zh-CN",
            Language::Ja => "ja",
            Language::En => "en",
        }
    }

    /// Returns the native name of the language.
    pub fn native_name(&self) -> &'static str {
        match self {
            Language::ZhCn => "简体中文",
            Language::Ja => "日本語",
            Language::En => "English",
        }
    }

    /// Returns the English name of the language.
    pub fn english_name(&self) -> &'static str {
        match self {
            Language::ZhCn => "Simplified Chinese",
            Language::Ja => "Japanese",
            Language::En => "English",
        }
    }

    /// All supported languages.
    pub fn all() -> &'static [Language] {
        &[Language::ZhCn, Language::Ja, Language::En]
    }

    /// Parses a language code (case-insensitive).
    pub fn parse(code: &str) -> Option<Self> {
        match code.to_lowercase().as_str() {
            "zh" | "zh-cn" | "zh-hans" | "chinese" | "cn" => Some(Language::ZhCn),
            "ja" | "jp" | "japanese" => Some(Language::Ja),
            "en" | "en-us" | "en-gb" | "english" => Some(Language::En),
            _ => None,
        }
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code())
    }
}

impl Default for Language {
    fn default() -> Self {
        Language::ZhCn
    }
}

/// Message catalog key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageKey(pub String);

impl MessageKey {
    pub fn new(key: &str) -> Self {
        Self(key.to_string())
    }
}

impl fmt::Display for MessageKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A single translation entry with optional plural forms.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Translation {
    /// Singular form (used for count = 1 or when no plural).
    pub one: String,
    /// Plural form (used for count != 1 in languages with plurals).
    #[serde(default)]
    pub other: Option<String>,
    /// Zero form (for count = 0, used in some languages).
    #[serde(default)]
    pub zero: Option<String>,
}

impl Translation {
    pub fn new(one: &str) -> Self {
        Self {
            one: one.to_string(),
            other: None,
            zero: None,
        }
    }

    pub fn with_plural(one: &str, other: &str) -> Self {
        Self {
            one: one.to_string(),
            other: Some(other.to_string()),
            zero: None,
        }
    }

    pub fn with_zero(one: &str, other: &str, zero: &str) -> Self {
        Self {
            one: one.to_string(),
            other: Some(other.to_string()),
            zero: Some(zero.to_string()),
        }
    }

    /// Formats for a given count.
    pub fn format(&self, count: usize) -> &str {
        match count {
            0 if self.zero.is_some() => self.zero.as_ref().unwrap(),
            1 => &self.one,
            _ if self.other.is_some() => self.other.as_ref().unwrap(),
            _ => &self.one,
        }
    }
}

/// Message catalog for one language.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    messages: HashMap<String, Translation>,
}

impl Catalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: &str, translation: Translation) {
        self.messages.insert(key.to_string(), translation);
    }

    pub fn get(&self, key: &str) -> Option<&Translation> {
        self.messages.get(key)
    }

    pub fn get_formatted(&self, key: &str, count: usize) -> Option<String> {
        self.messages.get(key).map(|t| t.format(count).to_string())
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

/// Complete message bundle for all languages.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageBundle {
    catalogs: HashMap<Language, Catalog>,
}

impl MessageBundle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn catalog(&self, lang: Language) -> Option<&Catalog> {
        self.catalogs.get(&lang)
    }

    pub fn catalog_mut(&mut self, lang: Language) -> &mut Catalog {
        self.catalogs.entry(lang).or_default()
    }

    pub fn set(&mut self, lang: Language, key: &str, translation: Translation) {
        self.catalogs.entry(lang).or_default().insert(key, translation);
    }

    pub fn get(&self, lang: Language, key: &str) -> Option<&Translation> {
        self.catalogs.get(&lang)?.get(key)
    }

    pub fn get_formatted(&self, lang: Language, key: &str, count: usize) -> Option<String> {
        self.catalogs.get(&lang)?.get_formatted(key, count)
    }

    pub fn languages(&self) -> Vec<Language> {
        self.catalogs.keys().copied().collect()
    }

    /// Merges another bundle into this one (for overrides).
    pub fn merge(&mut self, other: MessageBundle) {
        for (lang, catalog) in other.catalogs {
            let target = self.catalogs.entry(lang).or_default();
            for (key, translation) in catalog.messages {
                target.insert(&key, translation);
            }
        }
    }
}

/// Global i18n instance.
#[derive(Debug)]
pub struct I18n {
    bundle: Arc<MessageBundle>,
    current_lang: RwLock<Language>,
    fallback_lang: Language,
}

impl I18n {
    /// Creates a new i18n instance with the built-in message bundle.
    pub fn new() -> Self {
        let bundle = Arc::new(builtin_bundle());
        let current_lang = detect_language();
        Self {
            bundle,
            current_lang: RwLock::new(current_lang),
            fallback_lang: Language::En,
        }
    }

    /// Creates an i18n instance with a custom bundle (for testing/overrides).
    pub fn with_bundle(bundle: MessageBundle) -> Self {
        let current_lang = detect_language();
        Self {
            bundle: Arc::new(bundle),
            current_lang: RwLock::new(current_lang),
            fallback_lang: Language::En,
        }
    }

    /// Returns the current language.
    pub fn language(&self) -> Language {
        *self.current_lang.read().unwrap()
    }

    /// Sets the current language.
    pub fn set_language(&self, lang: Language) {
        *self.current_lang.write().unwrap() = lang;
    }

    /// Sets the current language from a code string.
    pub fn set_language_code(&self, code: &str) -> bool {
        if let Some(lang) = Language::parse(code) {
            self.set_language(lang);
            true
        } else {
            false
        }
    }

    /// Returns the fallback language.
    pub fn fallback_language(&self) -> Language {
        self.fallback_lang
    }

    /// Sets the fallback language.
    pub fn set_fallback_language(&mut self, lang: Language) {
        self.fallback_lang = lang;
    }

    /// Translates a message key with optional count for pluralization.
    pub fn t(&self, key: &str) -> String {
        self.t_with_count(key, 1)
    }

    /// Translates a message key with count for pluralization.
    pub fn t_count(&self, key: &str, count: usize) -> String {
        self.t_with_count(key, count)
    }

    fn t_with_count(&self, key: &str, count: usize) -> String {
        let lang = self.language();
        if let Some(translation) = self.bundle.get(lang, key) {
            return translation.format(count).to_string();
        }
        // Fallback to fallback language
        if let Some(translation) = self.bundle.get(self.fallback_lang, key) {
            return translation.format(count).to_string();
        }
        // Ultimate fallback: return the key itself
        key.to_string()
    }

    /// Translates with named parameters.
    pub fn t_params(&self, key: &str, params: &HashMap<&str, &str>) -> String {
        let template = self.t(key);
        let mut result = template;
        for (k, v) in params {
            result = result.replace(&format!("{{{}}}", k), v);
        }
        result
    }

    /// Returns all available languages.
    pub fn available_languages(&self) -> Vec<Language> {
        self.bundle.languages()
    }

    /// Returns the message bundle (for inspection/export).
    pub fn bundle(&self) -> &MessageBundle {
        &self.bundle
    }
}

impl Default for I18n {
    fn default() -> Self {
        Self::new()
    }
}

/// Global i18n instance (initialized on first use).
static GLOBAL_I18N: OnceLock<I18n> = OnceLock::new();

/// Returns the global i18n instance, initializing it if needed.
pub fn global() -> &'static I18n {
    GLOBAL_I18N.get_or_init(I18n::new)
}

/// Initializes the global i18n instance with a custom bundle.
pub fn init_global(bundle: MessageBundle) -> Result<(), I18n> {
    GLOBAL_I18N.set(I18n::with_bundle(bundle))
}

/// Convenience function: translates using the global instance.
pub fn t(key: &str) -> String {
    global().t(key)
}

/// Convenience function: translates with count using the global instance.
pub fn t_count(key: &str, count: usize) -> String {
    global().t_count(key, count)
}

/// Convenience function: translates with params using the global instance.
pub fn t_params(key: &str, params: &HashMap<&str, &str>) -> String {
    global().t_params(key, params)
}

/// Detects the user's preferred language from environment.
fn detect_language() -> Language {
    // Priority: LADON_LANG > LANG > system default
    if let Ok(lang) = std::env::var("LADON_LANG") {
        if let Some(lang) = Language::parse(&lang) {
            return lang;
        }
    }
    if let Ok(lang) = std::env::var("LANG") {
        if let Some(lang) = Language::parse(&lang) {
            return lang;
        }
    }
    Language::ZhCn // Default to Chinese for LADON's primary audience
}

/// Builds the built-in message bundle with all translations.
fn builtin_bundle() -> MessageBundle {
    let mut bundle = MessageBundle::new();

    // ========== Core UI Messages ==========
    add_messages(&mut bundle, "app.title", "LADON", "LADON", "LADON");
    add_messages(&mut bundle, "app.no_workspace", "请先打开或初始化一个工作区。", "ワークスペースを開くか初期化してください。", "Please open or initialize a workspace first.");
    add_messages(&mut bundle, "app.invalid_path", "该路径无效，或包含链接、重解析点，或位于工作区之外，已拒绝访问。", "パスが無効、またはリンク、再解析ポイント、ワークスペース外を含むためアクセス拒否。", "Invalid path, or contains links, reparse points, or is outside workspace; access denied.");
    add_messages(&mut bundle, "app.not_found", "找不到该文件、文件夹或版本。", "ファイル、フォルダ、バージョンが見つかりません。", "File, folder, or version not found.");
    add_messages(&mut bundle, "app.not_confirmed", "需要先确认才能初始化该文件夹。", "初期化前に確認が必要です。", "Confirmation required before initializing this folder.");
    add_messages(&mut bundle, "app.root_refused", "不能把用户主目录本身作为工作区，请选择其中的子文件夹。", "ユーザーホームディレクトリ自体をワークスペースにすることはできません。サブフォルダを選択してください。", "Cannot use user home directory as workspace; please select a subfolder.");
    add_messages(&mut bundle, "app.rule_file_refused", "规则文件 .LADONignore 不作为历史记录对象。", "ルールファイル .LADONignore は履歴記録の対象外です。", "Rule file .LADONignore is not a history tracking target.");
    add_messages(&mut bundle, "app.internal_refused", "内部目录 .ladon 和 .git 不作为历史记录对象。", "内部ディレクトリ .ladon と .git は履歴記録の対象外です。", "Internal directories .ladon and .git are not history tracking targets.");
    add_messages(&mut bundle, "app.rule_parse_failed", "规则文件 .LADONignore 无法解析，已停止记录。请先修正该文件。", "ルールファイル .LADONignore を解析できません。記録を停止しました。まずファイルを修正してください。", "Rule file .LADONignore cannot be parsed; recording stopped. Please fix the file first.");
    add_messages(&mut bundle, "app.open_failed", "无法打开该工作区。请检查 .ladon 目录和 .LADONignore 规则文件是否完整。", "ワークスペースを開けません。.ladon ディレクトリと .LADONignore ルールファイルが完全か確認してください。", "Cannot open workspace. Please check .ladon directory and .LADONignore rule file.");
    add_messages(&mut bundle, "app.init_failed", "无法初始化该文件夹。请检查该文件夹的写入权限。", "フォルダを初期化できません。書き込み権限を確認してください。", "Cannot initialize folder. Please check write permissions.");
    add_messages(&mut bundle, "app.drive_init_failed", "无法初始化该驱动器。请检查写入权限；访问系统盘等受保护位置时，请以管理员身份运行 LADON。", "ドライブを初期化できません。書き込み権限を確認；システムドライブ等の保護された場所にアクセスする場合は管理者として実行してください。", "Cannot initialize drive. Check write permissions; run as admin for protected locations like system drive.");
    add_messages(&mut bundle, "app.list_failed", "无法读取该文件夹。", "フォルダを読み取れません。", "Cannot read folder.");
    add_messages(&mut bundle, "app.capture_failed", "无法记录该文件，请稍后重试。", "ファイルを記録できません。後で再試行してください。", "Cannot record file; please retry later.");
    add_messages(&mut bundle, "app.history_failed", "无法读取该文件的历史。", "ファイルの履歴を読み取れません。", "Cannot read file history.");
    add_messages(&mut bundle, "app.diff_failed", "无法读取这两个版本的内容。", "2つのバージョンの内容を読み取れません。", "Cannot read content of both versions.");
    add_messages(&mut bundle, "app.internal_error", "内部错误，操作未能完成。请重试；若再次出现，请重新打开应用。", "内部エラーで操作が完了できません。再試行してください。再発する場合はアプリを再起動してください。", "Internal error; operation failed. Please retry; if it recurs, restart the app.");
    add_messages(&mut bundle, "app.diff_binary", "二进制文件，不显示文本差异。", "バイナリファイルのためテキスト差分を表示しません。", "Binary file; text diff not shown.");
    add_messages(&mut bundle, "app.diff_not_utf8", "文件不是 UTF-8 文本，不显示文本差异。", "ファイルが UTF-8 テキストではないためテキスト差分を表示しません。", "File is not UTF-8 text; text diff not shown.");
    add_messages(&mut bundle, "app.diff_too_large", "文件超过 2 MiB，不显示文本差异。", "ファイルが 2 MiB を超えるためテキスト差分を表示しません。", "File exceeds 2 MiB; text diff not shown.");
    add_messages(&mut bundle, "app.diff_cold", "该版本的内容不在本地，暂不能比较。", "このバージョンの内容がローカルにないため比較できません。", "Version content not local; cannot compare.");
    add_messages(&mut bundle, "app.diff_approximate", "差异计算超过 2 秒，结果可能不是最小改动。", "差分計算が 2 秒を超えたため、結果が最小差分ではない可能性があります。", "Diff calculation exceeded 2 seconds; result may not be minimal.");
    add_messages(&mut bundle, "app.diff_truncated", "差异超过 4000 行，仅显示前 4000 行。", "差分が 4000 行を超えるため、最初の 4000 行のみ表示。", "Diff exceeds 4000 lines; only first 4000 shown.");
    add_messages(&mut bundle, "app.open_file_failed", "无法用关联程序打开该文件。", "関連付けプログラムでファイルを開けません。", "Cannot open file with associated program.");
    add_messages(&mut bundle, "app.name_exists", "同名的文件或文件夹已存在。", "同名のファイルまたはフォルダが既に存在します。", "File or folder with same name already exists.");
    add_messages(&mut bundle, "app.rename_tracked", "已记录历史的文件或文件夹暂不能重命名。", "履歴記録済みのファイル/フォルダは現時点ではリネームできません。", "Tracked file or folder cannot be renamed yet.");
    add_messages(&mut bundle, "app.delete_failed", "无法移入回收站，请稍后重试。", "ごみ箱に移動できません。後で再試行してください。", "Cannot move to recycle bin; please retry later.");
    add_messages(&mut bundle, "app.nas_folder_invalid", "请输入一个已存在的 NAS 文件夹的绝对路径。", "既存の NAS フォルダの絶対パスを入力してください。", "Please enter an existing NAS folder absolute path.");
    add_messages(&mut bundle, "app.settings_failed", "无法保存设置，请检查 LADON 设置文件夹的写入权限。", "設定を保存できません。LADON 設定フォルダの書き込み権限を確認してください。", "Cannot save settings; check LADON settings folder write permissions.");
    add_messages(&mut bundle, "app.archive_key_missing", "未设置归档密钥（环境变量 LADON_ARCHIVE_KEY_HEX）。", "アーカイブキーが未設定（環境変数 LADON_ARCHIVE_KEY_HEX）。", "Archive key not set (env var LADON_ARCHIVE_KEY_HEX).");
    add_messages(&mut bundle, "app.token_missing", "未设置 Google Drive 访问令牌（环境变量 LADON_GOOGLE_ACCESS_TOKEN）。", "Google Drive アクセストークン未設定（環境変数 LADON_GOOGLE_ACCESS_TOKEN）。", "Google Drive access token not set (env var LADON_GOOGLE_ACCESS_TOKEN).");
    add_messages(&mut bundle, "app.archive_refused", "该内容被标记为敏感，不能发送到外部位置。", "このコンテンツは機密マーク付きのため外部に送信できません。", "Content marked sensitive; cannot send to external location.");
    add_messages(&mut bundle, "app.archive_failed", "无法归档该版本，请稍后重试。", "バージョンをアーカイブできません。後で再試行してください。", "Cannot archive version; please retry later.");
    add_messages(&mut bundle, "app.restore_diverged", "当前文件在工作区之外被修改，已停止恢复。请先记录当前版本后再恢复。", "現在のファイルがワークスペース外で変更されたため復元を停止。先に現在のバージョンを記録してから復元してください。", "Current file modified outside workspace; restore stopped. Record current version first.");
    add_messages(&mut bundle, "app.restore_cold", "该版本的内容不在本地，请先选择归档位置。", "このバージョンの内容がローカルにありません。まずアーカイブ場所を選択してください。", "Version content not local; please select archive location first.");
    add_messages(&mut bundle, "app.restore_failed", "无法恢复该版本。", "バージョンを復元できません。", "Cannot restore version.");

    // ========== Navigation & Sections ==========
    add_messages(&mut bundle, "nav.this_pc", "此电脑", "このPC", "This PC");
    add_messages(&mut bundle, "nav.quick_access", "快速访问", "クイックアクセス", "Quick Access");
    add_messages(&mut bundle, "nav.file_browse", "文件浏览", "ファイルブラウズ", "File Browse");
    add_messages(&mut bundle, "nav.search", "搜索", "検索", "Search");
    add_messages(&mut bundle, "nav.doc_tasks", "文档任务", "ドキュメントタスク", "Doc Tasks");
    add_messages(&mut bundle, "nav.filespace", "FileSpace", "FileSpace", "FileSpace");
    add_messages(&mut bundle, "nav.cloud_storage", "云盘存储", "クラウドストレージ", "Cloud Storage");
    add_messages(&mut bundle, "nav.version_history", "版本历史", "バージョン履歴", "Version History");
    add_messages(&mut bundle, "nav.ladon_ignore", "LADON Ignore", "LADON Ignore", "LADON Ignore");

    add_messages(&mut bundle, "section.browse", "文件浏览", "ファイルブラウズ", "Browse");
    add_messages(&mut bundle, "section.doc_tasks", "文档任务", "ドキュメントタスク", "Doc Tasks");
    add_messages(&mut bundle, "section.filespace", "FileSpace", "FileSpace", "FileSpace");
    add_messages(&mut bundle, "section.storage", "存储中心", "ストレージセンター", "Storage");
    add_messages(&mut bundle, "section.ladon_ignore", "LADON Ignore", "LADON Ignore", "LADON Ignore");

    // ========== File List ==========
    add_messages(&mut bundle, "file.new_folder", "新建文件夹", "フォルダ作成", "New Folder");
    add_messages(&mut bundle, "file.copy", "复制", "コピー", "Copy");
    add_messages(&mut bundle, "file.share", "分享", "共有", "Share");
    add_messages(&mut bundle, "file.doc_task", "文档任务", "ドキュメントタスク", "Doc Task");
    add_messages(&mut bundle, "file.ai_tags", "AI 标签", "AI タグ", "AI Tags");
    add_messages(&mut bundle, "file.history", "历史", "履歴", "History");
    add_messages(&mut bundle, "file.agent_api", "Agent API", "Agent API", "Agent API");
    add_messages(&mut bundle, "file.details_toggle", "详情", "詳細", "Details");
    add_messages(&mut bundle, "file.details_hide", "收起详情", "詳細を隠す", "Hide Details");
    add_messages(&mut bundle, "file.open_folder", "进入文件夹", "フォルダに入る", "Open Folder");
    add_messages(&mut bundle, "file.capture_new", "记录此文件", "このファイルを記録", "Record File");
    add_messages(&mut bundle, "file.capture_update", "记录新版本", "新バージョンを記録", "Record New Version");
    add_messages(&mut bundle, "file.view_history", "查看完整历史", "完全な履歴を見る", "View Full History");
    add_messages(&mut bundle, "file.name", "名称", "名前", "Name");
    add_messages(&mut bundle, "file.modified", "修改时间", "更新日時", "Modified");
    add_messages(&mut bundle, "file.size", "大小", "サイズ", "Size");
    add_messages(&mut bundle, "file.status", "状态", "ステータス", "Status");
    add_messages(&mut bundle, "file.untracked", "未记录", "未記録", "Untracked");
    add_messages(&mut bundle, "file.tracked", "已记录 v{}", "記録済み v{}", "Tracked v{}");
    add_messages(&mut bundle, "file.sensitive", "敏感 v{}", "機密 v{}", "Sensitive v{}");
    add_messages(&mut bundle, "file.link", "链接（不跟随）", "リンク（非追跡）", "Link (not followed)");
    add_messages(&mut bundle, "file.other", "其他", "その他", "Other");
    add_messages(&mut bundle, "file.empty_folder", "此文件夹为空", "このフォルダは空です", "Folder is empty");
    add_messages(&mut bundle, "file.no_workspace_hint", "在上方输入工作区路径，然后点击“打开”。", "上部にワークスペースパスを入力し、「開く」をクリック。", "Enter workspace path above and click Open.");
    add_messages(&mut bundle, "file.truncated", "仅显示前 5000 项，文件夹中还有更多项目。", "最初の 5000 項のみ表示；フォルダにさらに項目があります。", "Only first 5000 items shown; folder has more.");
    add_messages(&mut bundle, "file.worker_stopped", "后台服务已停止，请关闭并重新打开应用。", "バックグラウンドサービスが停止しました。アプリを閉じて再度開いてください。", "Background service stopped; close and reopen app.");

    // ========== Version History ==========
    add_messages(&mut bundle, "history.title", "版本历史：{}", "バージョン履歴：{}", "Version History: {}");
    add_messages(&mut bundle, "history.back", "← 返回浏览", "← ブラウズに戻る", "← Back to Browse");
    add_messages(&mut bundle, "history.chain_valid", "事件链校验：通过", "イベントチェーン検証：合格", "Event chain verification: passed");
    add_messages(&mut bundle, "history.chain_invalid", "事件链校验：失败", "イベントチェーン検証：不合格", "Event chain verification: failed");
    add_messages(&mut bundle, "history.no_versions", "该文件还没有版本。", "このファイルにはバージョンがありません。", "This file has no versions yet.");
    add_messages(&mut bundle, "history.current_version", "当前版本", "現在のバージョン", "Current Version");
    add_messages(&mut bundle, "history.compare_prev", "与上一版比较", "前バージョンと比較", "Compare with Previous");
    add_messages(&mut bundle, "history.archive_nas", "归档到 NAS", "NAS にアーカイブ", "Archive to NAS");
    add_messages(&mut bundle, "history.archive_google", "归档到 Google Drive", "Google Drive にアーカイブ", "Archive to Google Drive");
    add_messages(&mut bundle, "history.restore", "恢复此版本", "このバージョンを復元", "Restore This Version");
    add_messages(&mut bundle, "history.confirm_restore", "确认要恢复此版本吗？", "このバージョンを復元しますか？", "Confirm restore this version?");
    add_messages(&mut bundle, "history.version_label", "v{}", "v{}", "v{}");
    add_messages(&mut bundle, "history.actor_reason", "{} · {}", "{} · {}", "{} · {}");
    add_messages(&mut bundle, "history.size_sections", "{} · {}", "{} · {}", "{} · {}");
    add_messages(&mut bundle, "history.hash", "{}", "{}", "{}");
    add_messages(&mut bundle, "history.availability_local", "本地可读", "ローカル読取可", "Local readable");
    add_messages(&mut bundle, "history.availability_sensitive", "本地可读 · 敏感，不外传", "ローカル読取可 · 機密、外部送信不可", "Local readable · Sensitive, no external");
    add_messages(&mut bundle, "history.availability_cold", "内容不在本地，暂不可比较", "内容がローカルにないため比較不可", "Content not local; cannot compare");

    // ========== Diff ==========
    add_messages(&mut bundle, "diff.title", "差异 {} → {}", "差分 {} → {}", "Diff {} → {}");
    add_messages(&mut bundle, "diff.totals", "+{} −{}", "+{} −{}", "+{} −{}");
    add_messages(&mut bundle, "diff.select_compare", "选择“与上一版比较”查看差异。", "「前バージョンと比較」を選択して差分を見る。", "Select \"Compare with Previous\" to view diff.");
    add_messages(&mut bundle, "diff.approximate", "差异计算超过 2 秒，结果可能不是最小改动。", "差分計算が 2 秒を超えたため、結果が最小差分ではない可能性があります。", "Diff calculation exceeded 2 seconds; result may not be minimal.");
    add_messages(&mut bundle, "diff.truncated", "差异超过 4000 行，仅显示前 4000 行。", "差分が 4000 行を超えるため、最初の 4000 行のみ表示。", "Diff exceeds 4000 lines; only first 4000 shown.");

    // ========== Document Tasks (REQ-042) ==========
    add_messages(&mut bundle, "doc_task.title", "要件定义.md", "要件定義.md", "Requirements.md");
    add_messages(&mut bundle, "doc_task.subtitle", "产品设计 · 文档即任务", "製品設計 · ドキュメント即タスク", "Product Design · Doc as Task");
    add_messages(&mut bundle, "doc_task.synced", "已同步", "同期済み", "Synced");
    add_messages(&mut bundle, "doc_task.generate_plan", "生成变更计划", "変更計画生成", "Generate Plan");
    add_messages(&mut bundle, "doc_task.content_title", "要件定义书", "要件定義書", "Requirements Spec");
    add_messages(&mut bundle, "doc_task.req_ref", "REQ-{} 自动同步流程", "REQ-{} 自動同期フロー", "REQ-{} Auto-sync Flow");
    add_messages(&mut bundle, "doc_task.content_body", "系统在检测到文件版本变化后生成同步计划，并在本地完成差异比对。所有内容仅在授权工作区内处理，不向外部服务发送敏感资料。", "システムはファイルバージョン変更を検知すると同期計画を生成し、ローカルで差分比較を完了。すべてのコンテンツは認可済みワークスペース内でのみ処理され、機密情報は外部サービスに送信されません。", "System generates sync plan on file version change and completes diff locally. All content processed only in authorized workspace; no sensitive data sent to external services.");
    add_messages(&mut bundle, "doc_task.annotation_label", "批注 · {}", "批注 · {}", "Annotation · {}");
    add_messages(&mut bundle, "doc_task.task_list", "文档任务", "ドキュメントタスク", "Document Tasks");
    add_messages(&mut bundle, "doc_task.task_status_todo", "待处理", "未処理", "To Do");
    add_messages(&mut bundle, "doc_task.task_status_doing", "进行中", "進行中", "In Progress");
    add_messages(&mut bundle, "doc_task.task_status_done", "已完成", "完了", "Done");
    add_messages(&mut bundle, "doc_task.section_heading", "第 {} 节 · {}", "第 {} 節 · {}", "Section {} · {}");
    add_messages(&mut bundle, "doc_task.section_diff_note", "每次保存都会形成一个版本。版本之间的差异按行展示，二进制文件不展开比较。", "保存ごとにバージョンが作成されます。バージョン間の差分を行単位で表示、バイナリは比較対象外。", "Each save creates a version. Diffs shown line by line; binaries not compared.");
    add_messages(&mut bundle, "doc_task.tag_basic_design", "基本设计", "基本設計", "Basic Design");
    add_messages(&mut bundle, "doc_task.tag_test_case", "ST-{}", "ST-{}", "ST-{}");
    add_messages(&mut bundle, "doc_task.tag_nema", "architecture.nema", "architecture.nema", "architecture.nema");

    // ========== FileSpace ==========
    add_messages(&mut bundle, "filespace.title", "FileSpace · 并行工作区", "FileSpace · 並行ワークスペース", "FileSpace · Parallel Workspace");
    add_messages(&mut bundle, "filespace.subtitle", "TaskSpace 模式 · Snapshot 隔离 · Commit Coordinator 统一合并", "TaskSpace モード · スナップショット分離 · コミットコーディネータ統合マージ", "TaskSpace Mode · Snapshot Isolation · Commit Coordinator Unified Merge");
    add_messages(&mut bundle, "filespace.agent_card", "{}", "{}", "{}");
    add_messages(&mut bundle, "filespace.plan_queue", "Agent 操作计划 · 提交审查", "Agent 操作計画 · 提出審査", "Agent Plans · Commit Review");
    add_messages(&mut bundle, "filespace.plan_item", "{}", "{}", "{}");
    add_messages(&mut bundle, "filespace.status_running", "运行中", "実行中", "Running");
    add_messages(&mut bundle, "filespace.status_waiting", "等待", "待機", "Waiting");
    add_messages(&mut bundle, "filespace.status_done", "完成", "完了", "Done");
    add_messages(&mut bundle, "filespace.status_pending", "待审查", "審査待ち", "Pending Review");
    add_messages(&mut bundle, "filespace.status_approved", "已通过", "承認済み", "Approved");

    // ========== Storage ==========
    add_messages(&mut bundle, "storage.title", "存储中心", "ストレージセンター", "Storage Center");
    add_messages(&mut bundle, "storage.note", "这里显示真实的连接状态。云盘与 NAS 的归档尚未接入，因此没有归档记录。", "ここでは実際の接続状態を表示。クラウドと NAS のアーカイブは未接続のため記録なし。", "Shows actual connection status. Cloud and NAS archives not connected; no archive records.");
    add_messages(&mut bundle, "storage.local", "本地工作区", "ローカルワークスペース", "Local Workspace");
    add_messages(&mut bundle, "storage.local_opened", "已打开", "開いている", "Opened");
    add_messages(&mut bundle, "storage.local_closed", "未打开", "未開", "Not Opened");
    add_messages(&mut bundle, "storage.google_drive", "Google Drive", "Google Drive", "Google Drive");
    add_messages(&mut bundle, "storage.token_set", "已设置令牌", "トークン設定済み", "Token Set");
    add_messages(&mut bundle, "storage.token_not_set", "未设置令牌", "トークン未設定", "Token Not Set");
    add_messages(&mut bundle, "storage.token_hint", "令牌来自环境变量 LADON_GOOGLE_ACCESS_TOKEN", "トークンは環境変数 LADON_GOOGLE_ACCESS_TOKEN から", "Token from env var LADON_GOOGLE_ACCESS_TOKEN");
    add_messages(&mut bundle, "storage.token_hint_set", "设置环境变量 LADON_GOOGLE_ACCESS_TOKEN 后可归档", "環境変数 LADON_GOOGLE_ACCESS_TOKEN 設定後にアーカイブ可能", "Archive available after setting env var LADON_GOOGLE_ACCESS_TOKEN");
    add_messages(&mut bundle, "storage.nas", "NAS", "NAS", "NAS");
    add_messages(&mut bundle, "storage.nas_not_set", "未设置", "未設定", "Not Set");
    add_messages(&mut bundle, "storage.nas_folder_label", "NAS 文件夹", "NAS フォルダ", "NAS Folder");
    add_messages(&mut bundle, "storage.save", "保存", "保存", "Save");
    add_messages(&mut bundle, "storage.archive_records", "归档记录", "アーカイブ記録", "Archive Records");
    add_messages(&mut bundle, "storage.no_archives", "暂无归档记录。", "アーカイブ記録なし。", "No archive records yet.");

    // ========== LADON Ignore ==========
    add_messages(&mut bundle, "ignore.title", ".LADONignore · 敏感资源保护", ".LADONignore · 機密リソース保護", ".LADONignore · Sensitive Resource Protection");
    add_messages(&mut bundle, "ignore.desc", "列出的路径不会被发送到外部存储或 AI；本地历史仍然保留。", "リストされたパスは外部ストレージや AI に送信されません；ローカル履歴は保持。", "Listed paths not sent to external storage or AI; local history retained.");
    add_messages(&mut bundle, "ignore.rule_comment", "# 敏感资源", "# 機密リソース", "# Sensitive Resources");
    add_messages(&mut bundle, "ignore.rule_note_comment", "# 个人笔记 · 不向外传输", "# 個人メモ · 外部送信なし", "# Personal Notes · No External Transfer");
    add_messages(&mut bundle, "ignore.tester_title", "规则测试", "ルールテスト", "Rule Tester");
    add_messages(&mut bundle, "ignore.tester_path_label", "测试路径", "テストパス", "Test Path");
    add_messages(&mut bundle, "ignore.tester_blocked", "已阻止 · 外部传输", "ブロック済み · 外部送信", "Blocked · External Transfer");
    add_messages(&mut bundle, "ignore.tester_local_ok", "本地历史：允许", "ローカル履歴：許可", "Local History: Allowed");
    add_messages(&mut bundle, "ignore.tester_ai_blocked", "AI 嵌入：禁止", "AI 埋め込み：禁止", "AI Embedding: Blocked");
    add_messages(&mut bundle, "ignore.tester_view_blocked", "查看被阻止文件", "ブロックされたファイルを見る", "View Blocked Files");

    // ========== Chat / Communication (REQ-055/056) ==========
    add_messages(&mut bundle, "chat.ai_tab", "AI 助手", "AI アシスタント", "AI Assistant");
    add_messages(&mut bundle, "chat.team_tab", "团队通信", "チーム通信", "Team Chat");
    add_messages(&mut bundle, "chat.collapse", "收起", "折りたたみ", "Collapse");
    add_messages(&mut bundle, "chat.placeholder", "向 AI 或成员发送消息…", "AI またはメンバーにメッセージ…", "Send message to AI or team…");
    add_messages(&mut bundle, "chat.send", "发送", "送信", "Send");
    add_messages(&mut bundle, "chat.status", "状态: {}", "ステータス: {}", "Status: {}");
    add_messages(&mut bundle, "chat.processing", "处理中…", "処理中…", "Processing…");

    // ========== Settings / About ==========
    add_messages(&mut bundle, "settings.title", "设置", "設定", "Settings");
    add_messages(&mut bundle, "about.title", "关于 LADON", "LADON について", "About LADON");
    add_messages(&mut bundle, "help.title", "帮助", "ヘルプ", "Help");

    // ========== Status Messages ==========
    add_messages(&mut bundle, "status.busy", "正在处理，请稍候。", "処理中、少々お待ちください。", "Processing, please wait.");
    add_messages(&mut bundle, "status.opened", "已打开工作区", "ワークスペースを開きました", "Workspace opened");
    add_messages(&mut bundle, "status.unchanged", "内容与最新版本相同，未新增版本", "内容が最新版本と同じためバージョン未追加", "Content same as latest; no new version");
    add_messages(&mut bundle, "status.captured", "已记录为 v{}", "v{} として記録", "Recorded as v{}");
    add_messages(&mut bundle, "status.folder_created", "已新建文件夹", "フォルダ作成済み", "Folder created");
    add_messages(&mut bundle, "status.renamed", "已重命名", "リネーム済み", "Renamed");
    add_messages(&mut bundle, "status.deleted", "已移入回收站", "ごみ箱に移動", "Moved to Recycle Bin");
    add_messages(&mut bundle, "status.archived", "已归档到 {}", "{} にアーカイブ", "Archived to {}");
    add_messages(&mut bundle, "status.restored", "已恢复为 v{}", "v{} として復元", "Restored as v{}");
    add_messages(&mut bundle, "status.file_opened", "已用关联程序打开", "関連付けプログラムで開きました", "Opened with associated program");
    add_messages(&mut bundle, "status.synced", "已同步", "同期済み", "Synced");
    add_messages(&mut bundle, "status.no_workspace", "未打开工作区", "ワークスペース未オープン", "No workspace open");

    // ========== Errors ==========
    add_messages(&mut bundle, "error.migration_backup", "E_MIGRATION_BACKUP: the migration backup could not be verified ({})", "E_MIGRATION_BACKUP: 移行バックアップを検証できませんでした ({})", "E_MIGRATION_BACKUP: migration backup could not be verified ({})");
    add_messages(&mut bundle, "error.store_busy", "E_STORE_BUSY: the database is in use by another process; gave up after {} attempts ({})", "E_STORE_BUSY: データベースが別プロセス使用中；{} 回試行後断念 ({})", "E_STORE_BUSY: database in use by another process; gave up after {} attempts ({})");
    add_messages(&mut bundle, "error.name_invalid", "名称无效：不能为空，不能包含 \\ / : * ? \" < > |，不能以点或空格结尾，不能是系统保留名。", "名称無効：空不可、\\ / : * ? \" < > | 含不可、ドット/スペース終端不可、システム予約名不可。", "Invalid name: cannot be empty, contain \\ / : * ? \" < > |, end with dot/space, or be a system reserved name.");
    add_messages(&mut bundle, "error.rule_file_name", "名称无效：不能使用规则文件名 .LADONignore。", "名称無効：ルールファイル名 .LADONignore は使用不可。", "Invalid name: cannot use rule file name .LADONignore.");

    // ========== Plugin Messages (REQ-045) ==========
    add_messages(&mut bundle, "plugin.loaded", "插件已加载：{}", "プラグイン読み込み完了：{}", "Plugin loaded: {}");
    add_messages(&mut bundle, "plugin.unloaded", "插件已卸载：{}", "プラグインアンロード完了：{}", "Plugin unloaded: {}");
    add_messages(&mut bundle, "plugin.load_failed", "插件加载失败：{}", "プラグイン読み込み失敗：{}", "Plugin load failed: {}");
    add_messages(&mut bundle, "plugin.quota_exceeded", "插件 {} 超过资源配额：{}", "プラグイン {} がリソース枠超過：{}", "Plugin {} exceeded resource quota: {}");
    add_messages(&mut bundle, "plugin.permission_denied", "插件 {} 无权访问：{}", "プラグイン {} がアクセス拒否：{}", "Plugin {} permission denied: {}");
    add_messages(&mut bundle, "plugin.hot_reload", "插件热重载：{}", "プラグインホットリロード：{}", "Plugin hot reload: {}");

    // ========== Note Messages (REQ-043) ==========
    add_messages(&mut bundle, "note.created", "笔记已创建", "メモ作成済み", "Note created");
    add_messages(&mut bundle, "note.updated", "笔记已更新", "メモ更新済み", "Note updated");
    add_messages(&mut bundle, "note.deleted", "笔记已删除", "メモ削除済み", "Note deleted");
    add_messages(&mut bundle, "note.title", "标题", "タイトル", "Title");
    add_messages(&mut bundle, "note.content", "内容", "内容", "Content");
    add_messages(&mut bundle, "note.empty", "（无内容）", "（内容なし）", "(empty)");

    // ========== Audit Messages (REQ-044) ==========
    add_messages(&mut bundle, "audit.event_logged", "审计事件已记录", "監査イベント記録済み", "Audit event logged");
    add_messages(&mut bundle, "audit.chain_valid", "审计链校验通过", "監査チェーン検証合格", "Audit chain verification passed");
    add_messages(&mut bundle, "audit.chain_invalid", "审计链校验失败", "監査チェーン検証不合格", "Audit chain verification failed");
    add_messages(&mut bundle, "audit.tamper_detected", "检测到审计记录被篡改", "監査記録の改ざんを検出", "Audit record tampering detected");

    // ========== Inline Editing (REQ-042) ==========
    add_messages(&mut bundle, "inline.edit", "编辑", "編集", "Edit");
    add_messages(&mut bundle, "inline.save", "保存", "保存", "Save");
    add_messages(&mut bundle, "inline.cancel", "取消", "キャンセル", "Cancel");
    add_messages(&mut bundle, "inline.annotate", "批注", "批注", "Annotate");
    add_messages(&mut bundle, "inline.link_task", "关联任务", "タスク連携", "Link Task");
    add_messages(&mut bundle, "inline.diff", "差异", "差分", "Diff");
    add_messages(&mut bundle, "inline.reason_placeholder", "修改原因（关联任务/批注）...", "変更理由（タスク/批注連携）...", "Change reason (link task/annotation)...");
    add_messages(&mut bundle, "inline.section_edited", "段落已修改", "段落編集済み", "Section edited");
    add_messages(&mut bundle, "inline.version_created", "已创建版本 v{}", "バージョン v{} 作成", "Version v{} created");

    bundle
}

/// Helper to add a message in all three languages.
fn add_messages(bundle: &mut MessageBundle, key: &str, zh: &str, ja: &str, en: &str) {
    bundle.set(Language::ZhCn, key, Translation::new(zh));
    bundle.set(Language::Ja, key, Translation::new(ja));
    bundle.set(Language::En, key, Translation::new(en));
}

/// Helper to add a message with plural forms.
fn add_plural_messages(bundle: &mut MessageBundle, key: &str, zh: (&str, &str), ja: (&str, &str), en: (&str, &str)) {
    bundle.set(Language::ZhCn, key, Translation::with_plural(zh.0, zh.1));
    bundle.set(Language::Ja, key, Translation::with_plural(ja.0, ja.1));
    bundle.set(Language::En, key, Translation::with_plural(en.0, en.1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ut_i18n_01_language_codes() {
        assert_eq!(Language::ZhCn.code(), "zh-CN");
        assert_eq!(Language::Ja.code(), "ja");
        assert_eq!(Language::En.code(), "en");
    }

    #[test]
    fn ut_i18n_02_language_parse() {
        assert_eq!(Language::parse("zh-CN"), Some(Language::ZhCn));
        assert_eq!(Language::parse("zh"), Some(Language::ZhCn));
        assert_eq!(Language::parse("ja"), Some(Language::Ja));
        assert_eq!(Language::parse("en"), Some(Language::En));
        assert_eq!(Language::parse("EN-US"), Some(Language::En));
        assert_eq!(Language::parse("fr"), None);
    }

    #[test]
    fn ut_i18n_03_translation_plural() {
        let t = Translation::with_plural("one item", "{} items");
        assert_eq!(t.format(0), "{} items");
        assert_eq!(t.format(1), "one item");
        assert_eq!(t.format(2), "{} items");

        let t2 = Translation::with_zero("no items", "{} items", "zero items");
        assert_eq!(t2.format(0), "zero items");
        assert_eq!(t2.format(1), "no items");
        assert_eq!(t2.format(2), "{} items");
    }

    #[test]
    fn ut_i18n_04_catalog_operations() {
        let mut cat = Catalog::new();
        cat.insert("hello", Translation::new("world"));
        assert_eq!(cat.get("hello").unwrap().one, "world");
        assert_eq!(cat.get_formatted("hello", 1), Some("world".into()));
        assert!(cat.get("missing").is_none());
    }

    #[test]
    fn ut_i18n_05_bundle_operations() {
        let mut bundle = MessageBundle::new();
        bundle.set(Language::ZhCn, "test.key", Translation::new("中文"));
        bundle.set(Language::En, "test.key", Translation::new("English"));

        assert_eq!(bundle.get(Language::ZhCn, "test.key").unwrap().one, "中文");
        assert_eq!(bundle.get(Language::En, "test.key").unwrap().one, "English");
        assert!(bundle.get(Language::Ja, "test.key").is_none());
    }

    #[test]
    fn ut_i18n_06_global_instance() {
        let i18n = global();
        // Should have all three languages
        let langs = i18n.available_languages();
        assert_eq!(langs.len(), 3);
        assert!(langs.contains(&Language::ZhCn));
        assert!(langs.contains(&Language::Ja));
        assert!(langs.contains(&Language::En));
    }

    #[test]
    fn ut_i18n_07_translation_lookup() {
        let i18n = I18n::with_bundle(builtin_bundle());

        i18n.set_language(Language::ZhCn);
        assert_eq!(i18n.t("app.title"), "LADON");
        assert_eq!(i18n.t("app.no_workspace"), "请先打开或初始化一个工作区。");
        assert_eq!(i18n.t("nav.file_browse"), "文件浏览");

        i18n.set_language(Language::Ja);
        assert_eq!(i18n.t("app.no_workspace"), "ワークスペースを開くか初期化してください。");
        assert_eq!(i18n.t("nav.file_browse"), "ファイルブラウズ");

        i18n.set_language(Language::En);
        assert_eq!(i18n.t("app.no_workspace"), "Please open or initialize a workspace first.");
        assert_eq!(i18n.t("nav.file_browse"), "File Browse");
    }

    #[test]
    fn ut_i18n_08_fallback() {
        let mut bundle = MessageBundle::new();
        bundle.set(Language::En, "only.en", Translation::new("English only"));

        let i18n = I18n::with_bundle(bundle);
        i18n.set_language(Language::ZhCn);
        // Should fall back to English
        assert_eq!(i18n.t("only.en"), "English only");
        // Missing key returns key itself
        assert_eq!(i18n.t("missing.key"), "missing.key");
    }

    #[test]
    fn ut_i18n_09_params() {
        let i18n = I18n::with_bundle(builtin_bundle());
        i18n.set_language(Language::ZhCn);

        let mut params = HashMap::new();
        params.insert("version", "5");
        // Note: our builtin doesn't have param templates, but the function works
        let result = i18n.t_params("app.title", &params);
        assert_eq!(result, "LADON");
    }

    #[test]
    fn ut_i18n_10_env_detection() {
        // Test that detect_language respects LADON_LANG
        std::env::set_var("LADON_LANG", "ja");
        assert_eq!(detect_language(), Language::Ja);
        std::env::remove_var("LADON_LANG");

        std::env::set_var("LADON_LANG", "en");
        assert_eq!(detect_language(), Language::En);
        std::env::remove_var("LADON_LANG");

        // Default
        assert_eq!(detect_language(), Language::ZhCn);
    }
}