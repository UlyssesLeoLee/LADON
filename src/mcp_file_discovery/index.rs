use super::chunker::Chunk;
use super::config::{DistanceMetric, LexicalIndexConfig, TokenizerType, VectorIndexConfig};
use anyhow::{Context, Result};
use hnsw_rs::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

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
        let ef_construction = self.config.ef_construction;
        let nb_layer = 16;
        let distance = DistCosine {};

        Hnsw::new(max_nb_connection, self.dimension, ef_construction, distance, nb_layer)
    }

    pub fn add(&mut self, chunks: Vec<VectorChunk>) -> Result<()> {
        if self.index.is_none() {
            self.index = Some(self.create_hnsw());
        }

        let index = self.index.as_mut().unwrap();
        let mut chunks_map = self.chunks.write().unwrap();

        for chunk in chunks {
            let id = chunk.id.clone();
            let embedding = chunk.embedding.clone();
            
            if embedding.len() != self.dimension {
                anyhow::bail!("Embedding dimension mismatch: expected {}, got {}", self.dimension, embedding.len());
            }

            index.insert((embedding, id.clone()))?;
            chunks_map.insert(id, chunk);
        }

        Ok(())
    }

    pub fn remove(&mut self, ids: &[String]) -> Result<()> {
        let index = self.index.as_mut();
        let mut chunks_map = self.chunks.write().unwrap();

        for id in ids {
            if let Some(index_ref) = index {
                index_ref.delete(&id);
            }
            chunks_map.remove(id);
        }

        Ok(())
    }

    pub fn search(&self, query_embedding: &[f32], top_k: usize, ef_search: Option<usize>) -> Result<Vec<(String, f32)>> {
        let index = self.index.as_ref().context("Index not initialized")?;
        
        let ef = ef_search.unwrap_or(self.config.ef_search);
        index.set_ef(ef);

        let results = index.search(&query_embedding, top_k, ef)?;
        
        Ok(results
            .into_iter()
            .map(|(id, dist)| (id, 1.0 - dist))
            .collect())
    }

    pub fn get_chunk(&self, id: &str) -> Option<VectorChunk> {
        self.chunks.read().unwrap().get(id).cloned()
    }

    pub fn get_chunks_by_file(&self, file_id: &str) -> Vec<VectorChunk> {
        self.chunks
            .read()
            .unwrap()
            .values()
            .filter(|c| c.file_id == file_id)
            .cloned()
            .collect()
    }

    pub fn save(&self) -> Result<()> {
        let index_file = self.path.join("hnsw_index.bin");
        let chunks_file = self.path.join("hnsw_chunks.json");

        if let Some(index) = &self.index {
            index.dump(&index_file)?;
        }

        let chunks_map = self.chunks.read().unwrap();
        let chunks_json = serde_json::to_string_pretty(&*chunks_map)?;
        std::fs::write(&chunks_file, chunks_json)?;

        Ok(())
    }

    fn load(&mut self) -> Result<()> {
        let index_file = self.path.join("hnsw_index.bin");
        let chunks_file = self.path.join("hnsw_chunks.json");

        let distance = DistCosine {};
        let index: Hnsw<'static, f32, DistCosine> = Hnsw::load_from_dump(&index_file, distance)?;
        self.index = Some(index);

        let chunks_json = std::fs::read_to_string(&chunks_file)?;
        let chunks_map: HashMap<String, VectorChunk> = serde_json::from_str(&chunks_json)?;
        self.chunks = Arc::new(RwLock::new(chunks_map));

        Ok(())
    }

    pub fn stats(&self) -> IndexStats {
        let chunks_map = self.chunks.read().unwrap();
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
        let mut chunks_map = self.chunks.write().unwrap();
        let mut doc_freq = self.doc_freq.write().unwrap();
        let mut total_docs = self.total_docs.write().unwrap();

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
        let mut chunks_map = self.chunks.write().unwrap();
        let mut doc_freq = self.doc_freq.write().unwrap();
        let mut total_docs = self.total_docs.write().unwrap();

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

        let chunks_map = self.chunks.read().unwrap();
        let doc_freq = self.doc_freq.read().unwrap();
        let total_docs = *self.total_docs.read().unwrap();

        if total_docs == 0 {
            return Ok(Vec::new());
        }

        let mut scores = Vec::new();

        for (id, chunk) in chunks_map.iter() {
            let score = self.bm25_score(&query_tokens, &chunk.tokens, total_docs, &doc_freq);
            if score > 0.0 {
                scores.push((id.clone(), score));
            }
        }

        scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        scores.truncate(top_k);

        Ok(scores)
    }

    fn bm25_score(&self, query_tokens: &[String], doc_tokens: &[String], total_docs: usize, doc_freq: &HashMap<String, usize>) -> f32 {
        let mut token_counts: HashMap<String, usize> = HashMap::new();
        for token in doc_tokens {
            *token_counts.entry(token.clone()).or_insert(0) += 1;
        }

        let doc_len = doc_tokens.len() as f32;
        let avg_doc_len = if total_docs > 0 {
            self.chunks.read().unwrap().values().map(|c| c.tokens.len()).sum::<usize>() as f32 / total_docs as f32
        } else {
            1.0
        };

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

            let idf = ((total_docs as f32 - df + 0.5) / (df + 0.5)).ln();
            let numerator = tf * (self.config.k1 + 1.0);
            let denominator = tf + self.config.k1 * (1.0 - self.config.b + self.config.b * doc_len / avg_doc_len);
            score += idf * numerator / denominator;
        }

        score
    }

    pub fn get_chunk(&self, id: &str) -> Option<LexicalChunk> {
        self.chunks.read().unwrap().get(id).cloned()
    }

    pub fn get_chunks_by_file(&self, file_id: &str) -> Vec<LexicalChunk> {
        self.chunks
            .read()
            .unwrap()
            .values()
            .filter(|c| c.file_id == file_id)
            .cloned()
            .collect()
    }

    pub fn save(&self) -> Result<()> {
        let chunks_file = self.path.join("lexical_chunks.json");
        let doc_freq_file = self.path.join("lexical_doc_freq.json");
        let meta_file = self.path.join("lexical_meta.json");

        let chunks_map = self.chunks.read().unwrap();
        let chunks_json = serde_json::to_string_pretty(&*chunks_map)?;
        std::fs::write(&chunks_file, chunks_json)?;

        let doc_freq_map = self.doc_freq.read().unwrap();
        let doc_freq_json = serde_json::to_string_pretty(&*doc_freq_map)?;
        std::fs::write(&doc_freq_file, doc_freq_json)?;

        let meta = serde_json::json!({
            "total_docs": *self.total_docs.read().unwrap(),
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
        *self.total_docs.write().unwrap() = meta["total_docs"].as_u64().unwrap_or(0) as usize;

        Ok(())
    }

    pub fn stats(&self) -> IndexStats {
        let chunks_map = self.chunks.read().unwrap();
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
    pub vector_index: HnswIndex,
    pub lexical_index: LexicalIndex,
    chunker: super::chunker::Chunker,
    embedding_provider: Box<dyn super::embedding::EmbeddingProvider>,
}

impl Indexer {
    pub fn new(
        vector_config: VectorIndexConfig,
        lexical_config: LexicalIndexConfig,
        index_path: PathBuf,
        chunker_config: super::config::ChunkerConfig,
        embedding_provider: Box<dyn super::embedding::EmbeddingProvider>,
    ) -> Result<Self> {
        let dimension = embedding_provider.dimension();
        let vector_path = index_path.join("vector");
        let lexical_path = index_path.join("lexical");

        let vector_index = HnswIndex::load_or_create(vector_config, vector_path, dimension)?;
        let lexical_index = LexicalIndex::load_or_create(lexical_config, lexical_path)?;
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
        
        let embeddings = self.embedding_provider.embed(&texts)?;
        
        let file_path_str = file_path.to_string_lossy().to_string();
        let language = chunks.first().and_then(|c| c.language.clone());
        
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
                tokens: self.lexical_index.tokenize(&chunk.content),
                content: chunk.content.clone(),
                file_path: file_path_str.clone(),
                start_line: chunk.start_line,
                end_line: chunk.end_line,
            });
        }

        self.vector_index.add(vector_chunks)?;
        self.lexical_index.add(lexical_chunks)?;

        Ok(chunks.len())
    }

    pub async fn remove_file(&mut self, file_id: &str) -> Result<()> {
        let vector_chunks = self.vector_index.get_chunks_by_file(file_id);
        let lexical_chunks = self.lexical_index.get_chunks_by_file(file_id);

        let vector_ids: Vec<String> = vector_chunks.iter().map(|c| c.id.clone()).collect();
        let lexical_ids: Vec<String> = lexical_chunks.iter().map(|c| c.id.clone()).collect();

        self.vector_index.remove(&vector_ids)?;
        self.lexical_index.remove(&lexical_ids)?;

        Ok(())
    }

    pub fn save(&self) -> Result<()> {
        self.vector_index.save()?;
        self.lexical_index.save()?;
        Ok(())
    }

    pub fn stats(&self) -> (IndexStats, IndexStats) {
        (self.vector_index.stats(), self.lexical_index.stats())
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
}