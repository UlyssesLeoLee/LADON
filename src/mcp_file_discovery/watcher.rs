use super::config::WatcherConfig;
use anyhow::Result;
use ignore::WalkBuilder;
use notify::{Config as NotifyConfig, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub enum FileEvent {
    Created(PathBuf),
    Modified(PathBuf),
    Deleted(PathBuf),
    Renamed(PathBuf, PathBuf),
}

pub struct FileWatcher {
    watcher: RecommendedWatcher,
    config: WatcherConfig,
    ignored_patterns: Vec<glob::Pattern>,
    /// Watched root; patterns are matched against paths relative to it.
    root: Option<PathBuf>,
}

/// True when `path` matches a configured pattern or is a hidden entry that is not watched.
/// Patterns such as `target/**` are root-relative, so `path` is made relative to `root`
/// first when it lies under it.
pub(crate) fn is_ignored(path: &Path, root: Option<&Path>, patterns: &[glob::Pattern], watch_hidden: bool) -> bool {
    let relative = root.and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path);
    let relative_str = relative.to_string_lossy();
    if patterns.iter().any(|p| p.matches(&relative_str)) {
        return true;
    }
    // Hidden check covers every component, so files inside a hidden directory are skipped too.
    !watch_hidden
        && relative
            .components()
            .any(|c| c.as_os_str().to_str().is_some_and(|n| n.starts_with('.') && n != "." && n != ".."))
}

impl FileWatcher {
    pub fn new(config: WatcherConfig) -> Result<(Self, mpsc::UnboundedReceiver<FileEvent>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        
        let ignored_patterns: Vec<glob::Pattern> = config
            .ignored_patterns
            .iter()
            .filter_map(|p| glob::Pattern::new(p).ok())
            .collect();

        let watcher = RecommendedWatcher::new(
            {
                let tx = tx.clone();
                move |res: Result<Event, notify::Error>| {
                    if let Ok(event) = res {
                        let _ = tx.send(FileEvent::from_notify_event(event));
                    }
                }
            },
            NotifyConfig::default().with_poll_interval(Duration::from_millis(100)),
        )?;

        Ok((
            Self {
                watcher,
                config,
                ignored_patterns,
                root: None,
            },
            rx,
        ))
    }

    pub fn watch(&mut self, path: &Path) -> Result<()> {
        self.watcher.watch(path, RecursiveMode::Recursive)?;
        self.root = Some(path.to_path_buf());
        Ok(())
    }

    pub fn unwatch(&mut self, path: &Path) -> Result<()> {
        self.watcher.unwatch(path)?;
        Ok(())
    }

    pub fn should_ignore(&self, path: &Path) -> bool {
        is_ignored(path, self.root.as_deref(), &self.ignored_patterns, self.config.watch_hidden)
    }

    pub async fn run_debounced<F, Fut>(&self, mut handler: F) -> Result<()>
    where
        F: FnMut(Vec<FileEvent>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<()>> + Send,
    {
        // Pre-existing gap: nothing feeds this channel, so the handler never sees events.
        let (_tx, mut rx) = mpsc::unbounded_channel::<FileEvent>();
        let config = self.config.clone();
        let ignored_patterns = self.ignored_patterns.clone();
        let watch_hidden = self.config.watch_hidden;
        let root = self.root.clone();

        tokio::spawn(async move {
            let mut buffer = Vec::new();
            let mut last_flush = tokio::time::Instant::now();
            let debounce = Duration::from_millis(config.debounce_ms);

            while let Some(event) = rx.recv().await {
                let path = match &event {
                    FileEvent::Created(p) | FileEvent::Modified(p) | FileEvent::Deleted(p) => p,
                    FileEvent::Renamed(_, p) => p,
                };

                if !is_ignored(path, root.as_deref(), &ignored_patterns, watch_hidden) {
                    buffer.push(event);
                }

                if last_flush.elapsed() >= debounce {
                    if !buffer.is_empty() {
                        let events = std::mem::take(&mut buffer);
                        if let Err(e) = handler(events).await {
                            log::error!("Handler error: {}", e);
                        }
                    }
                    last_flush = tokio::time::Instant::now();
                }
            }

            if !buffer.is_empty() {
                let _ = handler(buffer).await;
            }
        });

        Ok(())
    }
}

impl FileEvent {
    fn from_notify_event(event: Event) -> Self {
        match event.kind {
            EventKind::Create(_) => {
                if let Some(path) = event.paths.first() {
                    FileEvent::Created(path.clone())
                } else {
                    FileEvent::Created(PathBuf::new())
                }
            }
            EventKind::Modify(_) => {
                if let Some(path) = event.paths.first() {
                    FileEvent::Modified(path.clone())
                } else {
                    FileEvent::Modified(PathBuf::new())
                }
            }
            EventKind::Remove(_) => {
                if let Some(path) = event.paths.first() {
                    FileEvent::Deleted(path.clone())
                } else {
                    FileEvent::Deleted(PathBuf::new())
                }
            }
            EventKind::Other => {
                if event.paths.len() == 2 {
                    FileEvent::Renamed(event.paths[0].clone(), event.paths[1].clone())
                } else if let Some(path) = event.paths.first() {
                    FileEvent::Modified(path.clone())
                } else {
                    FileEvent::Modified(PathBuf::new())
                }
            }
            _ => FileEvent::Modified(PathBuf::new()),
        }
    }
}

pub async fn scan_workspace(root: &Path, config: &WatcherConfig) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let ignored_patterns: Vec<_> = config
        .ignored_patterns
        .iter()
        .filter_map(|p| glob::Pattern::new(p).ok())
        .collect();

    for entry in WalkBuilder::new(root)
        .follow_links(false)
        .hidden(!config.watch_hidden)
        .build()
    {
        let entry = entry?;
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }

        let path = entry.path();
        if !is_ignored(path, Some(root), &ignored_patterns, config.watch_hidden) {
            files.push(path.to_path_buf());
        }
    }

    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use std::fs;

    #[test]
    fn test_watcher_config_default() {
        let config = WatcherConfig::default();
        assert_eq!(config.debounce_ms, 500);
        assert!(!config.watch_hidden);
        assert!(config.ignored_patterns.contains(&".git/**".to_string()));
    }

    #[tokio::test]
    async fn test_scan_workspace() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        
        fs::write(root.join("test.rs"), "fn main() {}").unwrap();
        fs::write(root.join("test.txt"), "hello").unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git").join("config"), "").unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target").join("debug"), "").unwrap();

        let config = WatcherConfig::default();
        let files = scan_workspace(root, &config).await.unwrap();
        
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|p| p.ends_with("test.rs")));
        assert!(files.iter().any(|p| p.ends_with("test.txt")));
    }

    #[test]
    fn is_ignored_matches_root_relative_patterns() {
        let patterns: Vec<glob::Pattern> = WatcherConfig::default()
            .ignored_patterns
            .iter()
            .map(|p| glob::Pattern::new(p).unwrap())
            .collect();
        let root = Path::new("/ws");
        assert!(is_ignored(Path::new("/ws/target/debug/x"), Some(root), &patterns, false));
        assert!(is_ignored(Path::new("/ws/.git/config"), Some(root), &patterns, false));
        assert!(is_ignored(Path::new("/ws/sub/.hidden/a.rs"), Some(root), &patterns, false));
        assert!(!is_ignored(Path::new("/ws/src/main.rs"), Some(root), &patterns, false));
    }
}