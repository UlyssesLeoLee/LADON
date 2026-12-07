//! Embedding generation for file content.

use std::sync::Arc;
use anyhow::Result;
use async_trait::async_trait;

/// Trait for embedding providers.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Generate embeddings for a batch of texts.
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    
    /// Get the embedding dimension.
    fn dimension(&self) -> usize;
    
    /// Get the model name.
    fn model_name(&self) -> &str;
}

/// Local ONNX embedding provider.
pub struct LocalEmbeddingProvider {
    model_name: String,
    dimension: usize,
    // TODO: Add ort::Session when ort crate is added
}

impl LocalEmbeddingProvider {
    pub fn new(model_name: &str, dimension: usize) -> Result<Self> {
        // TODO: Load ONNX model
        Ok(Self {
            model_name: model_name.to_string(),
            dimension,
        })
    }
}

#[async_trait]
impl EmbeddingProvider for LocalEmbeddingProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        // TODO: Implement actual ONNX inference
        // For now, return random embeddings for testing
        use rand::Rng;
        let mut rng = rand::thread_rng();
        Ok(texts.iter()
            .map(|_| (0..self.dimension).map(|_| rng.gen_range(-1.0..1.0)).collect())
            .collect())
    }
    
    fn dimension(&self) -> usize {
        self.dimension
    }
    
    fn model_name(&self) -> &str {
        &self.model_name
    }
}

/// Remote API embedding provider (OpenAI-compatible).
pub struct RemoteEmbeddingProvider {
    model_name: String,
    dimension: usize,
    endpoint: String,
    api_key: String,
    client: reqwest::Client,
}

impl RemoteEmbeddingProvider {
    pub fn new(model_name: &str, dimension: usize, endpoint: &str, api_key: &str) -> Self {
        Self {
            model_name: model_name.to_string(),
            dimension,
            endpoint: endpoint.to_string(),
            api_key: api_key.to_string(),
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl EmbeddingProvider for RemoteEmbeddingProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        // TODO: Implement OpenAI-compatible API call
        // For now, return dummy embeddings
        Ok(texts.iter()
            .map(|_| vec![0.0; self.dimension])
            .collect())
    }
    
    fn dimension(&self) -> usize {
        self.dimension
    }
    
    fn model_name(&self) -> &str {
        &self.model_name
    }
}

/// Factory for creating embedding providers from config.
pub fn create_embedding_provider(config: &crate::mcp_file_discovery::config::EmbeddingConfig) -> Result<Arc<dyn EmbeddingProvider>> {
    if config.model.starts_with("local:") {
        let model_name = &config.model[6..];
        Ok(Arc::new(LocalEmbeddingProvider::new(model_name, config.dimensions)?))
    } else if config.model.starts_with("remote:") {
        let endpoint = &config.model[7..];
        // API key would come from env var
        let api_key = std::env::var("OPENAI_API_KEY").unwrap_or_default();
        Ok(Arc::new(RemoteEmbeddingProvider::new(
            "remote-model",
            config.dimensions,
            endpoint,
            &api_key,
        )))
    } else {
        Err(anyhow::anyhow!(
            "Unknown embedding model type: {}. Use 'local:model-name' or 'remote:url'",
            config.model
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_local_embedding_provider() {
        let provider = LocalEmbeddingProvider::new("test-model", 384).unwrap();
        let texts = vec!["hello".to_string(), "world".to_string()];
        let embeddings = provider.embed(&texts).await.unwrap();
        assert_eq!(embeddings.len(), 2);
        assert_eq!(embeddings[0].len(), 384);
    }
}