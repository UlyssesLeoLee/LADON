//! Search engine combining vector, lexical, and reranking.

use std::sync::Arc;
use anyhow::Result;
use std::collections::HashMap;

use crate::mcp_file_discovery::index::{SearchResult, MatchedChunk, RerankCandidate, IndexFilter, VectorIndex, LexicalIndex};
use crate::mcp_file_discovery::embedding::EmbeddingProvider;
use crate::mcp_file_discovery::reranker::Reranker;

/// Search engine for file discovery.
pub struct SearchEngine {
    vector_index: Arc<dyn VectorIndex>,
    lexical_index: Arc<LexicalIndex>,
    embedding_provider: Arc<dyn EmbeddingProvider>,
    reranker: Option<Arc<dyn Reranker>>,
    config: Arc<crate::mcp_file_discovery::config::Config>,
    chunk_store: Arc<tokio::sync::RwLock<HashMap<String, crate::mcp_file_discovery::chunker::FileChunk>>>,
}

impl SearchEngine {
    pub async fn new(config: &Arc<crate::mcp_file_discovery::config::Config>) -> Result<Self> {
        let embedding_provider = crate::mcp_file_discovery::embedding::create_embedding_provider(&config.embedding)?;
        
        // These would be created by Indexer and shared
        let vector_index = Arc::new(crate::mcp_file_discovery::index::HnswIndex::new(&config.index).await?);
        let lexical_index = Arc::new(LexicalIndex::new());
        
        let reranker = if config.reranker.enabled {
            Some(crate::mcp_file_discovery::reranker::create_reranker(&config.reranker)?)
        } else {
            None
        };

        Ok(Self {
            vector_index,
            lexical_index,
            embedding_provider,
            reranker,
            config: Arc::clone(config),
            chunk_store: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        })
    }

    /// Main search function.
    pub async fn search(
        &self,
        query: &str,
        mode: &str,
        alpha: f32,
        top_k: usize,
        rerank: bool,
        include_chunks: bool,
        filters: serde_json::Value,
    ) -> Result<Vec<SearchResult>> {
        if query.trim().is_empty() {
            return Ok(vec![]);
        }

        // Generate query embedding
        let query_embedding = self.embedding_provider.embed(&[query.to_string()]).await?;
        let query_vec = &query_embedding[0];

        // Build filter
        let filter = self.parse_filter(&filters);

        // Execute search based on mode
        let (semantic_results, lexical_results) = match mode {
            "semantic" => {
                let sem = self.vector_search(query_vec, top_k * 2, filter.as_ref()).await?;
                (sem, vec![])
            }
            "lexical" => {
                let lex = self.lexical_search(query, top_k * 2).await?;
                (vec![], lex)
            }
            "hybrid" | _ => {
                let sem = self.vector_search(query_vec, top_k * 2, filter.as_ref()).await?;
                let lex = self.lexical_search(query, top_k * 2).await?;
                (sem, lex)
            }
        };

        // Combine results
        let combined = self.hybrid_merge(semantic_results, lexical_results, alpha, top_k);

        // Rerank if requested
        let final_results = if rerank && self.reranker.is_some() {
            self.rerank_results(query, combined, top_k).await?
        } else {
            combined
        };

        // Enrich with chunks if requested
        if include_chunks {
            self.enrich_with_chunks(final_results).await
        } else {
            Ok(final_results)
        }
    }

    /// Find similar files by file_id.
    pub async fn similar_by_file_id(&self, file_id: &str, top_k: usize, exclude_self: bool) -> Result<Vec<SearchResult>> {
        // TODO: Get file's chunks, compute centroid embedding, search
        Ok(vec![])
    }

    /// Find similar files by content.
    pub async fn similar_by_content(&self, content: &str, top_k: usize) -> Result<Vec<SearchResult>> {
        let query_embedding = self.embedding_provider.embed(&[content.to_string()]).await?;
        let query_vec = &query_embedding[0];
        
        let sem = self.vector_search(query_vec, top_k * 2, None).await?;
        let combined = self.hybrid_merge(sem, vec![], 1.0, top_k);
        Ok(combined)
    }

