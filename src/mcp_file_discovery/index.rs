//! Vector and lexical index for file discovery.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use anyhow::Result;
use tokio::sync::RwLock;

use crate::mcp_file_discovery::chunker::FileChunk;

/// Search result with scores.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchResult {
    pub file_id: String,
    pub path: String,
    pub score: f32,
    pub semantic_score: f32,
    pub lexical_score: f32,
    pub rerank_score: Option<f32>,
    pub matched_chunks: Vec<MatchedChunk>,
    pub metadata: serde_json::Value,
}

/// A matched chunk within a search result.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MatchedChunk {
    pub chunk_id: String,
    pub text: String,
    pub start_line: u32,
    pub end_line: u32,
    pub score: f32,
}

/// Candidate for reranking.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RerankCandidate {
    pub file_id: String,
    pub path: String,
    pub snippet: String,
}

/// Vector index trait.
#[async_trait::async_trait]
pub trait VectorIndex: Send + Sync {
    async fn add(&self, chunks: &[FileChunk]) -> Result<()>;
    async fn remove(&self, file_id: &str) -> Result<()>;
    async fn search(&self, query_embedding: &[f32], top_k: usize, filter: Option<&IndexFilter>) -> Result<Vec<(String, f32)>>;
    async fn get_chunk(&self, chunk_id: &str) -> Result<Option<FileChunk>>;
    async fn save(&self) -> Result<()>;
    async fn load(&self) -> Result<()>;
}

/// Filter for index search.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct IndexFilter {
    pub path_prefix: Option<String>,
    pub file_types: Option<Vec<String>>,
    pub modified_after: Option<chrono::DateTime<chrono::Utc>>,
    pub modified_before: Option<chrono::DateTime<chrono::Utc>>,
    pub size_range: Option<(u64, u64)>,
}

/// HNSW vector index implementation (stub).
pub struct HnswIndex {
    config: crate::mcp_file_discovery::config::IndexConfig,
    chunks: Arc<RwLock<HashMap<String, FileChunk>>>,
    // TODO: Add actual HNSW index from hnswlib-rs
}

impl HnswIndex {
    pub async fn new(config: &crate::mcp_file_discovery::config::IndexConfig) -> Result<Self> {
        // TODO: Load or create HNSW index
        std::fs::create_dir_all(&config.path)?;
        Ok(Self {
            config: config.clone(),
            chunks: Arc::new(RwLock::new(HashMap::new())),
        })
    }
}

#[async_trait::async_trait]
impl VectorIndex for HnswIndex {
    async fn add(&self, chunks: &[FileChunk]) -> Result<()> {
        let mut map = self.chunks.write().await;
        for chunk in chunks {
            map.insert(chunk.chunk_id.clone(), chunk.clone());
        }
        Ok(())
    }

    async fn remove(&self, file_id: &str) -> Result<()> {
        let mut map = self.chunks.write().await;
        map.retain(|_, chunk| chunk.file_id != file_id);
        Ok(())
    }

    async fn search(&self, _query_embedding: &[f32], top_k: usize, _filter: Option<&IndexFilter>) -> Result<Vec<(String, f32)>> {
        // TODO: Implement actual HNSW search
        let map = self.chunks.read().await;
        let results: Vec<(String, f32)> = map.keys()
            .take(top_k)
            .map(|k| (k.clone(), 1.0))
            .collect();
        Ok(results)
    }

    async fn get_chunk(&self, chunk_id: &str) -> Result<Option<FileChunk>> {
        let map = self.chunks.read().await;
        Ok(map.get(chunk_id).cloned())
    }

    async fn save(&self) -> Result<()> {
        // TODO: Persist HNSW index
        Ok(())
    }

    async fn load(&self) -> Result<()> {
        // TODO: Load HNSW index
        Ok(())
    }
}

/// Lexical (BM25) index.
pub struct LexicalIndex {
    // TODO: Implement BM25 index
    documents: Arc<RwLock<HashMap<String, String>>>, // file_id -> text
}

