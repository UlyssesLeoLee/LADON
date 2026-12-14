use super::config::{EmbeddingConfig, EmbeddingProviderType, PoolingStrategy};
use anyhow::{Context, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingOutput {
    pub embeddings: Vec<Vec<f32>>,
    pub model_name: String,
    pub dimension: usize,
}

pub trait EmbeddingProvider {
    fn embed(&self, texts: &[String]) -> Result<EmbeddingOutput>;
    fn dimension(&self) -> usize;
    fn model_name(&self) -> &str;
}

// Fallback provider that returns an error when ONNX is not enabled
pub struct DisabledEmbeddingProvider {
    config: EmbeddingConfig,
}

impl DisabledEmbeddingProvider {
    pub fn new(_config: &EmbeddingConfig) -> Result<Self> {
        anyhow::bail!(
            "ONNX embedding is disabled. Enable the 'onnx' feature to use LocalOnnxEmbeddingProvider."
        );
    }
}

impl EmbeddingProvider for DisabledEmbeddingProvider {
    fn embed(&self, _texts: &[String]) -> Result<EmbeddingOutput> {
        anyhow::bail!("ONNX embedding is disabled. Enable the 'onnx' feature.");
    }

    fn dimension(&self) -> usize {
        self.config.dimension
    }

    fn model_name(&self) -> &str {
        &self.config.model_name
    }
}

#[cfg(feature = "onnx")]
mod onnx_impl {
    use super::*;
    use ndarray::Array2;
    use ort::session::{Session, SessionBuilder, GraphOptimizationLevel, Environment};
    use ort::value::Tensor;
    use ort::inputs;
    use tokenizers::Tokenizer;
    use std::cell::RefCell;

    pub struct LocalOnnxEmbeddingProvider {
        session: RefCell<Session>,
        tokenizer: Tokenizer,
        config: EmbeddingConfig,
    }

    impl LocalOnnxEmbeddingProvider {
        pub fn new(config: &EmbeddingConfig) -> Result<Self> {
            let model_path = config
                .local_model_path
                .as_ref()
                .context("local_model_path is required for LocalOnnxEmbeddingProvider")?;

            let model_file = model_path.join("model.onnx");
            let tokenizer_file = model_path.join("tokenizer.json");

            // Create ONNX Runtime environment
            let env = Environment::builder()
                .with_name("ladon-embedding")
                .build()?;

            let session = Session::builder(&env)?
                .with_optimization_level(GraphOptimizationLevel::Level3)?
                .with_intra_threads(num_cpus::get())?
                .commit_from_file(&model_file)
                .with_context(|| format!("Failed to load ONNX model from {:?}", model_file))?;

            let tokenizer = Tokenizer::from_file(&tokenizer_file)
                .map_err(|e| anyhow::anyhow!("Failed to load tokenizer from {:?}: {}", tokenizer_file, e))?;

            Ok(Self {
                session: RefCell::new(session),
                tokenizer,
                config: config.clone(),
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
            let (input_ids, attention_mask) = self.tokenize(texts)?;
            let batch_size = texts.len();
            let seq_len = self.config.max_seq_len;

            let input_ids_flat: Vec<i64> = input_ids.iter().flatten().copied().collect();
            let attention_mask_flat: Vec<i64> = attention_mask.iter().flatten().copied().collect();

            let input_ids_array = Array2::from_shape_vec(
                (batch_size, seq_len),
                input_ids_flat,
            )?;
            let attention_mask_array = Array2::from_shape_vec(
                (batch_size, seq_len),
                attention_mask_flat,
            )?;

            // Create tensors for ort 2.0
            let input_ids_tensor = Tensor::from_array(input_ids_array)?;
            let attention_mask_tensor = Tensor::from_array(attention_mask_array)?;

            // Run inference with ort 2.0 API (mutable session via RefCell)
            let token_embeddings = {
                let mut session = self.session.borrow_mut();
                let outputs = session.run(inputs![
                    "input_ids" => input_ids_tensor.view(),
                    "attention_mask" => attention_mask_tensor.view()
                ])?;

                // Extract tensor data before dropping outputs (which holds reference to session)
                let token_embeddings_value = outputs[0].try_extract_tensor::<f32>()
                    .context("last_hidden_state output not found")?;
                let (_shape, token_embeddings_slice) = token_embeddings_value;
                let token_embeddings: Vec<f32> = token_embeddings_slice.to_vec();
                // outputs and RefCell borrow are dropped here
                token_embeddings
            };

            let hidden_size = self.config.dimension;
            let mut embeddings = Vec::with_capacity(batch_size);

            for i in 0..batch_size {
                let start = i * seq_len * hidden_size;
                let end = start + seq_len * hidden_size;
                let token_emb = &token_embeddings[start..end];
                let mask = &attention_mask[i];
                let pooled = self.pool_embeddings(token_emb, mask, seq_len, hidden_size);

                let embedding = if self.config.normalize {
                    let norm: f32 = pooled.iter().map(|x| x * x).sum::<f32>().sqrt();
                    if norm > 0.0 {
                        pooled.iter().map(|x| x / norm).collect()
                    } else {
                        pooled
                    }
                } else {
                    pooled
                };
                embeddings.push(embedding);
            }

            Ok(EmbeddingOutput {
                embeddings,
                model_name: self.config.model_name.clone(),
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
}

#[cfg(feature = "onnx")]
pub use onnx_impl::LocalOnnxEmbeddingProvider;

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

impl RemoteEmbeddingProvider {
    pub fn new(config: &EmbeddingConfig) -> Result<Self> {
        let _api_base = config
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

        let response = self
            .client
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
    #[cfg(feature = "onnx")]
    local: Option<Arc<LocalOnnxEmbeddingProvider>>,
    #[cfg(not(feature = "onnx"))]
    local: Option<Arc<DisabledEmbeddingProvider>>,
    remote: Option<Arc<RemoteEmbeddingProvider>>,
    config: EmbeddingConfig,
}

impl AutoEmbeddingProvider {
    pub fn new(config: &EmbeddingConfig) -> Result<Self> {
        #[cfg(feature = "onnx")]
        let local = if config.local_model_path.is_some() {
            Some(Arc::new(LocalOnnxEmbeddingProvider::new(config)?))
        } else {
            None
        };

        #[cfg(not(feature = "onnx"))]
        let local = if config.local_model_path.is_some() {
            Some(Arc::new(DisabledEmbeddingProvider::new(config)?))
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

pub fn create_embedding_provider(config: &EmbeddingConfig) -> Result<Box<dyn EmbeddingProvider>> {
    match config.provider {
        #[cfg(feature = "onnx")]
        EmbeddingProviderType::LocalOnnx => {
            Ok(Box::new(LocalOnnxEmbeddingProvider::new(config)?))
        }
        #[cfg(not(feature = "onnx"))]
        EmbeddingProviderType::LocalOnnx => {
            Ok(Box::new(DisabledEmbeddingProvider::new(config)?))
        }
        EmbeddingProviderType::RemoteApi => {
            Ok(Box::new(RemoteEmbeddingProvider::new(config)?))
        }
        EmbeddingProviderType::Auto => Ok(Box::new(AutoEmbeddingProvider::new(config)?)),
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
