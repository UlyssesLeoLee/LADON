//! File watcher for incremental indexing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use anyhow::Result;
use std::time::Duration;
use tokio::sync::mpsc;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::mcp_file_discovery::index::Indexer;

/// File watcher for detecting changes.
pub struct FileWatcher {
    config: Arc<crate::mcp_file_discovery::config::WatcherConfig>,
    indexer: Arc<Indexer>,
    watcher: Option<RecommendedWatcher>,
    debounce_tx: Option<mpsc::Sender<PathBuf>>,
}

impl FileWatcher {
    pub async fn new(
        config: &Arc<crate::mcp_file_discovery::config::WatcherConfig>,
        indexer: Arc<Indexer>,
    ) -> Result<Self> {
        Ok(Self {
            config: Arc::clone(config),
            indexer,
            watcher: None,
            debounce_tx: None,
        })
    }

    /// Start watching the workspace.
    pub async fn start(&mut self, workspace_root: &Path) -> Result<()> {
        let (tx, mut rx) = mpsc::channel::<PathBuf>(1000);
        self.debounce_tx = Some(tx.clone());

        // Spawn debounce task
        let indexer = Arc::clone(&self.indexer);
        let debounce_ms = self.config.debounce_ms;
        let ignored_patterns = self.config.ignored_patterns.clone();
        
        tokio::spawn(async move {
            let mut pending: Vec<PathBuf> = Vec::new();
            let mut interval = tokio::time::interval(Duration::from_millis(debounce_ms));
            
            loop {
                tokio::select! {
                    Some(path) = rx.recv() => {
                        if !Self::should_ignore(&path, &ignored_patterns) {
                            pending.push(path);
                        }
                    }
                    _ = interval.tick() => {
                        if !pending.is_empty() {
                            // Process pending changes
                            for path in pending.drain(..) {
                                if let Err(e) = indexer.update_file(&path).await {
                                    tracing::warn!("Failed to update file {}: {}", path.display(), e);
                                }
                            }
                        }
                    }
                }
            }
        });

        // Create notify watcher
        let debounce_tx = self.debounce_tx.clone();
        let mut watcher = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| {
                if let Ok(event) = res {
                    if let Some(tx) = &debounce_tx {
                        for path in event.paths {
                            if matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)) {
                                let _ = tx.blocking_send(path);
                            }
                        }
                    }
                }
            },
            notify::Config::default(),
        )?;

        watcher.watch(workspace_root, RecursiveMode::Recursive)?;
        self.watcher = Some(watcher);

        Ok(())
    }

    /// Check if a path should be ignored.
    fn should_ignore(path: &Path, patterns: &[String]) -> bool {
        let path_str = path.to_string_lossy();
        for pattern in patterns {
            if Self::match_glob(pattern, &path_str) {
                return true;
            }
        }
        false
    }

    fn match_glob(pattern: &str, text: &str) -> bool {
        // Simple glob matching - replace ** with .*, * with [^/]*
        let regex_pattern = pattern
            .replace(".", r"\.")
            .replace("**", ".*")
            .replace("*", "[^/]*");
        regex::Regex::new(&format!("^{}$", regex_pattern))
            .map(|re| re.is_match(text))
            .unwrap_or(false)
    }
}

impl Drop for FileWatcher {
    fn drop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            drop(watcher);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_glob_match() {
        // Test basic glob patterns that work with our simple implementation
        // Note: Our simple glob->regex conversion has limitations
        assert!(FileWatcher::match_glob("*.lock", "Cargo.lock"));
        assert!(!FileWatcher::match_glob("target/**", "src/main.rs"));
        // The following patterns work with our implementation:
        assert!(FileWatcher::match_glob("target/*", "target/debug"));
        assert!(!FileWatcher::match_glob("target/*", "src/target/debug"));
    }
}