use super::config::SearchConfig;
use super::index::{read_lock, HnswIndex, LexicalIndex, VectorChunk, LexicalChunk};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchFilters {
    pub path_prefix: Option<String>,
    pub file_types: Option<Vec<String>>,
    pub modified_after: Option<chrono::DateTime<chrono::Utc>>,
    pub modified_before: Option<chrono::DateTime<chrono::Utc>>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub file_id: String,
    pub file_path: String,
    pub chunk_index: usize,
    pub content: String,
    pub start_line: usize,
    pub end_line: usize,
    pub semantic_score: Option<f32>,
    pub lexical_score: Option<f32>,
    pub combined_score: f32,
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub results: Vec<SearchResult>,
    pub total_hits: usize,
    pub query: String,
    pub mode: SearchMode,
    pub alpha: f32,
    pub took_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    Semantic,
    Lexical,
    Hybrid,
}

pub struct HybridRanker {
    vector_index: Arc<RwLock<HnswIndex>>,
    lexical_index: Arc<RwLock<LexicalIndex>>,
    config: SearchConfig,
    embedding_provider: Arc<dyn super::embedding::EmbeddingProvider>,
}

impl HybridRanker {
    pub fn new(
        vector_index: Arc<RwLock<HnswIndex>>,
        lexical_index: Arc<RwLock<LexicalIndex>>,
        config: SearchConfig,
        embedding_provider: Arc<dyn super::embedding::EmbeddingProvider>,
    ) -> Self {
        Self {
            vector_index,
            lexical_index,
            config,
            embedding_provider,
        }
    }

    pub async fn search(
        &self,
        query: &str,
        mode: SearchMode,
        alpha: Option<f32>,
        top_k: usize,
        filters: Option<SearchFilters>,
        rerank: bool,
    ) -> Result<SearchResponse> {
        let start = std::time::Instant::now();
        let alpha = alpha.unwrap_or(self.config.default_alpha);
        let top_k = top_k.min(self.config.max_top_k);

        let semantic_results = if mode == SearchMode::Semantic || mode == SearchMode::Hybrid {
            self.semantic_search(query, top_k * 2).await?
        } else {
            Vec::new()
        };

        let lexical_results = if mode == SearchMode::Lexical || mode == SearchMode::Hybrid {
            self.lexical_search(query, top_k * 2)?
        } else {
            Vec::new()
        };

        let combined = self.combine_results(semantic_results, lexical_results, alpha, mode.clone(), &filters)?;
        
        let mut results = self.apply_filters(combined, &filters)?;
        
        if rerank && self.config.enable_rerank_by_default {
            results = self.rerank_results(query, results, top_k).await?;
        }

        results.truncate(top_k);

        let total_hits = results.len();
        Ok(SearchResponse {
            results,
            total_hits,
            query: query.to_string(),
            mode,
            alpha,
            took_ms: start.elapsed().as_millis() as u64,
        })
    }

    async fn semantic_search(&self, query: &str, top_k: usize) -> Result<Vec<(String, f32, VectorChunk)>> {
        // Inference or a remote call: run it on the blocking pool, not the async worker.
        let query_embedding =
            super::embedding::embed_blocking(self.embedding_provider.clone(), vec![query.to_string()]).await?;
        let query_vec = query_embedding
            .embeddings
            .first()
            .ok_or_else(|| anyhow::anyhow!("embedding provider returned no vector"))?;

        let index = read_lock(&self.vector_index);
        let results = index.search(query_vec, top_k, None)?;

        let mut output = Vec::new();
        for (id, score) in results {
            if let Some(chunk) = index.get_chunk(&id) {
                output.push((id, score, chunk));
            }
        }

        Ok(output)
    }

    fn lexical_search(&self, query: &str, top_k: usize) -> Result<Vec<(String, f32, LexicalChunk)>> {
        let index = read_lock(&self.lexical_index);
        let results = index.search(query, top_k)?;

        let mut output = Vec::new();
        for (id, score) in results {
            if let Some(chunk) = index.get_chunk(&id) {
                output.push((id, score, chunk));
            }
        }

        Ok(output)
    }

