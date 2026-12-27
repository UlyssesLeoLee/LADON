use super::config::{LexicalIndexConfig, TokenizerType, VectorIndexConfig};
use anyhow::{Context, Result};
use hnsw_rs::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Read lock that survives poisoning: the maps hold plain data, so a panic in another
/// holder leaves them usable and must not cascade into every later search.
pub(crate) fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

/// Write lock that survives poisoning; see [`read_lock`].
pub(crate) fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorChunk {
    pub id: String,
    pub file_id: String,
    pub chunk_index: usize,
    pub embedding: Vec<f32>,
    pub content: String,
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LexicalChunk {
    pub id: String,
    pub file_id: String,
    pub chunk_index: usize,
    pub tokens: Vec<String>,
    pub content: String,
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
}

pub struct HnswIndex {
    index: Option<Hnsw<'static, f32, DistCosine>>,
    chunks: Arc<RwLock<HashMap<String, VectorChunk>>>,
    id_to_num: Arc<RwLock<HashMap<String, usize>>>,
    num_to_id: Arc<RwLock<Vec<String>>>,
    config: VectorIndexConfig,
    path: PathBuf,
    dimension: usize,
}

impl HnswIndex {
    pub fn new(config: VectorIndexConfig, path: PathBuf, dimension: usize) -> Result<Self> {
        std::fs::create_dir_all(&path)?;

        Ok(Self {
            index: None,
            chunks: Arc::new(RwLock::new(HashMap::new())),
            id_to_num: Arc::new(RwLock::new(HashMap::new())),
            num_to_id: Arc::new(RwLock::new(Vec::new())),
            config,
            path,
            dimension,
        })
    }

    pub fn load_or_create(config: VectorIndexConfig, path: PathBuf, dimension: usize) -> Result<Self> {
        let mut index = Self::new(config, path.clone(), dimension)?;
        
        let index_file = path.join("hnsw_index.bin");
        let chunks_file = path.join("hnsw_chunks.json");
        
        if index_file.exists() && chunks_file.exists() {
            index.load()?;
        }
        
        Ok(index)
    }

    fn create_hnsw(&self) -> Hnsw<'static, f32, DistCosine> {
        let max_nb_connection = self.config.m;
        let max_elements = 100000; // Default max elements, should be configurable
        let max_layer = 16;
        let ef_construction = self.config.ef_construction;
        let distance = DistCosine {};

        Hnsw::new(max_nb_connection, max_elements, max_layer, ef_construction, distance)
    }

    pub fn add(&mut self, chunks: Vec<VectorChunk>) -> Result<()> {
        if self.index.is_none() {
            self.index = Some(self.create_hnsw());
        }

        let index = self.index.as_ref().context("Index not initialized")?;
        let mut chunks_map = write_lock(&self.chunks);
        let mut id_to_num = write_lock(&self.id_to_num);
        let mut num_to_id = write_lock(&self.num_to_id);

        for chunk in chunks {
            let id = chunk.id.clone();
            let embedding = chunk.embedding.clone();

            if embedding.len() != self.dimension {
                anyhow::bail!("Embedding dimension mismatch: expected {}, got {}", self.dimension, embedding.len());
            }

            let num_id = num_to_id.len();
            id_to_num.insert(id.clone(), num_id);
            num_to_id.push(id.clone());

            index.insert((&embedding, num_id));
            chunks_map.insert(id, chunk);
        }

        Ok(())
    }

    pub fn remove(&mut self, ids: &[String]) -> Result<()> {
        let mut chunks_map = write_lock(&self.chunks);
        let mut id_to_num = write_lock(&self.id_to_num);

        for id in ids {
            id_to_num.remove(id);
            chunks_map.remove(id);
        }

        Ok(())
    }

    pub fn search(&self, query_embedding: &[f32], top_k: usize, ef_search: Option<usize>) -> Result<Vec<(String, f32)>> {
        let index = self.index.as_ref().context("Index not initialized")?;
        let num_to_id = read_lock(&self.num_to_id);

        let ef = ef_search.unwrap_or(self.config.ef_search);

        let results = index.search(query_embedding, top_k, ef);

        Ok(results
            .into_iter()
            .filter_map(|n| num_to_id.get(n.d_id).map(|id| (id.clone(), 1.0 - n.distance)))
            .collect())
    }

    pub fn get_chunk(&self, id: &str) -> Option<VectorChunk> {
        read_lock(&self.chunks).get(id).cloned()
    }

    pub fn get_chunks_by_file(&self, file_id: &str) -> Vec<VectorChunk> {
        read_lock(&self.chunks)
            .values()
            .filter(|c| c.file_id == file_id)
            .cloned()
            .collect()
    }

    pub fn save(&self) -> Result<()> {
        let index_file = self.path.join("hnsw_index.bin");
        let chunks_file = self.path.join("hnsw_chunks.json");
        let mappings_file = self.path.join("hnsw_mappings.json");

        if let Some(_index) = &self.index {
            // Save vectors and IDs for reconstruction
            let mut vectors_data = Vec::new();
            for (id, chunk) in read_lock(&self.chunks).iter() {
                vectors_data.push((id.clone(), chunk.embedding.clone()));
            }
            let vectors_json = serde_json::to_string_pretty(&vectors_data)?;
            std::fs::write(&index_file, vectors_json)?;

            // Save ID mappings
            let id_to_num = read_lock(&self.id_to_num).clone();
            let num_to_id = read_lock(&self.num_to_id).clone();
            let mappings = serde_json::json!({
                "id_to_num": id_to_num,
                "num_to_id": num_to_id,
            });
            std::fs::write(&mappings_file, serde_json::to_string_pretty(&mappings)?)?;
        }

        let chunks_map = read_lock(&self.chunks);
        let chunks_json = serde_json::to_string_pretty(&*chunks_map)?;
        std::fs::write(&chunks_file, chunks_json)?;

        Ok(())
    }

    fn load(&mut self) -> Result<()> {
        let index_file = self.path.join("hnsw_index.bin");
        let chunks_file = self.path.join("hnsw_chunks.json");
        let mappings_file = self.path.join("hnsw_mappings.json");

        // Load chunks first
        let chunks_json = std::fs::read_to_string(&chunks_file)?;
        let chunks_map: HashMap<String, VectorChunk> = serde_json::from_str(&chunks_json)?;
        self.chunks = Arc::new(RwLock::new(chunks_map));

        // Load ID mappings
        if mappings_file.exists() {
            let mappings_json = std::fs::read_to_string(&mappings_file)?;
            let mappings: serde_json::Value = serde_json::from_str(&mappings_json)?;
            let id_to_num: HashMap<String, usize> = serde_json::from_value(mappings["id_to_num"].clone())?;
            let num_to_id: Vec<String> = serde_json::from_value(mappings["num_to_id"].clone())?;
            *write_lock(&self.id_to_num) = id_to_num;
            *write_lock(&self.num_to_id) = num_to_id;
        }

        // Rebuild HNSW index from saved vectors
        if index_file.exists() {
            let vectors_json = std::fs::read_to_string(&index_file)?;
            let vectors_data: Vec<(String, Vec<f32>)> = serde_json::from_str(&vectors_json)?;

            if !vectors_data.is_empty() {
                let index = self.create_hnsw();

                // Add all vectors to the index using numeric IDs from mappings
                let num_to_id = read_lock(&self.num_to_id);
                let vectors: Vec<(Vec<f32>, usize)> = vectors_data
                    .into_iter()
                    .filter_map(|(id, embedding)| {
                        num_to_id.iter().position(|nid| nid == &id).map(|num_id| (embedding, num_id))
                    })
                    .collect();

                let vector_refs: Vec<(&Vec<f32>, usize)> = vectors.iter().map(|(v, id)| (v, *id)).collect();
                index.parallel_insert(&vector_refs);
                self.index = Some(index);
            }
        }

        Ok(())
    }

    pub fn stats(&self) -> IndexStats {
        let chunks_map = read_lock(&self.chunks);
        IndexStats {
            total_chunks: chunks_map.len(),
            indexed_files: chunks_map.values().map(|c| c.file_id.clone()).collect::<std::collections::HashSet<_>>().len(),
            dimension: self.dimension,
        }
    }
}

