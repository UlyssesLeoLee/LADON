//! MCP tools for file discovery.

use crate::mcp_file_discovery::config::Config;
use crate::mcp_file_discovery::index::Indexer;
use crate::mcp_file_discovery::search::SearchEngine;
use crate::mcp_file_discovery::index::{SearchResult, IndexFilter};
use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Search mode for the search tool.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Semantic,
    Lexical,
    Hybrid,
}

impl Default for SearchMode {
    fn default() -> Self {
        SearchMode::Hybrid
    }
}

/// Search tool input.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchInput {
    /// The search query text.
    pub query: String,
    /// Search mode: semantic, lexical, or hybrid.
    #[serde(default)]
    pub mode: SearchMode,
    /// Weight for semantic scores in hybrid mode (0.0-1.0).
    #[serde(default = "default_alpha")]
    pub alpha: f32,
    /// Maximum number of results to return.
    #[serde(default = "default_top_k")]
    pub top_k: usize,
    /// Whether to rerank results using cross-encoder.
    #[serde(default)]
    pub rerank: bool,
    /// Whether to include chunk text in results.
    #[serde(default)]
    pub include_chunks: bool,
    /// Optional filters.
    #[serde(default)]
    pub filters: serde_json::Value,
}

/// Search tool output.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchOutput {
    pub results: Vec<SearchResult>,
    pub query_time_ms: u64,
}

/// Reindex tool input.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ReindexInput {
    /// Whether to do a full reindex (true) or incremental (false).
    #[serde(default)]
    pub full: bool,
    /// Specific paths to reindex (for incremental).
    #[serde(default)]
    pub paths: Vec<String>,
}

/// Reindex tool output.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ReindexOutput {
    pub files_indexed: usize,
    pub chunks_indexed: usize,
    pub duration_ms: u64,
    pub status: String,
}

/// Similar files tool input.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SimilarInput {
    /// File ID to find similar files for.
    #[serde(rename = "file_id")]
    pub file_id: Option<String>,
    /// Content to find similar files for (alternative to file_id).
    #[serde(rename = "content")]
    pub content: Option<String>,
    /// Maximum number of results.
    #[serde(default = "default_top_k")]
    pub top_k: usize,
    /// Whether to exclude the source file from results.
    #[serde(default = "default_true")]
    pub exclude_self: bool,
}

/// Similar files tool output.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SimilarOutput {
    pub results: Vec<SearchResult>,
    pub query_time_ms: u64,
}

/// Rerank tool input.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RerankInput {
    /// The query to rerank for.
    pub query: String,
    /// Candidates to rerank.
    pub candidates: Vec<RerankCandidateInput>,
    /// Optional model override.
    pub model: Option<String>,
}

/// Rerank candidate input.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RerankCandidateInput {
    pub file_id: String,
    pub path: String,
    pub snippet: String,
}

/// Rerank tool output.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RerankOutput {
    pub results: Vec<SearchResult>,
    pub query_time_ms: u64,
}

/// Index status tool input (empty for no-arg tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct IndexStatusInput {}

/// Index status tool output.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct IndexStatusOutput {
    pub status: String,
    pub indexed_files: usize,
    pub total_chunks: usize,
    pub index_size_bytes: u64,
    pub last_indexed: Option<String>,
    pub health: String,
    pub pending_updates: usize,
}

/// Search tool handler.
pub struct SearchTool {
    search_engine: Arc<SearchEngine>,
}

impl SearchTool {
    pub fn new(search_engine: Arc<SearchEngine>) -> Self {
        Self { search_engine }
    }

    pub async fn execute(&self, input: SearchInput) -> Result<SearchOutput> {
        let start = std::time::Instant::now();
        
        let results = self.search_engine.search(
            &input.query,
            match input.mode {
                SearchMode::Semantic => "semantic",
                SearchMode::Lexical => "lexical",
                SearchMode::Hybrid => "hybrid",
            },
            input.alpha,
            input.top_k,
            input.rerank,
            input.include_chunks,
            input.filters,
        ).await?;

        Ok(SearchOutput {
            results,
            query_time_ms: start.elapsed().as_millis() as u64,
        })
    }
}

/// Reindex tool handler.
pub struct ReindexTool {
    indexer: Arc<Indexer>,
}

impl ReindexTool {
    pub fn new(indexer: Arc<Indexer>) -> Self {
        Self { indexer }
    }

    pub async fn execute(&self, input: ReindexInput) -> Result<ReindexOutput> {
        let start = std::time::Instant::now();
        
        let result = if input.full {
            self.indexer.reindex("full", vec![]).await?
        } else if !input.paths.is_empty() {
            let mut total_files = 0;
            let mut total_chunks = 0;
            for path_str in &input.paths {
                let path = std::path::Path::new(path_str);
                if path.exists() {
                    let chunks = self.indexer.update_file(path).await?;
                    total_files += 1;
                    total_chunks += chunks;
                }
            }
            crate::mcp_file_discovery::index::ReindexResult {
                updated_files: total_files,
                total_chunks,
                errors: vec![],
                duration_ms: start.elapsed().as_millis() as u64,
            }
        } else {
            self.indexer.reindex("incremental", vec![]).await?
        };

        Ok(ReindexOutput {
            files_indexed: result.updated_files,
            chunks_indexed: result.total_chunks,
            duration_ms: result.duration_ms,
            status: "completed".to_string(),
        })
    }
}

