use super::config::{RerankerConfig, RerankerProviderType};
use super::search::SearchResult;
use anyhow::{Context, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankOutput {
    pub scores: Vec<f32>,
    pub model_name: String,
}

/// `rerank` blocks (ONNX inference or a blocking HTTP call); async code must call it on the
/// blocking pool, as [`rerank_search_results`] does.
pub trait Reranker: Send + Sync {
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
    use crate::mcp_file_discovery::embedding::build_session;
    use ndarray::Array2;
    use ort::session::Session;
    use ort::value::Tensor;
    use ort::inputs;
    use tokenizers::Tokenizer;
    use std::sync::Mutex;

    pub struct LocalCrossEncoderReranker {
        // `Session::run` takes `&mut self`; the mutex makes the reranker `Sync`.
        session: Mutex<Session>,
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

            let session = build_session(&model_file)?;

            let tokenizer = Tokenizer::from_file(&tokenizer_file)
                .map_err(|e| anyhow::anyhow!("Failed to load tokenizer from {:?}: {}", tokenizer_file, e))?;

            Ok(Self {
                session: Mutex::new(session),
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
                    ids.extend(std::iter::repeat_n(0, pad_len));
                    mask.extend(std::iter::repeat_n(0, pad_len));
                }

                all_input_ids.push(ids.iter().map(|&x| x as i64).collect());
                all_attention_mask.push(mask.iter().map(|&x| x as i64).collect());
            }

            Ok((all_input_ids, all_attention_mask))
        }
    }

    impl Reranker for LocalCrossEncoderReranker {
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

            // Run inference with ort 2.0 API (mutable session behind the mutex)
            let (row_len, logits) = {
                let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
                let outputs = session.run(inputs![
                    "input_ids" => input_ids_tensor.view(),
                    "attention_mask" => attention_mask_tensor.view()
                ])?;

                // Extract tensor data before dropping outputs (which holds reference to session)
                let (shape, logits_slice) = outputs[0].try_extract_tensor::<f32>()
                    .context("logits output not found")?;
                // Logits are [batch] or [batch, labels]; the first label is the relevance score.
                let row_len = shape.get(1).copied().unwrap_or(1).max(1) as usize;
                (row_len, logits_slice.to_vec())
                // outputs and the session guard are dropped here
            };

            let scores: Vec<f32> = logits
                .chunks(row_len)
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
        // `Session::run` takes `&mut self`; the mutex makes the reranker `Sync`.
        session: Mutex<Session>,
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

            let session = build_session(&model_file)?;

            let tokenizer = Tokenizer::from_file(&tokenizer_file)
                .map_err(|e| anyhow::anyhow!("Failed to load tokenizer from {:?}: {}", tokenizer_file, e))?;

            Ok(Self {
                session: Mutex::new(session),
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
                    ids.extend(std::iter::repeat_n(0, pad_len));
                    mask.extend(std::iter::repeat_n(0, pad_len));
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

            // Run inference with ort 2.0 API (mutable session behind the mutex)
            let (row_len, logits) = {
                let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
                let outputs = session.run(inputs![
                    "input_ids" => input_ids_tensor.view(),
                    "attention_mask" => attention_mask_tensor.view()
                ])?;

                // Extract tensor data before dropping outputs (which holds reference to session)
                let (shape, logits_slice) = outputs[0].try_extract_tensor::<f32>()
                    .context("logits output not found")?;
                // Logits are [batch] or [batch, labels]; the first label is the relevance score.
                let row_len = shape.get(1).copied().unwrap_or(1).max(1) as usize;
                (row_len, logits_slice.to_vec())
                // outputs and the session guard are dropped here
            };

            let scores: Vec<f32> = logits
                .chunks(row_len)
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

pub struct LlmReranker {
    // Built on first use: a blocking client must not be created on an async worker thread,
    // and `rerank` only ever runs on the blocking pool (see `rerank_search_results`).
    client: OnceLock<Client>,
    headers: reqwest::header::HeaderMap,
    api_base: String,
    config: RerankerConfig,
}

impl LlmReranker {
    pub fn new(config: &RerankerConfig) -> Result<Self> {
        let api_base = config
            .remote_api_base
            .as_ref()
            .context("remote_api_base is required for LlmReranker")?;
        let api_key = config
            .remote_api_key
            .as_ref()
            .context("remote_api_key is required for LlmReranker")?;

        let mut headers = reqwest::header::HeaderMap::new();
        let mut auth: reqwest::header::HeaderValue = format!("Bearer {}", api_key).parse()?;
        auth.set_sensitive(true);
        headers.insert(reqwest::header::AUTHORIZATION, auth);
        headers.insert(reqwest::header::CONTENT_TYPE, "application/json".parse()?);

        Ok(Self {
            client: OnceLock::new(),
            headers,
            api_base: api_base.clone(),
            config: config.clone(),
        })
    }

    fn client(&self) -> Result<&Client> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let client = Client::builder()
            .default_headers(self.headers.clone())
            .timeout(std::time::Duration::from_secs(60))
            .build()?;
        Ok(self.client.get_or_init(|| client))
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

        let url = format!("{}/v1/chat/completions", self.api_base.trim_end_matches('/'));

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
            .client()?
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

pub fn create_reranker(config: &RerankerConfig) -> Result<Arc<dyn Reranker>> {
    match config.provider {
        #[cfg(feature = "onnx")]
        RerankerProviderType::LocalCrossEncoder => {
            Ok(Arc::new(LocalCrossEncoderReranker::new(config)?))
        }
        #[cfg(not(feature = "onnx"))]
        RerankerProviderType::LocalCrossEncoder => {
            Ok(Arc::new(DisabledReranker::new(config)?))
        }
        RerankerProviderType::LlmBased => {
            Ok(Arc::new(LlmReranker::new(config)?))
        }
        #[cfg(feature = "onnx")]
        RerankerProviderType::Custom => {
            Ok(Arc::new(CustomReranker::new(config)?))
        }
        #[cfg(not(feature = "onnx"))]
        RerankerProviderType::Custom => {
            Ok(Arc::new(DisabledReranker::new(config)?))
        }
    }
}

/// Reranks the first `top_k` results in place. The blocking `rerank` call runs on tokio's
/// blocking pool so the calling task's runtime thread is never blocked.
pub async fn rerank_search_results(
    reranker: Arc<dyn Reranker>,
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

    let query_owned = query.to_string();
    let output = tokio::task::spawn_blocking(move || reranker.rerank(&query_owned, &documents))
        .await
        .map_err(|e| anyhow::anyhow!("rerank task failed: {}", e))??;

    for (i, result) in results.iter_mut().enumerate() {
        if i < output.scores.len() {
            result.combined_score = (result.combined_score + output.scores[i]) / 2.0;
        }
    }

    results[..rerank_count].sort_by(|a, b| b.combined_score.total_cmp(&a.combined_score));

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_file_discovery::config::RerankerConfig;

    struct FixedReranker(Vec<f32>);

    impl Reranker for FixedReranker {
        fn rerank(&self, _query: &str, _documents: &[String]) -> Result<RerankOutput> {
            Ok(RerankOutput { scores: self.0.clone(), model_name: "fixed".to_string() })
        }

        fn model_name(&self) -> &str {
            "fixed"
        }
    }

    fn result(file_id: &str, score: f32) -> SearchResult {
        SearchResult {
            file_id: file_id.to_string(),
            file_path: format!("{}.rs", file_id),
            chunk_index: 0,
            content: file_id.to_string(),
            start_line: 1,
            end_line: 1,
            semantic_score: None,
            lexical_score: None,
            combined_score: score,
            language: None,
        }
    }

    // A NaN score must not panic the sort (it used `partial_cmp().unwrap()`), and the call
    // must not block a current-thread runtime.
    #[tokio::test(flavor = "current_thread")]
    async fn rerank_tolerates_nan_scores() {
        let reranker: Arc<dyn Reranker> = Arc::new(FixedReranker(vec![f32::NAN, 1.0, 0.0]));
        let mut results = vec![result("a", 0.5), result("b", 0.5), result("c", 0.5)];
        rerank_search_results(reranker, "q", &mut results, 3).await.unwrap();
        assert_eq!(results.len(), 3);
        let b = results.iter().position(|r| r.file_id == "b").unwrap();
        let c = results.iter().position(|r| r.file_id == "c").unwrap();
        assert!(b < c);
    }

    #[test]
    fn test_reranker_config_default() {
        let config = RerankerConfig::default();
        assert_eq!(config.provider, RerankerProviderType::LocalCrossEncoder);
        assert_eq!(config.model_name, "bge-reranker-base");
        assert_eq!(config.max_seq_len, 512);
    }
}