pub struct LexicalIndex {
    chunks: Arc<RwLock<HashMap<String, LexicalChunk>>>,
    doc_freq: Arc<RwLock<HashMap<String, usize>>>,
    config: LexicalIndexConfig,
    path: PathBuf,
    total_docs: Arc<RwLock<usize>>,
}

impl LexicalIndex {
    pub fn new(config: LexicalIndexConfig, path: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&path)?;
        
        Ok(Self {
            chunks: Arc::new(RwLock::new(HashMap::new())),
            doc_freq: Arc::new(RwLock::new(HashMap::new())),
            config,
            path,
            total_docs: Arc::new(RwLock::new(0)),
        })
    }

    pub fn load_or_create(config: LexicalIndexConfig, path: PathBuf) -> Result<Self> {
        let mut index = Self::new(config, path.clone())?;
        
        let chunks_file = path.join("lexical_chunks.json");
        let doc_freq_file = path.join("lexical_doc_freq.json");
        let meta_file = path.join("lexical_meta.json");
        
        if chunks_file.exists() && doc_freq_file.exists() && meta_file.exists() {
            index.load()?;
        }
        
        Ok(index)
    }

    fn tokenize(&self, text: &str) -> Vec<String> {
        match self.config.tokenizer {
            TokenizerType::Simple => text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_lowercase())
                .collect(),
            TokenizerType::Unicode => text
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|s| !s.is_empty() && s.len() > 1)
                .map(|s| s.to_lowercase())
                .collect(),
            TokenizerType::EmbeddingCompatible => text
                .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '/')
                .filter(|s| !s.is_empty() && s.len() > 1)
                .map(|s| s.to_lowercase())
                .collect(),
        }
    }

    pub fn add(&mut self, chunks: Vec<LexicalChunk>) -> Result<()> {
        let mut chunks_map = write_lock(&self.chunks);
        let mut doc_freq = write_lock(&self.doc_freq);
        let mut total_docs = write_lock(&self.total_docs);

        for chunk in chunks {
            let id = chunk.id.clone();
            let tokens = chunk.tokens.clone();
            
            let unique_tokens: std::collections::HashSet<_> = tokens.iter().cloned().collect();
            for token in unique_tokens {
                *doc_freq.entry(token).or_insert(0) += 1;
            }
            
            chunks_map.insert(id, chunk);
            *total_docs += 1;
        }

        Ok(())
    }

    pub fn remove(&mut self, ids: &[String]) -> Result<()> {
        let mut chunks_map = write_lock(&self.chunks);
        let mut doc_freq = write_lock(&self.doc_freq);
        let mut total_docs = write_lock(&self.total_docs);

        for id in ids {
            if let Some(chunk) = chunks_map.remove(id) {
                let unique_tokens: std::collections::HashSet<_> = chunk.tokens.iter().cloned().collect();
                for token in unique_tokens {
                    if let Some(count) = doc_freq.get_mut(&token) {
                        if *count > 0 {
                            *count -= 1;
                        }
                        if *count == 0 {
                            doc_freq.remove(&token);
                        }
                    }
                }
                *total_docs = total_docs.saturating_sub(1);
            }
        }

        Ok(())
    }

    pub fn search(&self, query: &str, top_k: usize) -> Result<Vec<(String, f32)>> {
        let query_tokens = self.tokenize(query);
        if query_tokens.is_empty() {
            return Ok(Vec::new());
        }

        let chunks_map = read_lock(&self.chunks);
        let doc_freq = read_lock(&self.doc_freq);
        let total_docs = *read_lock(&self.total_docs);

        if total_docs == 0 {
            return Ok(Vec::new());
        }

        // Computed once here: re-taking the read lock per document inside `bm25_score` could
        // deadlock behind a queued writer.
        let avg_doc_len = chunks_map.values().map(|c| c.tokens.len()).sum::<usize>() as f32 / total_docs as f32;
        let mut scores = Vec::new();

        for (id, chunk) in chunks_map.iter() {
            let score = self.bm25_score(&query_tokens, &chunk.tokens, total_docs, avg_doc_len, &doc_freq);
            // Include if any query term matches (tf > 0), not just score > 0
            let has_match = query_tokens.iter().any(|qt| chunk.tokens.iter().any(|ct| ct == qt));
            if has_match {
                scores.push((id.clone(), score));
            }
        }

        scores.sort_by(|a, b| b.1.total_cmp(&a.1));
        scores.truncate(top_k);

        Ok(scores)
    }

    fn bm25_score(&self, query_tokens: &[String], doc_tokens: &[String], total_docs: usize, avg_doc_len: f32, doc_freq: &HashMap<String, usize>) -> f32 {
        let mut token_counts: HashMap<String, usize> = HashMap::new();
        for token in doc_tokens {
            *token_counts.entry(token.clone()).or_insert(0) += 1;
        }

        let doc_len = doc_tokens.len() as f32;
        let avg_doc_len = if avg_doc_len > 0.0 { avg_doc_len } else { 1.0 };

        let mut score = 0.0;
        for query_token in query_tokens {
            let tf = *token_counts.get(query_token).unwrap_or(&0) as f32;
            if tf == 0.0 {
                continue;
            }

            let df = *doc_freq.get(query_token).unwrap_or(&0) as f32;
            if df == 0.0 {
                continue;
            }

            // Lucene-style BM25 IDF, ln(1 + (N - df + 0.5) / (df + 0.5)), is always positive.
            // The raw ln(...) goes negative when df > N/2; clamping it to 0 would still give
            // a term found in most documents (or in the only one) no weight at all.
            let idf = (1.0 + (total_docs as f32 - df + 0.5) / (df + 0.5)).ln();
            let numerator = tf * (self.config.k1 + 1.0);
            let denominator = tf + self.config.k1 * (1.0 - self.config.b + self.config.b * doc_len / avg_doc_len);
            score += idf * numerator / denominator;
        }

        score
    }

    pub fn get_chunk(&self, id: &str) -> Option<LexicalChunk> {
        read_lock(&self.chunks).get(id).cloned()
    }

    pub fn get_chunks_by_file(&self, file_id: &str) -> Vec<LexicalChunk> {
        read_lock(&self.chunks)
            .values()
            .filter(|c| c.file_id == file_id)
            .cloned()
            .collect()
    }

    pub fn save(&self) -> Result<()> {
        let chunks_file = self.path.join("lexical_chunks.json");
        let doc_freq_file = self.path.join("lexical_doc_freq.json");
        let meta_file = self.path.join("lexical_meta.json");

        let chunks_map = read_lock(&self.chunks);
        let chunks_json = serde_json::to_string_pretty(&*chunks_map)?;
        std::fs::write(&chunks_file, chunks_json)?;

        let doc_freq_map = read_lock(&self.doc_freq);
        let doc_freq_json = serde_json::to_string_pretty(&*doc_freq_map)?;
        std::fs::write(&doc_freq_file, doc_freq_json)?;

        let meta = serde_json::json!({
            "total_docs": *read_lock(&self.total_docs),
        });
        std::fs::write(&meta_file, serde_json::to_string_pretty(&meta)?)?;

        Ok(())
    }

    fn load(&mut self) -> Result<()> {
        let chunks_file = self.path.join("lexical_chunks.json");
        let doc_freq_file = self.path.join("lexical_doc_freq.json");
        let meta_file = self.path.join("lexical_meta.json");

        let chunks_json = std::fs::read_to_string(&chunks_file)?;
        let chunks_map: HashMap<String, LexicalChunk> = serde_json::from_str(&chunks_json)?;
        self.chunks = Arc::new(RwLock::new(chunks_map));

        let doc_freq_json = std::fs::read_to_string(&doc_freq_file)?;
        let doc_freq_map: HashMap<String, usize> = serde_json::from_str(&doc_freq_json)?;
        self.doc_freq = Arc::new(RwLock::new(doc_freq_map));

        let meta_json = std::fs::read_to_string(&meta_file)?;
        let meta: serde_json::Value = serde_json::from_str(&meta_json)?;
        *write_lock(&self.total_docs) = meta["total_docs"].as_u64().unwrap_or(0) as usize;

        Ok(())
    }

    pub fn stats(&self) -> IndexStats {
        let chunks_map = read_lock(&self.chunks);
        IndexStats {
            total_chunks: chunks_map.len(),
            indexed_files: chunks_map.values().map(|c| c.file_id.clone()).collect::<std::collections::HashSet<_>>().len(),
            dimension: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStats {
    pub total_chunks: usize,
    pub indexed_files: usize,
    pub dimension: usize,
}

pub struct Indexer {
    pub vector_index: Arc<RwLock<HnswIndex>>,
    pub lexical_index: Arc<RwLock<LexicalIndex>>,
    chunker: super::chunker::Chunker,
    embedding_provider: Arc<dyn super::embedding::EmbeddingProvider>,
}

impl Indexer {
    pub fn new(
        vector_config: VectorIndexConfig,
        lexical_config: LexicalIndexConfig,
        index_path: PathBuf,
        chunker_config: super::config::ChunkerConfig,
        embedding_provider: Arc<dyn super::embedding::EmbeddingProvider>,
    ) -> Result<Self> {
        let dimension = embedding_provider.dimension();
        let vector_path = index_path.join("vector");
        let lexical_path = index_path.join("lexical");

        let vector_index = Arc::new(RwLock::new(HnswIndex::load_or_create(vector_config, vector_path, dimension)?));
        let lexical_index = Arc::new(RwLock::new(LexicalIndex::load_or_create(lexical_config, lexical_path)?));
        let chunker = super::chunker::Chunker::new(chunker_config);

        Ok(Self {
            vector_index,
            lexical_index,
            chunker,
            embedding_provider,
        })
    }

    pub async fn index_file(&mut self, file_path: &Path, content: &str, file_id: &str) -> Result<usize> {
        let chunks = self.chunker.chunk_file(file_path, content)?;
        let texts: Vec<String> = chunks.iter().map(|c| c.content.clone()).collect();

        // Inference or a remote call: run it on the blocking pool, not the async worker.
        let embeddings = super::embedding::embed_blocking(self.embedding_provider.clone(), texts).await?;

        let file_path_str = file_path.to_string_lossy().to_string();
        let _language = chunks.first().and_then(|c| c.language.clone());

        let mut vector_chunks = Vec::new();
        let mut lexical_chunks = Vec::new();

        for (i, (chunk, embedding)) in chunks.iter().zip(embeddings.embeddings.iter()).enumerate() {
            let chunk_id = format!("{}:{}", file_id, i);

            vector_chunks.push(VectorChunk {
                id: chunk_id.clone(),
                file_id: file_id.to_string(),
                chunk_index: i,
                embedding: embedding.clone(),
                content: chunk.content.clone(),
                file_path: file_path_str.clone(),
                start_line: chunk.start_line,
                end_line: chunk.end_line,
            });

            lexical_chunks.push(LexicalChunk {
                id: chunk_id,
                file_id: file_id.to_string(),
                chunk_index: i,
                tokens: read_lock(&self.lexical_index).tokenize(&chunk.content),
                content: chunk.content.clone(),
                file_path: file_path_str.clone(),
                start_line: chunk.start_line,
                end_line: chunk.end_line,
            });
        }

        write_lock(&self.vector_index).add(vector_chunks)?;
        write_lock(&self.lexical_index).add(lexical_chunks)?;

        Ok(chunks.len())
    }

    pub async fn remove_file(&mut self, file_id: &str) -> Result<()> {
        let vector_chunks = read_lock(&self.vector_index).get_chunks_by_file(file_id);
        let lexical_chunks = read_lock(&self.lexical_index).get_chunks_by_file(file_id);

        let vector_ids: Vec<String> = vector_chunks.iter().map(|c| c.id.clone()).collect();
        let lexical_ids: Vec<String> = lexical_chunks.iter().map(|c| c.id.clone()).collect();

        write_lock(&self.vector_index).remove(&vector_ids)?;
        write_lock(&self.lexical_index).remove(&lexical_ids)?;

        Ok(())
    }

    pub fn save(&self) -> Result<()> {
        read_lock(&self.vector_index).save()?;
        read_lock(&self.lexical_index).save()?;
        Ok(())
    }

    pub fn stats(&self) -> (IndexStats, IndexStats) {
        (read_lock(&self.vector_index).stats(), read_lock(&self.lexical_index).stats())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_lexical_index_basic() {
        let config = LexicalIndexConfig::default();
        let dir = tempdir().unwrap();
        let mut index = LexicalIndex::new(config, dir.path().to_path_buf()).unwrap();

        let chunk = LexicalChunk {
            id: "test:0".to_string(),
            file_id: "test".to_string(),
            chunk_index: 0,
            tokens: vec!["hello".to_string(), "world".to_string()],
            content: "hello world".to_string(),
            file_path: "test.txt".to_string(),
            start_line: 1,
            end_line: 1,
        };

        index.add(vec![chunk]).unwrap();
        
        let results = index.search("hello", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "test:0");
    }

    #[test]
    fn test_bm25_scoring() {
        let config = LexicalIndexConfig::default();
        let dir = tempdir().unwrap();
        let mut index = LexicalIndex::new(config, dir.path().to_path_buf()).unwrap();

        index.add(vec![
            LexicalChunk {
                id: "doc1:0".to_string(),
                file_id: "doc1".to_string(),
                chunk_index: 0,
                tokens: vec!["rust".to_string(), "programming".to_string(), "language".to_string()],
                content: "rust programming language".to_string(),
                file_path: "doc1.txt".to_string(),
                start_line: 1,
                end_line: 1,
            },
            LexicalChunk {
                id: "doc2:0".to_string(),
                file_id: "doc2".to_string(),
                chunk_index: 0,
                tokens: vec!["python".to_string(), "programming".to_string(), "language".to_string()],
                content: "python programming language".to_string(),
                file_path: "doc2.txt".to_string(),
                start_line: 1,
                end_line: 1,
            },
        ]).unwrap();

        let results = index.search("rust", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "doc1:0");
    }

    fn lexical_chunk(id: &str, tokens: &[&str]) -> LexicalChunk {
        LexicalChunk {
            id: id.to_string(),
            file_id: id.to_string(),
            chunk_index: 0,
            tokens: tokens.iter().map(|t| t.to_string()).collect(),
            content: tokens.join(" "),
            file_path: format!("{id}.txt"),
            start_line: 1,
            end_line: 1,
        }
    }

    #[test]
    fn bm25_more_occurrences_of_a_term_rank_higher_at_equal_length() {
        let dir = tempdir().unwrap();
        let mut index = LexicalIndex::new(LexicalIndexConfig::default(), dir.path().to_path_buf()).unwrap();
        index
            .add(vec![
                lexical_chunk("once", &["rust", "x", "y"]),
                lexical_chunk("twice", &["rust", "rust", "x"]),
            ])
            .unwrap();

        let results = index.search("rust", 10).unwrap();
        let ids: Vec<&str> = results.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["twice", "once"]);
        assert!(results[0].1 > results[1].1, "{results:?}");
    }

    #[test]
    fn bm25_a_term_in_every_document_still_scores_positively() {
        // With the raw `ln((N - df + 0.5) / (df + 0.5))` form, a term found in every document has
        // a negative IDF and the scores drop out. The Lucene form keeps them positive.
        let dir = tempdir().unwrap();
        let mut index = LexicalIndex::new(LexicalIndexConfig::default(), dir.path().to_path_buf()).unwrap();
        index
            .add(vec![
                lexical_chunk("a", &["shared", "alpha"]),
                lexical_chunk("b", &["shared", "beta"]),
                lexical_chunk("c", &["shared", "gamma"]),
            ])
            .unwrap();

        let results = index.search("shared", 10).unwrap();
        assert_eq!(results.len(), 3, "{results:?}");
        assert!(results.iter().all(|(_, score)| score.is_finite() && *score > 0.0), "{results:?}");
    }

    #[test]
    fn bm25_a_rarer_term_outweighs_a_common_one_for_the_same_document() {
        let dir = tempdir().unwrap();
        let mut index = LexicalIndex::new(LexicalIndexConfig::default(), dir.path().to_path_buf()).unwrap();
        index
            .add(vec![
                lexical_chunk("doc", &["common", "rareword"]),
                lexical_chunk("other1", &["common", "filler"]),
                lexical_chunk("other2", &["common", "padding"]),
            ])
            .unwrap();

        let rare = index.search("rareword", 10).unwrap();
        let common = index.search("common", 10).unwrap();
        let rare_score = rare.iter().find(|(id, _)| id == "doc").unwrap().1;
        let common_score = common.iter().find(|(id, _)| id == "doc").unwrap().1;
        assert!(rare_score > common_score, "rare {rare_score} common {common_score}");
    }
}