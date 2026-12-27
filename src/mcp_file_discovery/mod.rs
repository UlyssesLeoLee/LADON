pub mod config;
pub mod embedding;
pub mod chunker;
pub mod index;
pub mod search;
pub mod reranker;
pub mod watcher;
pub mod a2a;
pub mod tools;

pub use self::config::{FileDiscoveryConfig, DistanceMetric};
pub use self::embedding::create_embedding_provider;
pub use self::index::Indexer;
pub use self::search::{HybridRanker, SearchResult};
pub use self::reranker::create_reranker;
pub use self::watcher::FileWatcher;
pub use self::a2a::A2AGateway;
pub use self::tools::{ReindexResult, ReindexMode};

use crate::mcp_file_discovery::reranker::Reranker;
use crate::policy::LadonPolicy;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Cheap to clone: every heavy member is shared behind an `Arc`.
#[derive(Clone)]
pub struct FileDiscoveryEngine {
    pub config: FileDiscoveryConfig,
    pub indexer: Arc<Mutex<Indexer>>,
    pub ranker: Arc<HybridRanker>,
    pub reranker: Option<Arc<dyn Reranker>>,
    pub watcher: Option<Arc<FileWatcher>>,
    pub a2a_gateway: Option<Arc<A2AGateway>>,
}

/// Paths the indexer may read: the canonical workspace root, its `.LADONignore` policy and
/// the watcher's ignore patterns. Every client- or event-supplied path goes through
/// [`IndexScope::admit`] before it is read.
pub(crate) struct IndexScope {
    root: PathBuf,
    root_canonical: PathBuf,
    policy: LadonPolicy,
    patterns: Vec<glob::Pattern>,
    watch_hidden: bool,
}

impl IndexScope {
    pub(crate) fn load(config: &FileDiscoveryConfig) -> Result<Self> {
        let root = config.workspace_root.clone();
        let root_canonical = root.canonicalize().context("workspace not found")?;
        // Fail closed like the engine: a workspace without its root `.LADONignore` must not be
        // read as having no rules, since indexed text may go to a remote embedding provider.
        LadonPolicy::check_root(&root_canonical)?;
        let policy = LadonPolicy::load(&root_canonical)?;
        let patterns = config
            .watcher
            .ignored_patterns
            .iter()
            .filter_map(|p| glob::Pattern::new(p).ok())
            .collect();
        Ok(Self { root, root_canonical, policy, patterns, watch_hidden: config.watcher.watch_hidden })
    }

    /// Path of `path` relative to the workspace root, without touching the file system beyond
    /// a canonicalize fallback; `None` when it is not under the root.
    fn relative(&self, path: &Path) -> Option<PathBuf> {
        if let Ok(rel) = path.strip_prefix(&self.root) {
            return Some(rel.to_path_buf());
        }
        if let Ok(rel) = path.strip_prefix(&self.root_canonical) {
            return Some(rel.to_path_buf());
        }
        let canonical = path.canonicalize().ok()?;
        canonical.strip_prefix(&self.root_canonical).ok().map(Path::to_path_buf)
    }

    /// True when a path that may no longer exist (a watcher event) is outside the index
    /// scope. Fails closed: anything that cannot be placed under the root is excluded.
    pub(crate) fn excludes(&self, path: &Path) -> bool {
        let Some(rel) = self.relative(path) else { return true };
        if watcher::is_ignored(&rel, None, &self.patterns, self.watch_hidden) {
            return true;
        }
        self.policy.excluded(&rel).unwrap_or(true)
    }

    /// Validates a path to read: relative paths are taken from the workspace root; the file
    /// must be a regular non-symlink file whose canonical path stays under the root and that
    /// is not in `.ladon`/`.git`, not excluded by `.LADONignore` and not matched by the
    /// watcher's ignore patterns. Returns the path in the same form as a workspace scan
    /// (`root.join(relative)`), so file ids match those of a full reindex.
    pub(crate) fn admit(&self, path: &Path) -> Result<PathBuf> {
        if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            anyhow::bail!("path must not contain '..'");
        }
        let joined = if path.is_absolute() { path.to_path_buf() } else { self.root_canonical.join(path) };
        let canonical = crate::archive::assert_under_workspace(&self.root_canonical, &joined)?;
        let rel = canonical
            .strip_prefix(&self.root_canonical)
            .map_err(|_| anyhow::anyhow!("path escapes the workspace"))?
            .to_path_buf();
        if self.policy.excluded(&rel)? {
            anyhow::bail!("path is excluded by the workspace policy");
        }
        if watcher::is_ignored(&rel, None, &self.patterns, self.watch_hidden) {
            anyhow::bail!("path is excluded by the watcher ignore patterns");
        }
        Ok(self.root.join(rel))
    }
}

