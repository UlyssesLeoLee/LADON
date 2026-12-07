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
    // TODO: Add ort::Session
}

impl LocalCrossEncoderReranker {
    pub fn new(model_name: &str) -> Result<Self> {
        // TODO: Load ONNX cross-encoder model
        Ok(Self {
            model_name: model_name.to_string(),
        })
    }
}

#[async_trait]
impl Reranker for LocalCrossEncoderReranker {
    async fn rerank(&self, _query: &str, candidates: &[super::index::RerankCandidate]) -> Result<Vec<f32>> {
        // TODO: Implement actual cross-encoder inference
        // For now, return random scores
        use rand::Rng;
        let mut rng = rand::thread_rng();
        Ok(candidates.iter().map(|_| rng.gen_range(0.0..1.0)).collect())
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
    } else {
        Err(anyhow::anyhow!(
            "Unknown reranker model type: {}. Use 'local:model-name' or 'llm:model-name'",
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
            crate::mcp_file_discovery::search::RerankCandidate {
                file_id: "1".to_string(),
                path: "a.rs".to_string(),
                snippet: "fn foo()".to_string(),
            },
            crate::mcp_file_discovery::search::RerankCandidate {
                file_id: "2".to_string(),
                path: "b.rs".to_string(),
                snippet: "fn bar()".to_string(),
            },
        ];
        let scores = reranker.rerank("test query", &candidates).await.unwrap();
        assert_eq!(scores.len(), 2);
    }
}