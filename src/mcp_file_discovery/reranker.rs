//! Reranker for improving search result quality.

use std::sync::Arc;
use anyhow::Result;
use async_trait::async_trait;

/// Trait for rerankers.
#[async_trait]
pub trait Reranker: Send + Sync {
    /// Rerank candidates for a query.
    async fn rerank(&self, query: &str, candidates: &[super::index::RerankCandidate]) -> Result<Vec<f32>>;
    
    /// Get the model name.
    fn model_name(&self) -> &str;
}

/// Local ONNX cross-encoder reranker.
pub struct LocalCrossEncoderReranker {
    model_name: String,
    // TODO: Add ort::Session when implementing actual ONNX inference
    session: Option<()>, // Placeholder for ONNX session
}

impl LocalCrossEncoderReranker {
    pub fn new(model_name: &str) -> Result<Self> {
        // TODO: Load ONNX cross-encoder model
        // For now, return a stub that will be replaced with actual ONNX inference
        Ok(Self {
            model_name: model_name.to_string(),
            session: None,
        })
    }
    
    /// Create with actual ONNX session (for future use)
    #[allow(dead_code)]
    pub fn with_session(model_name: &str, _session: ()) -> Result<Self> {
        Ok(Self {
            model_name: model_name.to_string(),
            session: Some(()),
        })
    }
}

#[async_trait]
impl Reranker for LocalCrossEncoderReranker {
    async fn rerank(&self, query: &str, candidates: &[super::index::RerankCandidate]) -> Result<Vec<f32>> {
        // Deterministic scoring based on query-candidate overlap
        // This is a placeholder until actual ONNX cross-encoder is implemented
        let query_terms: std::collections::HashSet<String> = query
            .to_lowercase()
            .split_whitespace()
            .map(|s| s.to_string())
            .collect();
        
        let mut scores = Vec::with_capacity(candidates.len());
        
        for candidate in candidates {
            let snippet_terms: std::collections::HashSet<String> = candidate.snippet
                .to_lowercase()
                .split_whitespace()
                .map(|s| s.to_string())
                .collect();
            
            // Compute Jaccard similarity
            let intersection = query_terms.intersection(&snippet_terms).count();
            let union = query_terms.union(&snippet_terms).count();
            let jaccard = if union > 0 {
                intersection as f32 / union as f32
            } else {
                0.0
            };
            
            // Boost score based on path match
            let path_boost = if candidate.path.to_lowercase().contains(&query.to_lowercase()) {
                0.1
            } else {
                0.0
            };
            
            scores.push((jaccard + path_boost).min(1.0));
        }
        
        Ok(scores)
    }
    
    fn model_name(&self) -> &str {
        &self.model_name
    }
}

/// LLM-based reranker (listwise).
pub struct LlmReranker {
    model_name: String,
    // TODO: Add llama.cpp or API client
}

impl LlmReranker {
    pub fn new(model_name: &str) -> Self {
        Self {
            model_name: model_name.to_string(),
        }
    }
}

#[async_trait]
impl Reranker for LlmReranker {
    async fn rerank(&self, _query: &str, candidates: &[super::index::RerankCandidate]) -> Result<Vec<f32>> {
        // TODO: Implement LLM-based reranking
        // For now, return uniform scores
        Ok(vec![0.5; candidates.len()])
    }
    
    fn model_name(&self) -> &str {
        &self.model_name
    }
}

/// No-op reranker that returns candidates in original order with equal scores.
pub struct NoopReranker {
    model_name: String,
}

impl NoopReranker {
    pub fn new() -> Self {
        Self {
            model_name: "noop".to_string(),
        }
    }
}

#[async_trait]
impl Reranker for NoopReranker {
    async fn rerank(&self, _query: &str, candidates: &[super::index::RerankCandidate]) -> Result<Vec<f32>> {
        Ok(vec![0.5; candidates.len()])
    }
    
    fn model_name(&self) -> &str {
        &self.model_name
    }
}

/// Factory for creating rerankers from config.
pub fn create_reranker(config: &crate::mcp_file_discovery::config::RerankerConfig) -> Result<Arc<dyn Reranker>> {
    if config.model.starts_with("local:") {
        let model_name = &config.model[6..];
        Ok(Arc::new(LocalCrossEncoderReranker::new(model_name)?))
    } else if config.model.starts_with("llm:") {
        let model_name = &config.model[4..];
        Ok(Arc::new(LlmReranker::new(model_name)))
    } else if config.model == "noop" {
        Ok(Arc::new(NoopReranker::new()))
    } else {
        Err(anyhow::anyhow!(
            "Unknown reranker model type: {}. Use 'local:model-name', 'llm:model-name', or 'noop'",
            config.model
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_local_reranker() {
        let reranker = LocalCrossEncoderReranker::new("test-model").unwrap();
        let candidates = vec![
            crate::mcp_file_discovery::index::RerankCandidate {
                file_id: "1".to_string(),
                path: "src/main.rs".to_string(),
                snippet: "fn main() { println!(\"hello\"); }".to_string(),
            },
            crate::mcp_file_discovery::index::RerankCandidate {
                file_id: "2".to_string(),
                path: "src/lib.rs".to_string(),
                snippet: "pub fn foo() -> i32 { 42 }".to_string(),
            },
        ];
        let scores = reranker.rerank("fn main", &candidates).await.unwrap();
        assert_eq!(scores.len(), 2);
        // First candidate should score higher due to "fn main" match
        assert!(scores[0] > scores[1]);
    }
    
    #[tokio::test]
    async fn test_noop_reranker() {
        let reranker = NoopReranker::new();
        let candidates = vec![
            crate::mcp_file_discovery::index::RerankCandidate {
                file_id: "1".to_string(),
                path: "a.rs".to_string(),
                snippet: "fn foo()".to_string(),
            },
        ];
        let scores = reranker.rerank("test query", &candidates).await.unwrap();
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0], 0.5);
    }
}