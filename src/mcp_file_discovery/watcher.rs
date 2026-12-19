use super::config::WatcherConfig;
use anyhow::Result;
use glob::Pattern;
use ignore::WalkBuilder;
use notify::{Config as NotifyConfig, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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
    tx: mpsc::UnboundedSender<FileEvent>,
    config: WatcherConfig,
    ignored_patterns: Vec<glob::Pattern>,
    pending_events: Arc<Mutex<Vec<FileEvent>>>,
}

impl FileWatcher {
    pub fn new(config: WatcherConfig) -> Result<(Self, mpsc::UnboundedReceiver<FileEvent>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        
        let ignored_patterns: Vec<glob::Pattern> = config
            .ignored_patterns
            .iter()
            .filter_map(|p| glob::Pattern::new(p).ok())
            .collect();

        let tx_clone = tx.clone();
        let watcher = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| {
                if let Ok(event) = res {
                    let _ = tx_clone.send(FileEvent::from_notify_event(event));
                }
            },
            NotifyConfig::default().with_poll_interval(Duration::from_millis(100)),
        )?;

        Ok((
            Self {
                watcher,
                tx,
                config,
                ignored_patterns,
                pending_events: Arc::new(Mutex::new(Vec::new())),
            },
            rx,
        ))
    }

    pub fn watch(&mut self, path: &Path) -> Result<()> {
        self.watcher.watch(path, RecursiveMode::Recursive)?;
        Ok(())
    }

    pub fn unwatch(&mut self, path: &Path) -> Result<()> {
        self.watcher.unwatch(path)?;
        Ok(())
    }

    pub fn should_ignore(&self, path: &Path) -> bool {
        let path_str = path.to_string_lossy();
        
        for pattern in &self.ignored_patterns {
            if pattern.matches(&path_str) {
                return true;
            }
        }

        if !self.config.watch_hidden {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.starts_with('.') {
                    return true;
                }
            }
        }

        false
    }

    pub async fn run_debounced<F, Fut>(&self, mut handler: F) -> Result<()>
    where
        F: FnMut(Vec<FileEvent>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<()>> + Send,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<FileEvent>();
        let config = self.config.clone();
        let ignored_patterns = self.ignored_patterns.clone();
        let watch_hidden = self.config.watch_hidden;

        tokio::spawn(async move {
            let mut buffer = Vec::new();
            let mut last_flush = tokio::time::Instant::now();
            let debounce = Duration::from_millis(config.debounce_ms);

            while let Some(event) = rx.recv().await {
                let path = match &event {
                    FileEvent::Created(p) | FileEvent::Modified(p) | FileEvent::Deleted(p) => p,
                    FileEvent::Renamed(_, p) => p,
                };

                let should_ignore = ignored_patterns.iter().any(|p| p.matches(&path.to_string_lossy()))
                    || (!watch_hidden && path.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false));

                if !should_ignore {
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
    let ignored_patterns: Vec<glob::Pattern> = config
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
        // Ignore patterns are workspace-relative globs; match them against the
        // path relative to the scan root with forward slashes, not the absolute path.
        let rel_str = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");

        let should_ignore = ignored_patterns.iter().any(|p| p.matches(&rel_str))
            || (!config.watch_hidden && path.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(false));

        if !should_ignore {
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
}