use super::config::{RerankerConfig, RerankerProviderType};
use super::search::SearchResult;
use anyhow::{Context, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankOutput {
    pub scores: Vec<f32>,
    pub model_name: String,
}

pub trait Reranker {
    fn rerank(&self, query: &str, documents: &[String]) -> Result<RerankOutput>;
    fn model_name(&self) -> &str;
}

// Fallback provider that returns an error when ONNX is not enabled
pub struct DisabledReranker {
    config: RerankerConfig,
}

impl DisabledReranker {
    pub fn new(_config: &RerankerConfig) -> Result<Self> {
        anyhow::bail!(
            "ONNX reranker is disabled. Enable the 'onnx' feature to use LocalCrossEncoderReranker."
        );
    }
}

impl Reranker for DisabledReranker {
    fn rerank(&self, _query: &str, _documents: &[String]) -> Result<RerankOutput> {
        anyhow::bail!("ONNX reranker is disabled. Enable the 'onnx' feature.");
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

    pub struct LocalCrossEncoderReranker {
        session: RefCell<Session>,
        tokenizer: Tokenizer,
        config: RerankerConfig,
    }

    impl LocalCrossEncoderReranker {
        pub fn new(config: &RerankerConfig) -> Result<Self> {
            let model_path = config
                .local_model_path
                .as_ref()
                .context("local_model_path is required for LocalCrossEncoderReranker")?;

            let model_file = model_path.join("model.onnx");
            let tokenizer_file = model_path.join("tokenizer.json");

            // Create ONNX Runtime environment
            let env = Environment::builder()
                .with_name("ladon-reranker")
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

        fn tokenize_pairs(&self, query: &str, documents: &[String]) -> Result<(Vec<Vec<i64>>, Vec<Vec<i64>>)> {
            let mut all_input_ids = Vec::new();
            let mut all_attention_mask = Vec::new();
            let max_len = self.config.max_seq_len;

            for doc in documents {
                let text = format!("{} [SEP] {}", query, doc);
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
    }

    impl Reranker for LocalCrossEncoderReranker {
        fn rerank(&mut self, query: &str, documents: &[String]) -> Result<RerankOutput> {
            if documents.is_empty() {
                return Ok(RerankOutput {
                    scores: Vec::new(),
                    model_name: self.config.model_name.clone(),
                });
            }

            let (input_ids, attention_mask) = self.tokenize_pairs(query, documents)?;
            let batch_size = documents.len();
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
            let logits = {
                let mut session = self.session.borrow_mut();
                let outputs = session.run(inputs![
                    "input_ids" => input_ids_tensor.view(),
                    "attention_mask" => attention_mask_tensor.view()
                ])?;

                // Extract tensor data before dropping outputs (which holds reference to session)
                let logits_value = outputs[0].try_extract_tensor::<f32>()
                    .context("logits output not found")?;
                let (shape, logits_slice) = logits_value;
                let logits: Vec<f32> = logits_slice.to_vec();
                // outputs and RefCell borrow are dropped here
                logits
            };

            let scores: Vec<f32> = logits
                .chunks(shape[1] as usize)
                .map(|row| row[0])
                .collect();

            Ok(RerankOutput {
                scores,
                model_name: self.config.model_name.clone(),
            })
        }

        fn model_name(&self) -> &str {
            &self.config.model_name
        }
    }

    pub struct CustomReranker {
        session: RefCell<Session>,
        tokenizer: Tokenizer,
        config: RerankerConfig,
    }

    impl CustomReranker {
        pub fn new(config: &RerankerConfig) -> Result<Self> {
            let model_path = config
                .local_model_path
                .as_ref()
                .context("local_model_path is required for CustomReranker")?;

            let model_file = model_path.join("model.onnx");
            let tokenizer_file = model_path.join("tokenizer.json");

            // Create ONNX Runtime environment
            let env = Environment::builder()
                .with_name("ladon-custom-reranker")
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

        fn tokenize_pairs(&self, query: &str, documents: &[String]) -> Result<(Vec<Vec<i64>>, Vec<Vec<i64>>)> {
            let mut all_input_ids = Vec::new();
            let mut all_attention_mask = Vec::new();
            let max_len = self.config.max_seq_len;

            for doc in documents {
                let text = format!("{} [SEP] {}", query, doc);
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
    }

    impl Reranker for CustomReranker {
        fn rerank(&self, query: &str, documents: &[String]) -> Result<RerankOutput> {
            if documents.is_empty() {
                return Ok(RerankOutput {
                    scores: Vec::new(),
                    model_name: self.config.model_name.clone(),
                });
            }

            let (input_ids, attention_mask) = self.tokenize_pairs(query, documents)?;
            let batch_size = documents.len();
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
            let logits = {
                let mut session = self.session.borrow_mut();
                let outputs = session.run(inputs![
                    "input_ids" => input_ids_tensor.view(),
                    "attention_mask" => attention_mask_tensor.view()
                ])?;

                // Extract tensor data before dropping outputs (which holds reference to session)
                let logits_value = outputs[0].try_extract_tensor::<f32>()
                    .context("logits output not found")?;
                let (shape, logits_slice) = logits_value;
                let logits: Vec<f32> = logits_slice.to_vec();
                // outputs and RefCell borrow are dropped here
                logits
            };

            let scores: Vec<f32> = logits
                .chunks(shape[1] as usize)
                .map(|row| row[0])
                .collect();

            Ok(RerankOutput {
                scores,
                model_name: self.config.model_name.clone(),
            })
        }

        fn model_name(&self) -> &str {
            &self.config.model_name
        }
    }
}

#[cfg(feature = "onnx")]
pub use onnx_impl::{LocalCrossEncoderReranker, CustomReranker};

#[derive(Deserialize)]
struct RemoteRerankResponse {
    scores: Vec<f32>,
    model: String,
}

pub struct LlmReranker {
    client: Client,
    config: RerankerConfig,
}

impl LlmReranker {
    pub fn new(config: &RerankerConfig) -> Result<Self> {
        let _api_base = config
            .remote_api_base
            .as_ref()
            .context("remote_api_base is required for LlmReranker")?;
        let api_key = config
            .remote_api_key
            .as_ref()
            .context("remote_api_key is required for LlmReranker")?;

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Authorization",
            format!("Bearer {}", api_key).parse()?,
        );
        headers.insert("Content-Type", "application/json".parse()?);

        let client = Client::builder()
            .default_headers(headers)
            .timeout(std::time::Duration::from_secs(60))
            .build()?;

        Ok(Self {
            client,
            config: config.clone(),
        })
    }

    fn build_prompt(&self, query: &str, documents: &[String]) -> String {
        let mut prompt = format!("Rank the following documents by relevance to the query.\n\nQuery: {}\n\nDocuments:\n", query);
        for (i, doc) in documents.iter().enumerate() {
            prompt.push_str(&format!("{}. {}\n", i + 1, doc.chars().take(500).collect::<String>()));
        }
        prompt.push_str("\nReturn a JSON array of relevance scores (0-1) for each document in order.");
        prompt
    }
}

impl Reranker for LlmReranker {
    fn rerank(&self, query: &str, documents: &[String]) -> Result<RerankOutput> {
        if documents.is_empty() {
            return Ok(RerankOutput {
                scores: Vec::new(),
                model_name: self.config.model_name.clone(),
            });
        }

        let api_base = self.config.remote_api_base.as_ref().unwrap();
        let url = format!("{}/v1/chat/completions", api_base.trim_end_matches('/'));

        let prompt = self.build_prompt(query, documents);

        let request_body = serde_json::json!({
            "model": self.config.model_name,
            "messages": [
                {"role": "system", "content": "You are a relevance ranking system. Output only a JSON array of scores."},
                {"role": "user", "content": prompt}
            ],
            "temperature": 0.0,
            "max_tokens": 100,
        });

        let response = self
            .client
            .post(&url)
            .json(&request_body)
            .send()?
            .error_for_status()?;

        let response_json: serde_json::Value = response.json()?;

        let content = response_json["choices"][0]["message"]["content"]
            .as_str()
            .context("No content in response")?;

        let scores: Vec<f32> = serde_json::from_str(content)
            .context("Failed to parse scores from LLM response")?;

        Ok(RerankOutput {
            scores,
            model_name: self.config.model_name.clone(),
        })
    }

    fn model_name(&self) -> &str {
        &self.config.model_name
    }
}

pub fn create_reranker(config: &RerankerConfig) -> Result<Box<dyn Reranker>> {
    match config.provider {
        #[cfg(feature = "onnx")]
        RerankerProviderType::LocalCrossEncoder => {
            Ok(Box::new(LocalCrossEncoderReranker::new(config)?))
        }
        #[cfg(not(feature = "onnx"))]
        RerankerProviderType::LocalCrossEncoder => {
            Ok(Box::new(DisabledReranker::new(config)?))
        }
        RerankerProviderType::LlmBased => {
            Ok(Box::new(LlmReranker::new(config)?))
        }
        #[cfg(feature = "onnx")]
        RerankerProviderType::Custom => {
            Ok(Box::new(CustomReranker::new(config)?))
        }
        #[cfg(not(feature = "onnx"))]
        RerankerProviderType::Custom => {
            Ok(Box::new(DisabledReranker::new(config)?))
        }
    }
}

pub async fn rerank_search_results(
    reranker: &dyn Reranker,
    query: &str,
    results: &mut [SearchResult],
    top_k: usize,
) -> Result<()> {
    if results.is_empty() {
        return Ok(());
    }

    let rerank_count = top_k.min(results.len());
    let to_rerank = &results[..rerank_count];
    let documents: Vec<String> = to_rerank.iter().map(|r| r.content.clone()).collect();

    let output = reranker.rerank(query, &documents)?;

    for (i, result) in results.iter_mut().enumerate() {
        if i < output.scores.len() {
            result.combined_score = (result.combined_score + output.scores[i]) / 2.0;
        }
    }

    results[..rerank_count].sort_by(|a, b| b.combined_score.partial_cmp(&a.combined_score).unwrap());

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_file_discovery::config::RerankerConfig;

    #[test]
    fn test_reranker_config_default() {
        let config = RerankerConfig::default();
        assert_eq!(config.provider, RerankerProviderType::LocalCrossEncoder);
        assert_eq!(config.model_name, "bge-reranker-base");
        assert_eq!(config.max_seq_len, 512);
    }
}