    /// Rerank candidate files.
    pub async fn rerank(&self, query: &str, candidates: Vec<RerankCandidate>, model: Option<&str>) -> Result<Vec<SearchResult>> {
        // TODO: Implement reranking
        Ok(vec![])
    }

    async fn vector_search(
        &self,
        query_embedding: &[f32],
        top_k: usize,
        filter: Option<&IndexFilter>,
    ) -> Result<Vec<(String, f32)>> {
        self.vector_index.search(query_embedding, top_k, filter).await
    }

    async fn lexical_search(&self, query: &str, top_k: usize) -> Result<Vec<(String, f32)>> {
        Ok(self.lexical_index.search(query, top_k).await)
    }

    fn parse_filter(&self, filters: &serde_json::Value) -> IndexFilter {
        IndexFilter {
            path_prefix: filters.get("path_prefix").and_then(|v| v.as_str()).map(|s| s.to_string()),
            file_types: filters.get("file_types").and_then(|v| v.as_array()).map(|arr| {
                arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
            }),
            modified_after: filters.get("modified_after").and_then(|v| v.as_str()).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&chrono::Utc)),
            modified_before: filters.get("modified_before").and_then(|v| v.as_str()).and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&chrono::Utc)),
            size_range: filters.get("size_range").and_then(|v| v.as_array()).and_then(|arr| {
                if arr.len() == 2 {
                    Some((arr[0].as_u64().unwrap_or(0), arr[1].as_u64().unwrap_or(u64::MAX)))
                } else {
                    None
                }
            }),
        }
    }

    fn hybrid_merge(
        &self,
        semantic: Vec<(String, f32)>,
        lexical: Vec<(String, f32)>,
        alpha: f32,
        top_k: usize,
    ) -> Vec<SearchResult> {
        let mut scores: HashMap<String, (f32, f32)> = HashMap::new(); // chunk_id -> (sem, lex)

        for (chunk_id, score) in semantic {
            scores.entry(chunk_id).or_default().0 = score;
        }
        for (chunk_id, score) in lexical {
            scores.entry(chunk_id).or_default().1 = score;
        }

        let mut results: Vec<SearchResult> = scores.into_iter()
            .map(|(chunk_id, (sem, lex))| {
                let combined = alpha * sem + (1.0 - alpha) * lex;
                SearchResult {
                    file_id: chunk_id.split('#').next().unwrap_or("").to_string(),
                    path: "".to_string(), // TODO: resolve path
                    score: combined,
                    semantic_score: sem,
                    lexical_score: lex,
                    rerank_score: None,
                    matched_chunks: vec![MatchedChunk {
                        chunk_id: chunk_id.clone(),
                        text: "".to_string(),
                        start_line: 0,
                        end_line: 0,
                        score: combined,
                    }],
                    metadata: serde_json::json!({}),
                }
            })
            .collect();

        // Sort by score descending
        results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(top_k);
        results
    }

    async fn rerank_results(&self, query: &str, results: Vec<SearchResult>, top_k: usize) -> Result<Vec<SearchResult>> {
        // TODO: Implement reranking using self.reranker
        Ok(results)
    }

    async fn enrich_with_chunks(&self, results: Vec<SearchResult>) -> Result<Vec<SearchResult>> {
        let store = self.chunk_store.read().await;
        let mut enriched = Vec::new();
        
        for mut result in results {
            for chunk in &mut result.matched_chunks {
                if let Some(stored) = store.get(&chunk.chunk_id) {
                    chunk.text = stored.content.clone();
                    chunk.start_line = stored.start_line;
                    chunk.end_line = stored.end_line;
                }
            }
            enriched.push(result);
        }
        
        Ok(enriched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_search_engine_creation() {
        let config = Arc::new(crate::mcp_file_discovery::config::Config::default());
        let engine = SearchEngine::new(&config).await;
        assert!(engine.is_ok());
    }
}