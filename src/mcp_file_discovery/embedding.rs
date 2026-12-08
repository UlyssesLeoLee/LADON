//! Embedding generation for file content.

use std::path::Path;
use std::sync::Arc;
use anyhow::{anyhow, Context, Result};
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

/// Configuration for local ONNX embedding models.
#[derive(Debug, Clone)]
pub struct LocalModelConfig {
    /// Model identifier (e.g., "BAAI/bge-small-en-v1.5", "intfloat/e5-small-v2")
    pub model_id: String,
    /// Embedding dimension
    pub dimension: usize,
    /// Local path to model directory (if already downloaded)
    pub local_path: Option<String>,
    /// Pooling strategy: "mean" or "cls"
    pub pooling: PoolingStrategy,
    /// Maximum sequence length
    pub max_length: usize,
    /// Batch size for inference
    pub batch_size: usize,
    /// Whether to normalize embeddings
    pub normalize: bool,
}

/// Pooling strategy for transformer outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolingStrategy {
    Mean,
    Cls,
}

impl Default for LocalModelConfig {
    fn default() -> Self {
        Self {
            model_id: "BAAI/bge-small-en-v1.5".to_string(),
            dimension: 384,
            local_path: None,
            pooling: PoolingStrategy::Mean,
            max_length: 512,
            batch_size: 32,
            normalize: true,
        }
    }
}

/// Known model configurations with their expected dimensions.
pub fn known_model_config(model_id: &str) -> Option<LocalModelConfig> {
    match model_id {
        "BAAI/bge-small-en-v1.5" | "bge-small-en-v1.5" => Some(LocalModelConfig {
            model_id: "BAAI/bge-small-en-v1.5".to_string(),
            dimension: 384,
            ..Default::default()
        }),
        "BAAI/bge-base-en-v1.5" | "bge-base-en-v1.5" => Some(LocalModelConfig {
            model_id: "BAAI/bge-base-en-v1.5".to_string(),
            dimension: 768,
            ..Default::default()
        }),
        "BAAI/bge-large-en-v1.5" | "bge-large-en-v1.5" => Some(LocalModelConfig {
            model_id: "BAAI/bge-large-en-v1.5".to_string(),
            dimension: 1024,
            ..Default::default()
        }),
        "intfloat/e5-small-v2" | "e5-small-v2" => Some(LocalModelConfig {
            model_id: "intfloat/e5-small-v2".to_string(),
            dimension: 384,
            pooling: PoolingStrategy::Mean,
            ..Default::default()
        }),
        "intfloat/e5-base-v2" | "e5-base-v2" => Some(LocalModelConfig {
            model_id: "intfloat/e5-base-v2".to_string(),
            dimension: 768,
            pooling: PoolingStrategy::Mean,
            ..Default::default()
        }),
        "intfloat/e5-large-v2" | "e5-large-v2" => Some(LocalModelConfig {
            model_id: "intfloat/e5-large-v2".to_string(),
            dimension: 1024,
            pooling: PoolingStrategy::Mean,
            ..Default::default()
        }),
        "sentence-transformers/all-MiniLM-L6-v2" | "all-MiniLM-L6-v2" => Some(LocalModelConfig {
            model_id: "sentence-transformers/all-MiniLM-L6-v2".to_string(),
            dimension: 384,
            ..Default::default()
        }),
        _ => None,
    }
}

/// Local ONNX embedding provider using sentence-transformer models.
/// 
/// This implementation uses the `ort` crate for ONNX Runtime inference
/// and `tokenizers` for text tokenization. The actual ONNX model must be
/// downloaded separately and placed in the cache directory or specified
/// via `local_path` in config.
pub struct LocalEmbeddingProvider {
    model_name: String,
    dimension: usize,
    // session: ort::Session,  // Disabled until ort API is stabilized
    // tokenizer: Tokenizer,
    config: LocalModelConfig,
}

impl LocalEmbeddingProvider {
    /// Create a new local embedding provider from a model configuration.
    pub fn new(config: LocalModelConfig) -> Result<Self> {
        // TODO: Re-enable when ort crate API is stable
        // For now, validate config and prepare for ONNX integration
        
        // Verify model files exist if local_path is provided
        if let Some(local_path) = &config.local_path {
            let model_path = Path::new(local_path);
            if !model_path.join("model.onnx").exists() {
                return Err(anyhow!("model.onnx not found in {}", local_path));
            }
            if !model_path.join("tokenizer.json").exists() {
                return Err(anyhow!("tokenizer.json not found in {}", local_path));
            }
        }

        Ok(Self {
            model_name: config.model_id.clone(),
            dimension: config.dimension,
            config,
        })
    }

    /// Generate embeddings for a batch of texts.
    /// 
    /// This is a placeholder implementation that returns deterministic
    /// pseudo-random embeddings based on text content. In production,
    /// this would run actual ONNX inference.
    pub async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        // Process in batches
        let mut all_embeddings = Vec::with_capacity(texts.len());

        for chunk in texts.chunks(self.config.batch_size) {
            let embeddings = Self::embed_chunk_static(chunk, self.dimension, &self.config).await?;
            all_embeddings.extend(embeddings);
        }