impl FileDiscoveryEngine {
    pub fn new(config: FileDiscoveryConfig) -> Result<Self> {
        let embedding_provider = create_embedding_provider(&config.embedding)?;
        // The reranker is optional: without its model the engine still searches, and
        // `file_discovery_rerank` reports that no reranker is configured.
        let reranker = match create_reranker(&config.reranker) {
            Ok(reranker) => Some(reranker),
            Err(e) => {
                log::warn!("file discovery reranker unavailable: {}", e);
                None
            }
        };

        let indexer = Indexer::new(
            config.vector_index.clone(),
            config.lexical_index.clone(),
            config.index_path.clone(),
            config.chunker.clone(),
            embedding_provider.clone(),
        )?;

        let vector_index = indexer.vector_index.clone();
        let lexical_index = indexer.lexical_index.clone();

        let indexer = Arc::new(Mutex::new(indexer));

        // One provider shared by indexing and querying: the model is loaded once.
        let ranker = Arc::new(HybridRanker::new(
            vector_index,
            lexical_index,
            config.search.clone(),
            embedding_provider,
        ));

        Ok(Self {
            config,
            indexer,
            ranker,
            reranker,
            watcher: None,
            a2a_gateway: None,
        })
    }

    pub async fn start_watcher(&mut self) -> Result<()> {
        // `.LADONignore` is honoured as well as the watcher patterns; the policy is read
        // when the watcher starts.
        let scope = IndexScope::load(&self.config)?;
        let (mut watcher, mut rx) = FileWatcher::new(self.config.watcher.clone())?;
        watcher.watch(&self.config.workspace_root)?;

        let indexer = self.indexer.clone();
        let watcher = Arc::new(watcher);

        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    crate::mcp_file_discovery::watcher::FileEvent::Created(path) | crate::mcp_file_discovery::watcher::FileEvent::Modified(path) => {
                        if let Ok(path) = scope.admit(&path) {
                            if let Ok(content) = tokio::fs::read_to_string(&path).await {
                                let file_id = path.to_string_lossy().to_string();
                                let _ = indexer.lock().await.index_file(&path, &content, &file_id).await;
                            }
                        }
                    }
                    crate::mcp_file_discovery::watcher::FileEvent::Deleted(path) => {
                        let file_id = path.to_string_lossy().to_string();
                        let _ = indexer.lock().await.remove_file(&file_id).await;
                    }
                    crate::mcp_file_discovery::watcher::FileEvent::Renamed(from, to) => {
                        let from_id = from.to_string_lossy().to_string();
                        let _ = indexer.lock().await.remove_file(&from_id).await;
                        if let Ok(to) = scope.admit(&to) {
                            if let Ok(content) = tokio::fs::read_to_string(&to).await {
                                let to_id = to.to_string_lossy().to_string();
                                let _ = indexer.lock().await.index_file(&to, &content, &to_id).await;
                            }
                        }
                    }
                }
            }
        });

        self.watcher = Some(watcher);
        Ok(())
    }

    pub async fn start_a2a(&mut self) -> Result<()> {
        let mut gateway = A2AGateway::new(self.config.a2a.clone(), self.ranker.clone())?;
        gateway.start().await?;
        self.a2a_gateway = Some(Arc::new(gateway));
        Ok(())
    }

    pub async fn save(&self) -> Result<()> {
        self.indexer.lock().await.save()
    }

    pub async fn reindex_full(&self) -> Result<ReindexResult> {
        let start = std::time::Instant::now();
        let scope = IndexScope::load(&self.config)?;
        let files: Vec<PathBuf> = crate::mcp_file_discovery::watcher::scan_workspace(&self.config.workspace_root, &self.config.watcher)
            .await?
            .into_iter()
            .filter(|file| !scope.excludes(file))
            .collect();

        let mut updated_files = 0;
        let mut total_chunks = 0;
        let mut errors = Vec::new();

        for file in files {
            match tokio::fs::read_to_string(&file).await {
                Ok(content) => {
                    let file_id = file.to_string_lossy().to_string();
                    match self.indexer.lock().await.index_file(&file, &content, &file_id).await {
                        Ok(chunks) => {
                            updated_files += 1;
                            total_chunks += chunks;
                        }
                        Err(e) => errors.push(format!("{}: {}", file.display(), e)),
                    }
                }
                Err(e) => errors.push(format!("{}: {}", file.display(), e)),
            }
        }

        self.save().await?;

        Ok(ReindexResult {
            updated_files,
            total_chunks,
            errors,
            duration_ms: start.elapsed().as_millis() as u64,
            mode: ReindexMode::Full,
        })
    }

    /// Reindexes the given paths. Each path must pass [`IndexScope::admit`]; a refused path
    /// is reported in `errors` and never read.
    pub async fn reindex_incremental(&self, paths: Vec<PathBuf>) -> Result<ReindexResult> {
        let start = std::time::Instant::now();
        let scope = IndexScope::load(&self.config)?;

        let mut updated_files = 0;
        let mut total_chunks = 0;
        let mut errors = Vec::new();

        for requested in paths {
            let file = match scope.admit(&requested) {
                Ok(file) => file,
                Err(e) => {
                    errors.push(format!("{}: refused: {}", requested.display(), e));
                    continue;
                }
            };
            match tokio::fs::read_to_string(&file).await {
                Ok(content) => {
                    let file_id = file.to_string_lossy().to_string();
                    match self.indexer.lock().await.index_file(&file, &content, &file_id).await {
                        Ok(chunks) => {
                            updated_files += 1;
                            total_chunks += chunks;
                        }
                        Err(e) => errors.push(format!("{}: {}", file.display(), e)),
                    }
                }
                Err(e) => errors.push(format!("{}: {}", file.display(), e)),
            }
        }

        self.save().await?;

        Ok(ReindexResult {
            updated_files,
            total_chunks,
            errors,
            duration_ms: start.elapsed().as_millis() as u64,
            mode: ReindexMode::Incremental,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn test_file_discovery_config_default() {
        let config = FileDiscoveryConfig::default();
        assert_eq!(config.embedding.dimension, 384);
        assert_eq!(config.search.default_alpha, 0.7);
    }

    fn scope_for(root: &Path) -> IndexScope {
        if !root.join(".LADONignore").exists() {
            fs::write(root.join(".LADONignore"), "").unwrap();
        }
        let config = FileDiscoveryConfig { workspace_root: root.to_path_buf(), ..FileDiscoveryConfig::default() };
        IndexScope::load(&config).unwrap()
    }

    #[test]
    fn scope_load_fails_without_root_rule_file() {
        let ws = tempdir().unwrap();
        let config = FileDiscoveryConfig { workspace_root: ws.path().to_path_buf(), ..FileDiscoveryConfig::default() };
        assert!(IndexScope::load(&config).is_err());
    }

    #[test]
    fn admit_accepts_workspace_files_in_scan_form() {
        let ws = tempdir().unwrap();
        fs::create_dir_all(ws.path().join("src")).unwrap();
        fs::write(ws.path().join("src").join("a.rs"), "fn a() {}").unwrap();
        let scope = scope_for(ws.path());
        let admitted = scope.admit(Path::new("src/a.rs")).unwrap();
        assert_eq!(admitted, ws.path().join("src").join("a.rs"));
        let absolute = ws.path().canonicalize().unwrap().join("src").join("a.rs");
        assert_eq!(scope.admit(&absolute).unwrap(), admitted);
    }

    #[test]
    fn admit_refuses_paths_outside_the_workspace() {
        let ws = tempdir().unwrap();
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "s").unwrap();
        fs::write(ws.path().join("a.txt"), "a").unwrap();
        let scope = scope_for(ws.path());
        assert!(scope.admit(&outside.path().join("secret.txt")).is_err());
        assert!(scope.admit(Path::new("../secret.txt")).is_err());
        assert!(scope.admit(Path::new("missing.txt")).is_err());
        assert!(scope.admit(Path::new(".")).is_err());
    }

    #[test]
    fn admit_refuses_ladon_git_policy_and_pattern_exclusions() {
        let ws = tempdir().unwrap();
        for dir in [".ladon", ".git", "private", "target"] {
            fs::create_dir_all(ws.path().join(dir)).unwrap();
            fs::write(ws.path().join(dir).join("f.txt"), "x").unwrap();
        }
        fs::write(ws.path().join(".LADONignore"), "private/\n").unwrap();
        let scope = scope_for(ws.path());
        assert!(scope.admit(Path::new(".ladon/f.txt")).is_err());
        assert!(scope.admit(Path::new(".git/f.txt")).is_err());
        assert!(scope.admit(Path::new("private/f.txt")).is_err());
        assert!(scope.admit(Path::new("target/f.txt")).is_err());
        assert!(scope.admit(Path::new(".LADONignore")).is_err());
        assert!(scope.excludes(&ws.path().join("private").join("f.txt")));
        assert!(scope.excludes(&ws.path().join(".git").join("f.txt")));
        assert!(!scope.excludes(&ws.path().join("kept.txt")));
    }

    #[cfg(unix)]
    #[test]
    fn admit_refuses_symlink_escapes() {
        let ws = tempdir().unwrap();
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "s").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), ws.path().join("link.txt")).unwrap();
        std::os::unix::fs::symlink(outside.path(), ws.path().join("dir")).unwrap();
        let scope = scope_for(ws.path());
        assert!(scope.admit(Path::new("link.txt")).is_err());
        assert!(scope.admit(Path::new("dir/secret.txt")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn admit_refuses_symlink_escapes() {
        let ws = tempdir().unwrap();
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "s").unwrap();
        // Creating symlinks needs Developer Mode or elevation on Windows; skip when denied.
        if std::os::windows::fs::symlink_file(outside.path().join("secret.txt"), ws.path().join("link.txt")).is_err() {
            return;
        }
        let scope = scope_for(ws.path());
        assert!(scope.admit(Path::new("link.txt")).is_err());
        if std::os::windows::fs::symlink_dir(outside.path(), ws.path().join("dir")).is_ok() {
            assert!(scope.admit(Path::new("dir/secret.txt")).is_err());
        }
    }
}
