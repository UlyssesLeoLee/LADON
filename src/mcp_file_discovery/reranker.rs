use super::config::{RerankerConfig, RerankerProviderType};
use super::search::SearchResult;
use anyhow::{Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use tokenizers::Tokenizer;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankOutput {
    pub scores: Vec<f32>,
    pub model_name: String,
}

pub trait Reranker: Send + Sync {
    fn rerank(&self, query: &str, documents: &[String]) -> Result<RerankOutput>;
    fn model_name(&self) -> &str;
}

// Simplified stub implementation for LocalCrossEncoderReranker
// Actual ONNX inference will be implemented when ort API stabilizes
pub struct LocalCrossEncoderReranker {
    config: RerankerConfig,
    tokenizer: Tokenizer,
}

// SAFETY: Tokenizer uses Arc internally and is thread-safe
unsafe impl Send for LocalCrossEncoderReranker {}
unsafe impl Sync for LocalCrossEncoderReranker {}

impl LocalCrossEncoderReranker {
    pub fn new(config: &RerankerConfig) -> Result<Self> {
        let tokenizer_file = config
            .local_model_path
            .as_ref()
            .context("local_model_path is required for LocalCrossEncoderReranker")?
            .join("tokenizer.json");

        let tokenizer = Tokenizer::from_file(&tokenizer_file)
            .map_err(|e| anyhow::anyhow!("Failed to load tokenizer: {}", e))?;

        Ok(Self {
            config: config.clone(),
            tokenizer,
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
    fn rerank(&self, query: &str, documents: &[String]) -> Result<RerankOutput> {
        if documents.is_empty() {
            return Ok(RerankOutput {
                scores: Vec::new(),
                model_name: self.config.model_name.clone(),
            });
        }

        // Return deterministic mock scores for testing
        // Actual ONNX inference will be implemented when ort API stabilizes
        let scores: Vec<f32> = documents
            .iter()
            .enumerate()
            .map(|(i, doc)| {
                // Simple heuristic: shorter docs and docs with query terms get higher scores
                let query_terms: Vec<&str> = query.split_whitespace().collect();
                let mut score = 1.0 / (1.0 + doc.len() as f32 / 100.0);
                for term in query_terms {
                    if doc.to_lowercase().contains(&term.to_lowercase()) {
                        score += 0.1;
                    }
                }
                score.min(1.0) - (i as f32 * 0.01)
            })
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

#[derive(Deserialize)]
struct RemoteRerankResponse {
    scores: Vec<f32>,
    model: String,
}

pub struct LlmReranker {
    client: Client,
    config: RerankerConfig,
}

// SAFETY: reqwest::Client is Send + Sync
unsafe impl Send for LlmReranker {}
unsafe impl Sync for LlmReranker {}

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

        let client = reqwest::blocking::Client::new();
        let response = client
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

pub struct CustomReranker {
    config: RerankerConfig,
    tokenizer: Tokenizer,
}

// SAFETY: Tokenizer uses Arc internally and is thread-safe
unsafe impl Send for CustomReranker {}
unsafe impl Sync for CustomReranker {}

impl CustomReranker {
    pub fn new(config: &RerankerConfig) -> Result<Self> {
        let tokenizer_file = config
            .local_model_path
            .as_ref()
            .context("local_model_path is required for CustomReranker")?
            .join("tokenizer.json");

        let tokenizer = Tokenizer::from_file(&tokenizer_file)
            .map_err(|e| anyhow::anyhow!("Failed to load tokenizer: {}", e))?;

        Ok(Self {
            config: config.clone(),
            tokenizer,
        })
    }
}

impl Reranker for CustomReranker {
    fn rerank(&self, query: &str, documents: &[String]) -> Result<RerankOutput> {
        // Delegate to LocalCrossEncoderReranker logic
        let reranker = LocalCrossEncoderReranker {
            config: self.config.clone(),
            tokenizer: self.tokenizer.clone(),
        };
        reranker.rerank(query, documents)
    }

    fn model_name(&self) -> &str {
        &self.config.model_name
    }
}

pub fn create_reranker(config: &RerankerConfig) -> Result<Box<dyn Reranker + Send>> {
    match config.provider {
        RerankerProviderType::LocalCrossEncoder => {
            Ok(Box::new(LocalCrossEncoderReranker::new(config)?))
        }
        RerankerProviderType::LlmBased => {
            Ok(Box::new(LlmReranker::new(config)?))
        }
        RerankerProviderType::Custom => {
            Ok(Box::new(CustomReranker::new(config)?))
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
    use crate::config::RerankerConfig;

    #[test]
    fn test_reranker_config_default() {
        let config = RerankerConfig::default();
        assert_eq!(config.provider, RerankerProviderType::LocalCrossEncoder);
        assert_eq!(config.model_name, "bge-reranker-base");
        assert_eq!(config.max_seq_len, 512);
    }
}