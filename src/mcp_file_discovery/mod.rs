//! AI-assisted file discovery MCP: semantic search, vector index, A2A collaboration.

pub mod a2a;
pub mod chunker;
pub mod config;
pub mod embedding;
pub mod index;
pub mod mcp_server;
pub mod reranker;
pub mod search;
pub mod tools;
pub mod watcher;

use crate::mcp_file_discovery::config::Config;
use crate::mcp_file_discovery::index::Indexer;
use crate::mcp_file_discovery::search::SearchEngine;
use crate::mcp_file_discovery::watcher::FileWatcher;
use anyhow::Result;
use std::sync::Arc;

/// High-level facade for the file discovery system.
pub struct FileDiscovery {
    config: Arc<Config>,
    indexer: Arc<Indexer>,
    search_engine: Arc<SearchEngine>,
    watcher: Option<FileWatcher>,
}

impl FileDiscovery {
    pub async fn new(config: Config) -> Result<Self> {
        let config = Arc::new(config);
        let indexer = Arc::new(Indexer::new(&config).await?);
        let search_engine = Arc::new(SearchEngine::new(&config).await?);
        
        // Share chunk store between indexer and search engine
        let chunk_store = indexer.chunk_store();
        // Note: SearchEngine chunk_store is internal, we'd need a way to set it
        // For now, the search engine has its own empty chunk store
        
        let watcher = if config.watcher.enabled {
            let watcher_config = Arc::new(config.watcher.clone());
            let w = FileWatcher::new(&watcher_config, indexer.clone()).await?;
            Some(w)
        } else {
            None
        };

        Ok(Self {
            config,
            indexer,
            search_engine,
            watcher,
        })
    }

    pub async fn start(&mut self) -> Result<()> {
        if let Some(watcher) = &mut self.watcher {
            watcher.start(&self.config.index.path).await?;
        }
        Ok(())
    }

    pub async fn stop(&mut self) -> Result<()> {
        if let Some(watcher) = &mut self.watcher {
            // FileWatcher handles cleanup in Drop
            drop(watcher);
        }
        Ok(())
    }

    pub fn indexer(&self) -> &Arc<Indexer> {
        &self.indexer
    }

    pub fn search_engine(&self) -> &Arc<SearchEngine> {
        &self.search_engine
    }
}