/// Similar files tool handler.
pub struct SimilarTool {
    search_engine: Arc<SearchEngine>,
}

impl SimilarTool {
    pub fn new(search_engine: Arc<SearchEngine>) -> Self {
        Self { search_engine }
    }

    pub async fn execute(&self, input: SimilarInput) -> Result<SimilarOutput> {
        let start = std::time::Instant::now();
        
        let results = if let Some(file_id) = input.file_id {
            self.search_engine.similar_by_file_id(&file_id, input.top_k, input.exclude_self).await?
        } else if let Some(content) = input.content {
            self.search_engine.similar_by_content(&content, input.top_k).await?
        } else {
            return Err(anyhow::anyhow!("Either file_id or content must be provided"));
        };

        Ok(SimilarOutput {
            results,
            query_time_ms: start.elapsed().as_millis() as u64,
        })
    }
}

/// Rerank tool handler.
pub struct RerankTool {
    search_engine: Arc<SearchEngine>,
}

impl RerankTool {
    pub fn new(search_engine: Arc<SearchEngine>) -> Self {
        Self { search_engine }
    }

    pub async fn execute(&self, input: RerankInput) -> Result<RerankOutput> {
        let start = std::time::Instant::now();
        
        let candidates: Vec<crate::mcp_file_discovery::index::RerankCandidate> = input.candidates
            .into_iter()
            .map(|c| crate::mcp_file_discovery::index::RerankCandidate {
                file_id: c.file_id,
                path: c.path,
                snippet: c.snippet,
            })
            .collect();

        let results = self.search_engine.rerank(&input.query, candidates, input.model.as_deref()).await?;

        Ok(RerankOutput {
            results,
            query_time_ms: start.elapsed().as_millis() as u64,
        })
    }
}

/// Index status tool handler.
pub struct IndexStatusTool {
    indexer: Arc<Indexer>,
}

impl IndexStatusTool {
    pub fn new(indexer: Arc<Indexer>) -> Self {
        Self { indexer }
    }

    pub async fn execute(&self) -> Result<IndexStatusOutput> {
        let status = self.indexer.status().await?;
        
        Ok(IndexStatusOutput {
            status: format!("{:?}", status.index_health),
            indexed_files: status.indexed_files,
            total_chunks: status.total_chunks,
            index_size_bytes: status.index_size_bytes,
            last_indexed: Some(status.last_update.to_rfc3339()),
            health: format!("{:?}", status.index_health),
            pending_updates: status.pending_updates,
        })
    }
}

/// Create all MCP tool handlers.
pub fn create_tools(
    indexer: Arc<Indexer>,
    search_engine: Arc<SearchEngine>,
) -> (
    SearchTool,
    ReindexTool,
    SimilarTool,
    RerankTool,
    IndexStatusTool,
) {
    (
        SearchTool::new(search_engine.clone()),
        ReindexTool::new(indexer.clone()),
        SimilarTool::new(search_engine.clone()),
        RerankTool::new(search_engine.clone()),
        IndexStatusTool::new(indexer.clone()),
    )
}

fn default_alpha() -> f32 {
    0.7
}