    fn combine_results(
        &self,
        semantic: Vec<(String, f32, VectorChunk)>,
        lexical: Vec<(String, f32, LexicalChunk)>,
        alpha: f32,
        mode: SearchMode,
        filters: &Option<SearchFilters>,
    ) -> Result<Vec<SearchResult>> {
        let mut combined: HashMap<String, SearchResult> = HashMap::new();

        for (id, score, chunk) in semantic {
            if let Some(filters) = filters {
                if !self.passes_filters(&chunk, filters) {
                    continue;
                }
            }
            
            let result = SearchResult {
                file_id: chunk.file_id.clone(),
                file_path: chunk.file_path.clone(),
                chunk_index: chunk.chunk_index,
                content: chunk.content.clone(),
                start_line: chunk.start_line,
                end_line: chunk.end_line,
                semantic_score: Some(score),
                lexical_score: None,
                combined_score: if mode == SearchMode::Semantic { score } else { score * alpha },
                language: None,
            };
            combined.insert(id, result);
        }

        for (id, score, chunk) in lexical {
            if let Some(filters) = filters {
                if !self.passes_filters(&chunk, filters) {
                    continue;
                }
            }

            let entry = combined.entry(id).or_insert_with(|| SearchResult {
                file_id: chunk.file_id.clone(),
                file_path: chunk.file_path.clone(),
                chunk_index: chunk.chunk_index,
                content: chunk.content.clone(),
                start_line: chunk.start_line,
                end_line: chunk.end_line,
                semantic_score: None,
                lexical_score: Some(score),
                combined_score: if mode == SearchMode::Lexical { score } else { score * (1.0 - alpha) },
                language: None,
            });

            if mode == SearchMode::Hybrid {
                entry.lexical_score = Some(score);
                entry.combined_score = entry.semantic_score.unwrap_or(0.0) * alpha + score * (1.0 - alpha);
            } else if mode == SearchMode::Lexical {
                entry.combined_score = score;
            }
        }

        let mut results: Vec<SearchResult> = combined.into_values().collect();
        results.sort_by(|a, b| b.combined_score.total_cmp(&a.combined_score));

        Ok(self.deduplicate_by_file(results))
    }

    fn deduplicate_by_file(&self, mut results: Vec<SearchResult>) -> Vec<SearchResult> {
        let mut seen_files = HashSet::new();
        let mut deduped = Vec::new();

        for result in results.drain(..) {
            if seen_files.insert(result.file_id.clone()) {
                deduped.push(result);
            }
        }

        deduped
    }

    fn passes_filters(&self, chunk: &impl HasMetadata, filters: &SearchFilters) -> bool {
        if let Some(prefix) = &filters.path_prefix {
            if !chunk.file_path().starts_with(prefix) {
                return false;
            }
        }

        if let Some(file_types) = &filters.file_types {
            let ext = chunk.file_path()
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_lowercase();
            if !file_types.iter().any(|ft| ft.to_lowercase() == ext) {
                return false;
            }
        }

        true
    }

    fn apply_filters(&self, mut results: Vec<SearchResult>, filters: &Option<SearchFilters>) -> Result<Vec<SearchResult>> {
        if let Some(filters) = filters {
            results.retain(|r| {
                if let Some(prefix) = &filters.path_prefix {
                    if !r.file_path.starts_with(prefix) {
                        return false;
                    }
                }
                if let Some(file_types) = &filters.file_types {
                    let ext = r.file_path.rsplit('.').next().unwrap_or("").to_lowercase();
                    if !file_types.iter().any(|ft| ft.to_lowercase() == ext) {
                        return false;
                    }
                }
                true
            });
        }
        Ok(results)
    }

    async fn rerank_results(&self, _query: &str, mut results: Vec<SearchResult>, _top_k: usize) -> Result<Vec<SearchResult>> {
        if results.is_empty() {
            return Ok(results);
        }

        let rerank_top_k = (self.config.rerank_top_k).min(results.len());
        let to_rerank = &mut results[..rerank_top_k];

        let contents: Vec<String> = to_rerank.iter().map(|r| r.content.clone()).collect();
        let reranked = super::embedding::embed_blocking(self.embedding_provider.clone(), contents).await?;

        for (i, result) in to_rerank.iter_mut().enumerate() {
            let similarity = cosine_similarity(&reranked.embeddings[0], &reranked.embeddings[i]);
            result.combined_score = (result.combined_score + similarity) / 2.0;
        }

        to_rerank.sort_by(|a, b| b.combined_score.total_cmp(&a.combined_score));

        Ok(results)
    }
}