impl LexicalIndex {
    pub fn new() -> Self {
        Self {
            documents: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

impl LexicalIndex {
    pub async fn add(&self, file_id: &str, text: &str) {
        self.documents.write().await.insert(file_id.to_string(), text.to_string());
    }

    pub async fn remove(&self, file_id: &str) {
        self.documents.write().await.remove(file_id);
    }

    pub async fn search(&self, query: &str, top_k: usize) -> Vec<(String, f32)> {
        // TODO: Implement BM25 search
        let docs = self.documents.read().await;
        docs.keys()
            .take(top_k)
            .map(|k| (k.clone(), 1.0))
            .collect()
    }
}

/// Index status information.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexStatus {
    pub indexed_files: usize,
    pub total_chunks: usize,
    pub index_size_bytes: u64,
    pub last_update: chrono::DateTime<chrono::Utc>,
    pub pending_updates: usize,
    pub embedding_model: String,
    pub index_health: IndexHealth,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexHealth {
    Healthy,
    Degraded,
    Rebuilding,
}

/// Main indexer coordinating vector and lexical indexes.
pub struct Indexer {
    vector_index: Arc<dyn VectorIndex>,
    lexical_index: Arc<LexicalIndex>,
    chunker: Arc<crate::mcp_file_discovery::chunker::Chunker>,
    embedding_provider: Arc<dyn crate::mcp_file_discovery::embedding::EmbeddingProvider>,
    config: Arc<crate::mcp_file_discovery::config::Config>,
    status: Arc<RwLock<IndexStatus>>,
}

impl Indexer {
    pub async fn new(
        config: &Arc<crate::mcp_file_discovery::config::Config>,
        search_engine: &Arc<crate::mcp_file_discovery::search::SearchEngine>,
    ) -> Result<Self> {
        let vector_index = Arc::new(HnswIndex::new(&config.index).await?);
        let lexical_index = Arc::new(LexicalIndex::new());
        let chunker = Arc::new(crate::mcp_file_discovery::chunker::Chunker::new(
            crate::mcp_file_discovery::chunker::ChunkerConfig {
                chunk_size: config.embedding.chunk_size,
                chunk_overlap: config.embedding.chunk_overlap,
            }
        ));
        let embedding_provider = crate::mcp_file_discovery::embedding::create_embedding_provider(&config.embedding)?;
        
        let status = Arc::new(RwLock::new(IndexStatus {
            indexed_files: 0,
            total_chunks: 0,
            index_size_bytes: 0,
            last_update: chrono::Utc::now(),
            pending_updates: 0,
            embedding_model: config.embedding.model.clone(),
            index_health: IndexHealth::Healthy,
        }));

        Ok(Self {
            vector_index,
            lexical_index,
            chunker,
            embedding_provider,
            config: Arc::clone(config),
            status,
        })
    }

    /// Reindex files (full or incremental).
    pub async fn reindex(&self, mode: &str, paths: Vec<String>) -> Result<ReindexResult> {
        let mut updated = 0;
        let mut errors = Vec::new();

        // TODO: Implement actual reindexing logic
        // For now, return dummy result
        Ok(ReindexResult {
            updated_files: updated,
            total_chunks: 0,
            errors,
            duration_ms: 0,
        })
    }

    /// Get index status.
    pub async fn status(&self) -> Result<IndexStatus> {
        Ok(self.status.read().await.clone())
    }

    /// Update a single file in the index.
    pub async fn update_file(&self, path: &Path) -> Result<()> {
        // TODO: Implement actual file update logic
        // For now, just log
        tracing::info!("Updating file in index: {}", path.display());
        Ok(())
    }
}

/// Reindex operation result.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReindexResult {
    pub updated_files: usize,
    pub total_chunks: usize,
    pub errors: Vec<String>,
    pub duration_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_hnsw_index_basic() {
        let config = crate::mcp_file_discovery::config::IndexConfig::default();
        let index = HnswIndex::new(&config).await.unwrap();
        
        let chunk = FileChunk {
            chunk_id: "test#chunk0".to_string(),
            file_id: "test".to_string(),
            content: "test content".to_string(),
            start_line: 1,
            end_line: 1,
            start_byte: 0,
            end_byte: 12,
            metadata: serde_json::json!({}),
        };
        
        index.add(&[chunk]).await.unwrap();
        let results = index.search(&[0.1; 384], 10, None).await.unwrap();
        assert!(!results.is_empty());
    }
}