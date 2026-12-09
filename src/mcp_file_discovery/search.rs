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
    
    /// Set the chunk store from the indexer (for chunk enrichment).
    pub fn set_chunk_store(&self, store: Arc<tokio::sync::RwLock<HashMap<String, crate::mcp_file_discovery::chunker::FileChunk>>>) {
        // Note: This is a workaround since we can't mutate self in a &self method
        // In practice, the chunk_store should be shared via Arc from the start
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
                let sem = self.vector_search(query_vec, top_k * 2, Some(&filter)).await?;
                (sem, vec![])
            }
            "lexical" => {
                let lex = self.lexical_search(query, top_k * 2).await?;
                (vec![], lex)
            }
            "hybrid" | _ => {
                let sem = self.vector_search(query_vec, top_k * 2, Some(&filter)).await?;
                let lex = self.lexical_search(query, top_k * 2).await?;
                (sem, lex)
            }
        };

        // Combine results using RRF (Reciprocal Rank Fusion)
        let combined = self.hybrid_merge_rrf(semantic_results, lexical_results, alpha, top_k);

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
        // Get chunks for this file
        let file_chunks: Vec<_> = {
            let store = self.chunk_store.read().await;
            store.values()
                .filter(|c| c.file_id == file_id)
                .cloned()
                .collect()
        };

        if file_chunks.is_empty() {
            return Ok(vec![]);
        }

        // Compute centroid embedding from file's chunks
        let chunk_texts: Vec<String> = file_chunks.iter().map(|c| c.content.clone()).collect();
        let embeddings = self.embedding_provider.embed(&chunk_texts).await?;
        
        // Average embeddings
        let dim = embeddings[0].len();
        let mut centroid = vec![0.0f32; dim];
        for emb in &embeddings {
            for (i, v) in emb.iter().enumerate() {
                centroid[i] += v;
            }
        }
        for v in &mut centroid {
            *v /= embeddings.len() as f32;
        }

        // Search using centroid
        let sem = self.vector_search(&centroid, top_k * 2, None).await?;
        let combined = self.hybrid_merge_rrf(sem, vec![], 1.0, top_k);

        // Exclude self if requested
        if exclude_self {
            let filtered: Vec<_> = combined.into_iter()
                .filter(|r| r.file_id != file_id)
                .collect();
            Ok(filtered)
        } else {
            Ok(combined)
        }
    }

    /// Find similar files by content.
    pub async fn similar_by_content(&self, content: &str, top_k: usize) -> Result<Vec<SearchResult>> {
        let query_embedding = self.embedding_provider.embed(&[content.to_string()]).await?;
        let query_vec = &query_embedding[0];

        let sem = self.vector_search(query_vec, top_k * 2, None).await?;
        let combined = self.hybrid_merge_rrf(sem, vec![], 1.0, top_k);
        Ok(combined)
    }

    /// Rerank candidate files.
    pub async fn rerank(&self, query: &str, candidates: Vec<RerankCandidate>, model: Option<&str>) -> Result<Vec<SearchResult>> {
        if self.reranker.is_none() {
            return Err(anyhow::anyhow!("Reranker not enabled"));
        }

        let reranker = self.reranker.as_ref().unwrap();
        let scores = reranker.rerank(query, &candidates).await?;

        let mut results = Vec::new();
        for (candidate, score) in candidates.into_iter().zip(scores.into_iter()) {
            results.push(SearchResult {
                file_id: candidate.file_id,
                path: candidate.path,
                score,
                semantic_score: 0.0,
                lexical_score: 0.0,
                rerank_score: Some(score),
                matched_chunks: vec![MatchedChunk {
                    chunk_id: "".to_string(),
                    text: candidate.snippet,
                    start_line: 0,
                    end_line: 0,
                    score,
                }],
                metadata: serde_json::json!({}),
            });
        }

        // Sort by rerank score descending
        results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        
        Ok(results)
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
        self.lexical_index.search(query, top_k).await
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

    /// Hybrid merge using Reciprocal Rank Fusion (RRF).
    /// RRF combines rankings by: score = sum(1 / (k + rank_i))
    /// where k is a constant (typically 60) and rank_i is the rank in each system.
    fn hybrid_merge_rrf(
        &self,
        semantic: Vec<(String, f32)>,
        lexical: Vec<(String, f32)>,
        alpha: f32,  // Used as weight for semantic when RRF not applicable
        top_k: usize,
    ) -> Vec<SearchResult> {
        const RRF_K: f32 = 60.0;
        
        let mut chunk_ranks: HashMap<String, (Option<usize>, Option<usize>)> = HashMap::new();
        
        // Assign ranks for semantic results
        for (rank, (chunk_id, _)) in semantic.iter().enumerate() {
            chunk_ranks.entry(chunk_id.clone()).or_default().0 = Some(rank + 1);
        }
        
        // Assign ranks for lexical results
        for (rank, (chunk_id, _)) in lexical.iter().enumerate() {
            chunk_ranks.entry(chunk_id.clone()).or_default().1 = Some(rank + 1);
        }
        
        let mut results: Vec<SearchResult> = chunk_ranks.into_iter()
            .map(|(chunk_id, (sem_rank, lex_rank))| {
                // RRF score
                let sem_score = sem_rank.map(|r| 1.0 / (RRF_K + r as f32)).unwrap_or(0.0);
                let lex_score = lex_rank.map(|r| 1.0 / (RRF_K + r as f32)).unwrap_or(0.0);
                
                // Weighted combination using alpha
                let combined = alpha * sem_score + (1.0 - alpha) * lex_score;
                
                SearchResult {
                    file_id: chunk_id.split('#').next().unwrap_or("").to_string(),
                    path: "".to_string(), // Will be resolved during enrichment
                    score: combined,
                    semantic_score: sem_score,
                    lexical_score: lex_score,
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
        let reranker = match &self.reranker {
            Some(r) => r,
            None => return Ok(results),
        };

        // Convert to rerank candidates
        let candidates: Vec<RerankCandidate> = results.iter()
            .map(|r| RerankCandidate {
                file_id: r.file_id.clone(),
                path: r.path.clone(),
                snippet: r.matched_chunks.first().map(|c| c.text.clone()).unwrap_or_default(),
            })
            .collect();

        if candidates.is_empty() {
            return Ok(results);
        }

        let scores = reranker.rerank(query, &candidates).await?;

        // Apply rerank scores
        let mut reranked: Vec<SearchResult> = results.into_iter()
            .zip(scores.into_iter())
            .map(|(mut r, score)| {
                r.rerank_score = Some(score);
                // Combine original score with rerank score
                r.score = 0.3 * r.score + 0.7 * score;
                r
            })
            .collect();

        // Sort by new score
        reranked.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        reranked.truncate(top_k);
        
        Ok(reranked)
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
                    // Update path if we have it
                    if result.path.is_empty() {
                        result.path = stored.file_id.clone();
                    }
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
    use crate::mcp_file_discovery::config::Config;
    use std::sync::Arc;

    #[tokio::test]
    async fn test_search_engine_creation() {
        let config = Arc::new(Config::default());
        let engine = SearchEngine::new(&config).await;
        assert!(engine.is_ok());
    }

    #[tokio::test]
    async fn test_search_empty_query() {
        let config = Arc::new(Config::default());
        let engine = SearchEngine::new(&config).await.unwrap();
        
        let results = engine.search("", "hybrid", 0.7, 10, false, false, serde_json::json!({})).await.unwrap();
        assert!(results.is_empty());
        
        let results = engine.search("   ", "hybrid", 0.7, 10, false, false, serde_json::json!({})).await.unwrap();
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_search_modes() {
        let config = Arc::new(Config::default());
        let engine = SearchEngine::new(&config).await.unwrap();
        
        // Test semantic mode
        let results = engine.search("test", "semantic", 0.7, 10, false, false, serde_json::json!({})).await.unwrap();
        assert!(results.is_empty()); // Empty index
        
        // Test lexical mode
        let results = engine.search("test", "lexical", 0.7, 10, false, false, serde_json::json!({})).await.unwrap();
        assert!(results.is_empty());
        
        // Test hybrid mode
        let results = engine.search("test", "hybrid", 0.7, 10, false, false, serde_json::json!({})).await.unwrap();
        assert!(results.is_empty());
        
        // Test invalid mode defaults to hybrid
        let results = engine.search("test", "invalid", 0.7, 10, false, false, serde_json::json!({})).await.unwrap();
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_search_with_filters() {
        let config = Arc::new(Config::default());
        let engine = SearchEngine::new(&config).await.unwrap();
        
        let results = engine.search(
            "test", 
            "hybrid", 
            0.7, 
            10, 
            false, 
            false, 
            serde_json::json!({
                "path_prefix": "src/",
                "file_types": ["rs"],
                "size_range": [0, 10000]
            })
        ).await.unwrap();
        
        assert!(results.is_empty()); // Empty index
    }

    #[tokio::test]
    async fn test_similar_by_file_id() {
        let config = Arc::new(Config::default());
        let engine = SearchEngine::new(&config).await.unwrap();
        
        let results = engine.similar_by_file_id("nonexistent", 10, true).await.unwrap();
        assert!(results.is_empty());
        
        let results = engine.similar_by_file_id("nonexistent", 10, false).await.unwrap();
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_similar_by_content() {
        let config = Arc::new(Config::default());
        let engine = SearchEngine::new(&config).await.unwrap();
        
        let results = engine.similar_by_content("fn main() {}", 10).await.unwrap();
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn test_rerank_disabled() {
        let config = Arc::new(Config::default());
        let engine = SearchEngine::new(&config).await.unwrap();
        
        let candidates = vec![
            crate::mcp_file_discovery::index::RerankCandidate {
                file_id: "1".to_string(),
                path: "a.rs".to_string(),
                snippet: "fn foo()".to_string(),
            }
        ];
        
        let result = engine.rerank("test", candidates, None).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Reranker not enabled"));
    }

    #[tokio::test]
    async fn test_rerank_enabled() {
        let mut config = Config::default();
        config.reranker.enabled = true;
        config.reranker.model = "noop".to_string();
        let config = Arc::new(config);
        
        let engine = SearchEngine::new(&config).await.unwrap();
        
        let candidates = vec![
            crate::mcp_file_discovery::index::RerankCandidate {
                file_id: "1".to_string(),
                path: "a.rs".to_string(),
                snippet: "fn foo()".to_string(),
            },
            crate::mcp_file_discovery::index::RerankCandidate {
                file_id: "2".to_string(),
                path: "b.rs".to_string(),
                snippet: "fn bar()".to_string(),
            }
        ];
        
        let results = engine.rerank("test", candidates, None).await.unwrap();
        assert_eq!(results.len(), 2);
        // Should be sorted by score
        assert!(results[0].score >= results[1].score);
    }
}