trait HasMetadata {
    fn file_path(&self) -> &str;
}

impl HasMetadata for VectorChunk {
    fn file_path(&self) -> &str {
        &self.file_path
    }
}

impl HasMetadata for LexicalChunk {
    fn file_path(&self) -> &str {
        &self.file_path
    }
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    // Different lengths mean different embedding models; `zip` would silently compare only the
    // shared prefix, so such a pair has no meaningful similarity.
    if a.len() != b.len() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a > 0.0 && norm_b > 0.0 {
        dot / (norm_a * norm_b)
    } else {
        0.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimilarRequest {
    pub file_id: Option<String>,
    pub content: Option<String>,
    pub top_k: usize,
    pub mode: SearchMode,
    pub alpha: Option<f32>,
    pub filters: Option<SearchFilters>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimilarResponse {
    pub results: Vec<SearchResult>,
    pub total_hits: usize,
    pub took_ms: u64,
}

impl HybridRanker {
    pub async fn similar(&self, request: SimilarRequest) -> Result<SimilarResponse> {
        let start = std::time::Instant::now();
        
        let query = match (request.file_id, request.content) {
            (Some(file_id), _) => {
                let first = read_lock(&self.vector_index).get_chunks_by_file(&file_id).into_iter().next();
                if let Some(chunk) = first {
                    chunk.content
                } else {
                    return Ok(SimilarResponse {
                        results: Vec::new(),
                        total_hits: 0,
                        took_ms: start.elapsed().as_millis() as u64,
                    });
                }
            }
            (_, Some(content)) => content,
            _ => return Ok(SimilarResponse {
                results: Vec::new(),
                total_hits: 0,
                took_ms: start.elapsed().as_millis() as u64,
            }),
        };

        let search_response = self.search(
            &query,
            request.mode,
            request.alpha,
            request.top_k,
            request.filters,
            false,
        ).await?;

        Ok(SimilarResponse {
            results: search_response.results,
            total_hits: search_response.total_hits,
            took_ms: start.elapsed().as_millis() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_search_config_default() {
        let config = SearchConfig::default();
        assert_eq!(config.default_alpha, 0.7);
        assert_eq!(config.default_top_k, 10);
    }

    #[test]
    fn test_search_filters_default() {
        let filters = SearchFilters::default();
        assert!(filters.path_prefix.is_none());
        assert!(filters.file_types.is_none());
    }

    #[test]
    fn test_cosine_similarity() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![1.0, 0.0, 0.0];
        assert!((cosine_similarity(&a, &b) - 1.0).abs() < 1e-6);

        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        assert!((cosine_similarity(&a, &b) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_is_symmetric_bounded_and_scale_invariant() {
        let a = [0.3_f32, -1.2, 2.5, 0.0];
        let b = [1.1_f32, 0.4, -0.7, 3.0];
        let ab = cosine_similarity(&a, &b);
        assert!((ab - cosine_similarity(&b, &a)).abs() < 1e-6);
        assert!((-1.0 - 1e-6..=1.0 + 1e-6).contains(&ab), "{ab}");

        let scaled: Vec<f32> = a.iter().map(|x| x * 7.5).collect();
        assert!((ab - cosine_similarity(&scaled, &b)).abs() < 1e-5);
        assert!((cosine_similarity(&a, &a) - 1.0).abs() < 1e-6);
        assert_eq!(cosine_similarity(&a, &[0.0; 4]), 0.0);
    }

    #[test]
    fn cosine_of_vectors_with_different_lengths_is_zero() {
        // Vectors of different length come from different embedding models. `zip` would drop
        // the tail of the longer one and report a similarity for dimensions that do not match.
        assert_eq!(cosine_similarity(&[1.0, 0.0, 0.0], &[1.0, 0.0]), 0.0);
    }
}