fn default_top_k() -> usize {
    10
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_file_discovery::index::{SearchResult, MatchedChunk};
    use std::sync::Arc;

    #[test]
    fn test_search_input_defaults() {
        let input: SearchInput = serde_json::from_str(r#"{"query": "test"}"#).unwrap();
        assert_eq!(input.mode, SearchMode::Hybrid);
        assert_eq!(input.alpha, 0.7);
        assert_eq!(input.top_k, 10);
        assert!(!input.rerank);
        assert!(!input.include_chunks);
    }

    #[test]
    fn test_search_input_custom_values() {
        let input: SearchInput = serde_json::from_str(r#"{"query": "test", "mode": "semantic", "alpha": 0.5, "top_k": 20, "rerank": true, "include_chunks": true, "filters": {"path_prefix": "src/"}}"#).unwrap();
        assert_eq!(input.mode, SearchMode::Semantic);
        assert_eq!(input.alpha, 0.5);
        assert_eq!(input.top_k, 20);
        assert!(input.rerank);
        assert!(input.include_chunks);
        assert_eq!(input.filters["path_prefix"], "src/");
    }

    #[test]
    fn test_reindex_input_defaults() {
        let input: ReindexInput = serde_json::from_str(r#"{}"#).unwrap();
        assert!(!input.full);
        assert!(input.paths.is_empty());
    }

    #[test]
    fn test_reindex_input_full() {
        let input: ReindexInput = serde_json::from_str(r#"{"full": true, "paths": ["src/main.rs"]}"#).unwrap();
        assert!(input.full);
        assert_eq!(input.paths, vec!["src/main.rs"]);
    }

    #[test]
    fn test_similar_input_with_file_id() {
        let input: SimilarInput = serde_json::from_str(r#"{"file_id": "test", "top_k": 5, "exclude_self": false}"#).unwrap();
        assert_eq!(input.file_id, Some("test".to_string()));
        assert_eq!(input.content, None);
        assert_eq!(input.top_k, 5);
        assert!(!input.exclude_self);
    }

    #[test]
    fn test_similar_input_with_content() {
        let input: SimilarInput = serde_json::from_str(r#"{"content": "fn main() {}", "top_k": 3}"#).unwrap();
        assert_eq!(input.file_id, None);
        assert_eq!(input.content, Some("fn main() {}".to_string()));
        assert_eq!(input.top_k, 3);
        assert!(input.exclude_self); // default true
    }

    #[test]
    fn test_rerank_input() {
        let input: RerankInput = serde_json::from_str(r#"{"query": "test", "candidates": [{"file_id": "1", "path": "a.rs", "snippet": "fn a()"}], "model": "local:reranker"}"#).unwrap();
        assert_eq!(input.query, "test");
        assert_eq!(input.candidates.len(), 1);
        assert_eq!(input.candidates[0].file_id, "1");
        assert_eq!(input.model, Some("local:reranker".to_string()));
    }

    #[test]
    fn test_index_status_input() {
        let input: IndexStatusInput = serde_json::from_str(r#"{}"#).unwrap();
        let _ = input; // Just test deserialization works
    }

    #[tokio::test]
    async fn test_search_tool_execute() {
        let config = Arc::new(crate::mcp_file_discovery::config::Config::default());
        let search_engine = Arc::new(SearchEngine::new(&config).await.unwrap());
        let tool = SearchTool::new(search_engine);
        
        let input = SearchInput {
            query: "test".to_string(),
            mode: SearchMode::Hybrid,
            alpha: 0.7,
            top_k: 10,
            rerank: false,
            include_chunks: false,
            filters: serde_json::json!({}),
        };
        
        let output = tool.execute(input).await.unwrap();
        assert!(output.results.is_empty()); // Empty index
        assert!(output.query_time_ms >= 0);
    }

    #[tokio::test]
    async fn test_reindex_tool_execute() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let config = Arc::new(crate::mcp_file_discovery::config::Config {
            index: crate::mcp_file_discovery::config::IndexConfig {
                path: temp_dir.path().join(".ladon").join("index").to_string_lossy().to_string(),
                ..Default::default()
            },
            watcher: crate::mcp_file_discovery::config::WatcherConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        });
        let indexer = Arc::new(Indexer::new(&config).await.unwrap());
        let tool = ReindexTool::new(indexer);
        
        let input = ReindexInput { full: true, paths: vec![] };
        let output = tool.execute(input).await.unwrap();
        assert_eq!(output.status, "completed");
        assert!(output.duration_ms >= 0);
    }

    #[tokio::test]
    async fn test_similar_tool_execute_error() {
        let config = Arc::new(crate::mcp_file_discovery::config::Config::default());
        let search_engine = Arc::new(SearchEngine::new(&config).await.unwrap());
        let tool = SimilarTool::new(search_engine);
        
        let input = SimilarInput {
            file_id: None,
            content: None,
            top_k: 10,
            exclude_self: true,
        };
        
        let result = tool.execute(input).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Either file_id or content must be provided"));
    }

    #[tokio::test]
    async fn test_rerank_tool_execute() {
        let config = Arc::new(crate::mcp_file_discovery::config::Config::default());
        let search_engine = Arc::new(SearchEngine::new(&config).await.unwrap());
        let tool = RerankTool::new(search_engine);
        
        let input = RerankInput {
            query: "test".to_string(),
            candidates: vec![],
            model: None,
        };
        
        let output = tool.execute(input).await.unwrap();
        assert!(output.results.is_empty());
        assert!(output.query_time_ms >= 0);
    }

    #[tokio::test]
    async fn test_index_status_tool_execute() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let config = Arc::new(crate::mcp_file_discovery::config::Config {
            index: crate::mcp_file_discovery::config::IndexConfig {
                path: temp_dir.path().join(".ladon").join("index").to_string_lossy().to_string(),
                ..Default::default()
            },
            watcher: crate::mcp_file_discovery::config::WatcherConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        });
        let indexer = Arc::new(Indexer::new(&config).await.unwrap());
        let tool = IndexStatusTool::new(indexer);
        
        let output = tool.execute().await.unwrap();
        assert_eq!(output.indexed_files, 0);
        assert_eq!(output.total_chunks, 0);
        assert!(output.health == "Healthy" || output.health == "Degraded");
    }
}