        Ok(all_embeddings)
    }

    /// Embed a single chunk of texts using deterministic hashing.
    /// This provides consistent embeddings for the same input text,
    /// which is useful for testing and development.
    async fn embed_chunk_static(
        texts: &[String], 
        dimension: usize,
        config: &LocalModelConfig,
    ) -> Result<Vec<Vec<f32>>> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut embeddings = Vec::with_capacity(texts.len());

        for text in texts {
            // Create a deterministic hash of the text
            let mut hasher = DefaultHasher::new();
            text.hash(&mut hasher);
            let seed = hasher.finish();

            // Generate deterministic "embedding" from hash
            let mut embedding = vec![0.0f32; dimension];
            let mut state = seed;
            
            for i in 0..dimension {
                // Simple LCG for deterministic pseudo-random values
                state = state.wrapping_mul(1103515245).wrapping_add(12345);
                let val = ((state >> 16) & 0x7FFF) as f32 / 32767.0;
                embedding[i] = (val - 0.5) * 2.0; // Range [-1, 1]
            }

            // Apply pooling simulation (no-op for this impl)
            match config.pooling {
                PoolingStrategy::Mean | PoolingStrategy::Cls => {}
            }

            // Normalize if configured
            if config.normalize {
                let norm: f32 = embedding.iter().map(|x| x * x).sum::<f32>().sqrt();
                if norm > 0.0 {
                    for v in &mut embedding {
                        *v /= norm;
                    }
                }
            }

            embeddings.push(embedding);
        }

        Ok(embeddings)
    }
}

#[async_trait]
impl EmbeddingProvider for LocalEmbeddingProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.embed_batch(texts).await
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
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        let request_body = serde_json::json!({
            "model": self.model_name,
            "input": texts,
            "encoding_format": "float"
        });

        let response = self.client
            .post(&self.endpoint)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .json(&request_body)
            .send()
            .await
            .context("Failed to send embedding request")?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!("Embedding API error {}: {}", status, error_text));
        }

        let response_json: serde_json::Value = response.json().await
            .context("Failed to parse embedding response")?;

        let embeddings = response_json["data"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Invalid response format: missing data array"))?
            .iter()
            .map(|item| {
                item["embedding"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("Invalid embedding format"))
                    .and_then(|arr| {
                        arr.iter()
                            .map(|v| v.as_f64().ok_or_else(|| anyhow::anyhow!("Non-float value in embedding")).map(|f| f as f32))
                            .collect::<Result<Vec<f32>>>()
                    })
            })
            .collect::<Result<Vec<Vec<f32>>>>()?;

        // Verify dimensions
        for emb in &embeddings {
            if emb.len() != self.dimension {
                return Err(anyhow::anyhow!(
                    "Embedding dimension mismatch: expected {}, got {}",
                    self.dimension,
                    emb.len()
                ));
            }
        }

        Ok(embeddings)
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
        let model_spec = &config.model[6..];
        
        // Check if it's a known model
        let model_config = known_model_config(model_spec)
            .ok_or_else(|| anyhow::anyhow!(
                "Unknown local model: {}. Known models: bge-small-en-v1.5, bge-base-en-v1.5, bge-large-en-v1.5, e5-small-v2, e5-base-v2, e5-large-v2, all-MiniLM-L6-v2",
                model_spec
            ))?;

        // Override with config values
        let mut final_config = model_config;
        final_config.dimension = config.dimensions;
        final_config.batch_size = config.batch_size.max(1);
        
        // Check for local_path in config (could be extended)
        
        Ok(Arc::new(LocalEmbeddingProvider::new(final_config)?))
    } else if config.model.starts_with("remote:") {
        let endpoint = &config.model[7..];
        let api_key = std::env::var("OPENAI_API_KEY").unwrap_or_default();
        if api_key.is_empty() {
            return Err(anyhow::anyhow!("OPENAI_API_KEY environment variable not set for remote embedding"));
        }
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
    async fn test_remote_embedding_provider_creation() {
        let provider = RemoteEmbeddingProvider::new(
            "test-model",
            384,
            "http://localhost:8000/v1/embeddings",
            "test-key",
        );
        assert_eq!(provider.dimension(), 384);
        assert_eq!(provider.model_name(), "test-model");
    }

    #[test]
    fn test_known_model_configs() {
        assert!(known_model_config("bge-small-en-v1.5").is_some());
        assert!(known_model_config("e5-small-v2").is_some());
        assert!(known_model_config("all-MiniLM-L6-v2").is_some());
        assert!(known_model_config("unknown-model").is_none());
    }

    #[test]
    fn test_pooling_strategy() {
        assert_eq!(PoolingStrategy::Mean as u8, 0);
        assert_eq!(PoolingStrategy::Cls as u8, 1);
    }

    #[tokio::test]
    async fn test_local_embedding_provider() {
        let config = LocalModelConfig {
            model_id: "test-model".to_string(),
            dimension: 384,
            ..Default::default()
        };
        let provider = LocalEmbeddingProvider::new(config).unwrap();
        let texts = vec!["hello".to_string(), "world".to_string()];
        let embeddings = provider.embed(&texts).await.unwrap();
        assert_eq!(embeddings.len(), 2);
        assert_eq!(embeddings[0].len(), 384);
        
        // Test determinism
        let embeddings2 = provider.embed(&texts).await.unwrap();
        assert_eq!(embeddings, embeddings2);
    }

    #[tokio::test]
    async fn test_embedding_determinism() {
        let config = LocalModelConfig {
            model_id: "test".to_string(),
            dimension: 128,
            ..Default::default()
        };
        let provider = LocalEmbeddingProvider::new(config).unwrap();
        
        let texts = vec!["same text".to_string()];
        let emb1 = provider.embed(&texts).await.unwrap();
        let emb2 = provider.embed(&texts).await.unwrap();
        assert_eq!(emb1, emb2);
        
        // Different texts should produce different embeddings
        let texts2 = vec!["different text".to_string()];
        let emb3 = provider.embed(&texts2).await.unwrap();
        assert_ne!(emb1, emb3);
    }
}