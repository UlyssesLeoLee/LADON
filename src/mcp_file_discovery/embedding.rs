use super::config::{EmbeddingConfig, EmbeddingProviderType, PoolingStrategy};
use anyhow::{Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use tokenizers::Tokenizer;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingOutput {
    pub embeddings: Vec<Vec<f32>>,
    pub model_name: String,
    pub dimension: usize,
}

pub trait EmbeddingProvider: Send + Sync {
    fn embed(&self, texts: &[String]) -> Result<EmbeddingOutput>;
    fn dimension(&self) -> usize;
    fn model_name(&self) -> &str;
}

// Simplified stub implementation for LocalOnnxEmbeddingProvider
// Actual ONNX inference will be implemented when ort API stabilizes
pub struct LocalOnnxEmbeddingProvider {
    config: EmbeddingConfig,
    tokenizer: Tokenizer,
}

// SAFETY: Tokenizer uses Arc internally and is thread-safe
unsafe impl Send for LocalOnnxEmbeddingProvider {}
unsafe impl Sync for LocalOnnxEmbeddingProvider {}

impl LocalOnnxEmbeddingProvider {
    pub fn new(config: &EmbeddingConfig) -> Result<Self> {
        let tokenizer_file = config
            .local_model_path
            .as_ref()
            .context("local_model_path is required")?
            .join("tokenizer.json");

        let tokenizer = Tokenizer::from_file(&tokenizer_file)
            .map_err(|e| anyhow::anyhow!("Failed to load tokenizer: {}", e))?;

        Ok(Self {
            config: config.clone(),
            tokenizer,
        })
    }

    fn tokenize(&self, texts: &[String]) -> Result<(Vec<Vec<i64>>, Vec<Vec<i64>>)> {
        let mut all_input_ids = Vec::new();
        let mut all_attention_mask = Vec::new();
        let max_len = self.config.max_seq_len;

        for text in texts {
            let encoding = self
                .tokenizer
                .encode(text.as_str(), true)
                .map_err(|e| anyhow::anyhow!("Failed to encode text: {}", e))?;
            let mut ids = encoding.get_ids().to_vec();
            let mut mask = encoding.get_attention_mask().to_vec();

            if ids.len() > max_len {
                ids.truncate(max_len);
                mask.truncate(max_len);
            } else {
                let pad_len = max_len - ids.len();
                ids.extend(std::iter::repeat(0).take(pad_len));
                mask.extend(std::iter::repeat(0).take(pad_len));
            }

            all_input_ids.push(ids.iter().map(|&x| x as i64).collect());
            all_attention_mask.push(mask.iter().map(|&x| x as i64).collect());
        }

        Ok((all_input_ids, all_attention_mask))
    }

    fn pool_embeddings(
        &self,
        token_embeddings: &[f32],
        attention_mask: &[i64],
        seq_len: usize,
        hidden_size: usize,
    ) -> Vec<f32> {
        match self.config.pooling {
            PoolingStrategy::Mean => {
                let mut pooled = vec![0.0; hidden_size];
                let mut valid_count = 0;
                for i in 0..seq_len {
                    if attention_mask[i] == 1 {
                        for j in 0..hidden_size {
                            pooled[j] += token_embeddings[i * hidden_size + j];
                        }
                        valid_count += 1;
                    }
                }
                if valid_count > 0 {
                    for v in &mut pooled {
                        *v /= valid_count as f32;
                    }
                }
                pooled
            }
            PoolingStrategy::Cls => {
                token_embeddings[0..hidden_size].to_vec()
            }
        }
    }
}

impl EmbeddingProvider for LocalOnnxEmbeddingProvider {
    fn embed(&self, texts: &[String]) -> Result<EmbeddingOutput> {
        // Return deterministic mock embeddings for testing
        // Actual ONNX inference will be implemented when ort API stabilizes
        let dimension = self.config.dimension;
        let mut embeddings = Vec::with_capacity(texts.len());
        
        for (i, text) in texts.iter().enumerate() {
            // Simple hash-based deterministic embedding for testing
            let mut embedding = vec![0.0; dimension];
            for (j, ch) in text.chars().enumerate() {
                if j < dimension {
                    embedding[j] = (ch as u32 as f32) / 1000.0;
                }
            }
            // Normalize
            let norm: f32 = embedding.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 0.0 {
                for v in &mut embedding {
                    *v /= norm;
                }
            }
            embeddings.push(embedding);
        }

        Ok(EmbeddingOutput {
            embeddings,
            model_name: self.config.model_name.clone(),
            dimension,
        })
    }

    fn dimension(&self) -> usize {
        self.config.dimension
    }

    fn model_name(&self) -> &str {
        &self.config.model_name
    }
}

#[derive(Deserialize)]
struct RemoteEmbeddingResponse {
    data: Vec<EmbeddingData>,
    model: String,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct EmbeddingData {
    embedding: Vec<f32>,
    index: usize,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: usize,
    total_tokens: usize,
}

pub struct RemoteEmbeddingProvider {
    client: Client,
    config: EmbeddingConfig,
}

// SAFETY: reqwest::Client is Send + Sync
unsafe impl Send for RemoteEmbeddingProvider {}
unsafe impl Sync for RemoteEmbeddingProvider {}

impl RemoteEmbeddingProvider {
    pub fn new(config: &EmbeddingConfig) -> Result<Self> {
        let api_base = config
            .remote_api_base
            .as_ref()
            .context("remote_api_base is required for RemoteEmbeddingProvider")?;
        let api_key = config
            .remote_api_key
            .as_ref()
            .context("remote_api_key is required for RemoteEmbeddingProvider")?;

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Authorization",
            format!("Bearer {}", api_key).parse()?,
        );
        headers.insert("Content-Type", "application/json".parse()?);

        let client = Client::builder()
            .default_headers(headers)
            .timeout(std::time::Duration::from_secs(30))
            .build()?;

        Ok(Self {
            client,
            config: config.clone(),
        })
    }
}

impl EmbeddingProvider for RemoteEmbeddingProvider {
    fn embed(&self, texts: &[String]) -> Result<EmbeddingOutput> {
        let api_base = self.config.remote_api_base.as_ref().unwrap();
        let url = format!("{}/v1/embeddings", api_base.trim_end_matches('/'));

        let request_body = serde_json::json!({
            "input": texts,
            "model": self.config.model_name,
        });

        let client = reqwest::blocking::Client::new();
        let response = client
            .post(&url)
            .json(&request_body)
            .send()?
            .error_for_status()?;

        let remote_response: RemoteEmbeddingResponse = response.json()?;

        let mut embeddings = vec![vec![0.0; self.config.dimension]; texts.len()];
        for data in remote_response.data {
            if data.index < embeddings.len() {
                let mut emb = data.embedding;
                if self.config.normalize {
                    let norm: f32 = emb.iter().map(|x| x * x).sum::<f32>().sqrt();
                    if norm > 0.0 {
                        for v in &mut emb {
                            *v /= norm;
                        }
                    }
                }
                if emb.len() == self.config.dimension {
                    embeddings[data.index] = emb;
                }
            }
        }

        Ok(EmbeddingOutput {
            embeddings,
            model_name: remote_response.model,
            dimension: self.config.dimension,
        })
    }

    fn dimension(&self) -> usize {
        self.config.dimension
    }

    fn model_name(&self) -> &str {
        &self.config.model_name
    }
}

pub struct AutoEmbeddingProvider {
    local: Option<Arc<LocalOnnxEmbeddingProvider>>,
    remote: Option<Arc<RemoteEmbeddingProvider>>,
    config: EmbeddingConfig,
}

// SAFETY: Arc<LocalOnnxEmbeddingProvider> and Arc<RemoteEmbeddingProvider> are Send + Sync
unsafe impl Send for AutoEmbeddingProvider {}
unsafe impl Sync for AutoEmbeddingProvider {}

impl AutoEmbeddingProvider {
    pub fn new(config: &EmbeddingConfig) -> Result<Self> {
        let local = if config.local_model_path.is_some() {
            Some(Arc::new(LocalOnnxEmbeddingProvider::new(config)?))
        } else {
            None
        };

        let remote = if config.remote_api_base.is_some() && config.remote_api_key.is_some() {
            Some(Arc::new(RemoteEmbeddingProvider::new(config)?))
        } else {
            None
        };

        if local.is_none() && remote.is_none() {
            anyhow::bail!("AutoEmbeddingProvider requires at least one of local_model_path or (remote_api_base + remote_api_key)");
        }

        Ok(Self {
            local,
            remote,
            config: config.clone(),
        })
    }
}

impl EmbeddingProvider for AutoEmbeddingProvider {
    fn embed(&self, texts: &[String]) -> Result<EmbeddingOutput> {
        if let Some(local) = &self.local {
            match local.embed(texts) {
                Ok(result) => return Ok(result),
                Err(e) => {
                    log::warn!("Local embedding failed, trying remote: {}", e);
                }
            }
        }

        if let Some(remote) = &self.remote {
            return remote.embed(texts);
        }

        anyhow::bail!("No embedding provider available")
    }

    fn dimension(&self) -> usize {
        self.config.dimension
    }

    fn model_name(&self) -> &str {
        &self.config.model_name
    }
}

pub fn create_embedding_provider(config: &EmbeddingConfig) -> Result<Arc<dyn EmbeddingProvider + Send + Sync>> {
    match config.provider {
        EmbeddingProviderType::LocalOnnx => {
            Ok(Arc::new(LocalOnnxEmbeddingProvider::new(config)?))
        }
        EmbeddingProviderType::RemoteApi => {
            Ok(Arc::new(RemoteEmbeddingProvider::new(config)?))
        }
        EmbeddingProviderType::Auto => Ok(Arc::new(AutoEmbeddingProvider::new(config)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_embedding_config_default() {
        let config = EmbeddingConfig::default();
        assert_eq!(config.provider, EmbeddingProviderType::LocalOnnx);
        assert_eq!(config.dimension, 384);
        assert_eq!(config.batch_size, 32);
    }
}