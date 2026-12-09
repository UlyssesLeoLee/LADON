pub mod config;
pub mod embedding;
pub mod chunker;
pub mod index;
pub mod search;
pub mod reranker;
pub mod watcher;
pub mod a2a;
pub mod tools;

pub use self::config::FileDiscoveryConfig;
pub use self::embedding::create_embedding_provider;
pub use self::index::Indexer;
pub use self::search::HybridRanker;
pub use self::reranker::create_reranker;
pub use self::watcher::FileWatcher;
pub use self::a2a::A2AGateway;
pub use self::tools::{ReindexResult, ReindexMode};

use crate::mcp_file_discovery::reranker::Reranker;
use anyhow::Result;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct FileDiscoveryEngine {
    pub config: FileDiscoveryConfig,
    pub indexer: Arc<Mutex<Indexer>>,
    pub ranker: Arc<HybridRanker>,
    pub reranker: Option<Box<dyn crate::mcp_file_discovery::reranker::Reranker>>,
    pub watcher: Option<FileWatcher>,
    pub a2a_gateway: Option<A2AGateway>,
}

impl FileDiscoveryEngine {
    pub async fn new(config: FileDiscoveryConfig) -> Result<Self> {
        let embedding_provider = create_embedding_provider(&config.embedding)?;
        let reranker = create_reranker(&config.reranker)?;

        let indexer = Arc::new(Mutex::new(Indexer::new(
            config.vector_index.clone(),
            config.lexical_index.clone(),
            config.index_path.clone(),
            config.chunker.clone(),
            embedding_provider.clone(),
        )?));

        // Share the vector and lexical indexes from the indexer
        let vector_index = Arc::new((*indexer.blocking_lock()).vector_index.clone());
        let lexical_index = Arc::new((*indexer.blocking_lock()).lexical_index.clone());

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
            reranker: Some(reranker),
            watcher: None,
            a2a_gateway: None,
        })
    }

    pub async fn start_watcher(&mut self) -> Result<()> {
        let (mut watcher, mut rx) = FileWatcher::new(self.config.watcher.clone())?;
        watcher.watch(&self.config.workspace_root)?;

        let indexer = self.indexer.clone();
        let ranker = self.ranker.clone();

        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    crate::mcp_file_discovery::watcher::FileEvent::Created(path) | crate::mcp_file_discovery::watcher::FileEvent::Modified(path) => {
                        if !watcher.should_ignore(&path) {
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
                        if !watcher.should_ignore(&to) {
                            if let Ok(content) = tokio::fs::read_to_string(&to).await {
                                let to_id = to.to_string_lossy().to_string();
                                let _ = indexer.lock().await.index_file(&to, &content, &to_id).await;
                            }
                        }
                    }
                }
            }
        });

        // Watcher is moved into the closure above, which keeps it alive
        // No need to store it in self
        Ok(())
    }

    pub async fn start_a2a(&mut self) -> Result<()> {
        let mut gateway = A2AGateway::new(self.config.a2a.clone(), self.ranker.clone())?;
        gateway.start().await?;
        self.a2a_gateway = Some(gateway);
        Ok(())
    }

    pub async fn save(&self) -> Result<()> {
        self.indexer.lock().await.save()
    }

    pub async fn reindex_full(&mut self) -> Result<ReindexResult> {
        let start = std::time::Instant::now();
        let files = crate::mcp_file_discovery::watcher::scan_workspace(&self.config.workspace_root, &self.config.watcher).await?;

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

    pub async fn reindex_incremental(&mut self, paths: Vec<PathBuf>) -> Result<ReindexResult> {
        let start = std::time::Instant::now();

        let mut updated_files = 0;
        let mut total_chunks = 0;
        let mut errors = Vec::new();

        for file in paths {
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
    use tempfile::tempdir;

    #[test]
    fn test_file_discovery_config_default() {
        let config = FileDiscoveryConfig::default();
        assert_eq!(config.embedding.dimension, 384);
        assert_eq!(config.search.default_alpha, 0.7);
    }
}
