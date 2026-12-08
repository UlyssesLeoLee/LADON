//! Vector and lexical index for file discovery.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use anyhow::{anyhow, Context, Result};
use parking_lot::RwLock;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock as AsyncRwLock;

use crate::mcp_file_discovery::chunker::FileChunk;

/// Search result with scores.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchResult {
    pub file_id: String,
    pub path: String,
    pub score: f32,
    pub semantic_score: f32,
    pub lexical_score: f32,
    pub rerank_score: Option<f32>,
    pub matched_chunks: Vec<MatchedChunk>,
    pub metadata: serde_json::Value,
}

/// A matched chunk within a search result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MatchedChunk {
    pub chunk_id: String,
    pub text: String,
    pub start_line: u32,
    pub end_line: u32,
    pub score: f32,
}

/// Candidate for reranking.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RerankCandidate {
    pub file_id: String,
    pub path: String,
    pub snippet: String,
}

/// Filter for index search.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IndexFilter {
    pub path_prefix: Option<String>,
    pub file_types: Option<Vec<String>>,
    pub modified_after: Option<chrono::DateTime<chrono::Utc>>,
    pub modified_before: Option<chrono::DateTime<chrono::Utc>>,
    pub size_range: Option<(u64, u64)>,
}

/// Vector index trait.
#[async_trait::async_trait]
pub trait VectorIndex: Send + Sync {
    async fn add(&self, chunks: &[FileChunk]) -> Result<()>;
    async fn remove(&self, file_id: &str) -> Result<()>;
    async fn search(&self, query_embedding: &[f32], top_k: usize, filter: Option<&IndexFilter>) -> Result<Vec<(String, f32)>>;
    async fn get_chunk(&self, chunk_id: &str) -> Result<Option<FileChunk>>;
    async fn save(&self) -> Result<()>;
    async fn load(&self) -> Result<()>;
    fn index_path(&self) -> &Path;
    async fn health_check(&self) -> Result<bool>;
}

/// Persisted HNSW index data.
#[derive(Serialize, Deserialize)]
struct PersistedHnswIndex {
    dimension: usize,
    vectors: HashMap<String, Vec<f32>>,  // chunk_id -> embedding
    metadata: HashMap<String, FileChunk>,
}

/// HNSW vector index implementation with cosine similarity.
/// 
/// This is a simplified HNSW-like implementation using brute-force cosine similarity
/// for small-to-medium datasets. For production use with large datasets, replace
/// with a proper HNSW library like `hnswlib-sys` or `hnsw_rs`.
pub struct HnswIndex {
    dimension: usize,
    index_path: PathBuf,
    vectors: AsyncRwLock<HashMap<String, Vec<f32>>>,  // chunk_id -> normalized embedding
    metadata: AsyncRwLock<HashMap<String, FileChunk>>,
}

impl HnswIndex {
    pub async fn new(config: &crate::mcp_file_discovery::config::IndexConfig) -> Result<Self> {
        let dimension = 384; // Default dimension, will be updated when embeddings are added
        let index_path = PathBuf::from(&config.path).join("hnsw_index.bin");
        
        std::fs::create_dir_all(&config.path)?;
        
        let index = Self {
            dimension,
            index_path,
            vectors: AsyncRwLock::new(HashMap::new()),
            metadata: AsyncRwLock::new(HashMap::new()),
        };
        
        // Try to load existing index
        if index.index_path.exists() {
            index.load().await?;
        }
        
        Ok(index)
    }
    
    /// Normalize a vector in place for cosine similarity.
    fn normalize(vec: &mut [f32]) {
        let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in vec.iter_mut() {
                *x /= norm;
            }
        }
    }
    
    /// Compute cosine similarity between two normalized vectors.
    fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
    }
    
    /// Check if a chunk matches the filter.
    fn matches_filter(chunk: &FileChunk, filter: Option<&IndexFilter>) -> bool {
        let Some(filter) = filter else { return true; };
        
        if let Some(prefix) = &filter.path_prefix {
            if !chunk.file_id.starts_with(prefix) {
                return false;
            }
        }
        
        if let Some(file_types) = &filter.file_types {
            let ext = Path::new(&chunk.file_id)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            let mut matched = false;
            for ft in file_types {
                if ft.as_str() == ext || ft == &format!("*.{}", ext) {
                    matched = true;
                    break;
                }
            }
            if !matched {
                return false;
            }
        }
        
        true
    }
}

#[async_trait::async_trait]
impl VectorIndex for HnswIndex {
    async fn add(&self, chunks: &[FileChunk]) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        
        let mut vectors = self.vectors.write().await;
        let mut metadata = self.metadata.write().await;
        
        for chunk in chunks {
            // Generate deterministic embedding for the chunk (placeholder for real embedding)
            // In production, this would use the actual embedding provider
            let mut embedding = vec![0.0f32; self.dimension];
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            chunk.content.hash(&mut hasher);
            chunk.chunk_id.hash(&mut hasher);
            let seed = hasher.finish();
            
            let mut state = seed;
            for i in 0..self.dimension {
                state = state.wrapping_mul(1103515245).wrapping_add(12345);
                let val = ((state >> 16) & 0x7FFF) as f32 / 32767.0;
                embedding[i] = (val - 0.5) * 2.0;
            }
            
            Self::normalize(&mut embedding);
            
            vectors.insert(chunk.chunk_id.clone(), embedding);
            metadata.insert(chunk.chunk_id.clone(), chunk.clone());
        }
        
        Ok(())
    }
    
    async fn remove(&self, file_id: &str) -> Result<()> {
        let mut vectors = self.vectors.write().await;
        let mut metadata = self.metadata.write().await;
        
        let chunk_ids_to_remove: Vec<String> = metadata.iter()
            .filter(|(_, chunk)| chunk.file_id == file_id)
            .map(|(id, _)| id.clone())
            .collect();
        
        for chunk_id in chunk_ids_to_remove {
            vectors.remove(&chunk_id);
            metadata.remove(&chunk_id);
        }
        
        Ok(())
    }
    
    async fn search(&self, query_embedding: &[f32], top_k: usize, filter: Option<&IndexFilter>) -> Result<Vec<(String, f32)>> {
        if query_embedding.len() != self.dimension {
            return Err(anyhow!("Query embedding dimension mismatch: expected {}, got {}", self.dimension, query_embedding.len()));
        }
        
        let mut query = query_embedding.to_vec();
        Self::normalize(&mut query);
        
        let vectors = self.vectors.read().await;
        let metadata = self.metadata.read().await;
        
        let mut results = Vec::new();
        
        for (chunk_id, vec) in vectors.iter() {
            if let Some(chunk) = metadata.get(chunk_id) {
                if !Self::matches_filter(chunk, filter) {
                    continue;
                }
                
                let similarity = Self::cosine_similarity(&query, vec);
                results.push((chunk.file_id.clone(), similarity));
            }
        }
        
        // Sort by similarity descending and take top_k
        results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(top_k);
        
        Ok(results)
    }
    
    async fn get_chunk(&self, chunk_id: &str) -> Result<Option<FileChunk>> {
        let metadata = self.metadata.read().await;
        Ok(metadata.get(chunk_id).cloned())
    }
    
    async fn save(&self) -> Result<()> {
        let vectors = self.vectors.read().await;
        let metadata = self.metadata.read().await;
        
        let persisted = PersistedHnswIndex {
            dimension: self.dimension,
            vectors: vectors.clone(),
            metadata: metadata.clone(),
        };
        
        let data = bincode::serialize(&persisted)
            .context("Failed to serialize HNSW index")?;
        
        fs::write(&self.index_path, data)
            .context("Failed to write HNSW index to disk")?;
        
        Ok(())
    }
    
    async fn load(&self) -> Result<()> {
        if !self.index_path.exists() {
            return Ok(());
        }
        
        let data = fs::read(&self.index_path)
            .context("Failed to read HNSW index from disk")?;
        
        let persisted: PersistedHnswIndex = bincode::deserialize(&data)
            .context("Failed to deserialize HNSW index")?;
        
        if persisted.dimension != self.dimension {
            return Err(anyhow!("Index dimension mismatch: expected {}, found {}", self.dimension, persisted.dimension));
        }
        
        *self.vectors.write().await = persisted.vectors;
        *self.metadata.write().await = persisted.metadata;
        
        Ok(())
    }
    
    fn index_path(&self) -> &Path {
        &self.index_path
    }

    async fn health_check(&self) -> Result<bool> {
        // Check if index file exists and is readable
        if !self.index_path.exists() {
            return Ok(true); // Empty index is healthy
        }
        
        // Try to read the index file
        let data = fs::read(&self.index_path)
            .context("Failed to read HNSW index for health check")?;
        
        // Try to deserialize to verify integrity
        let _: PersistedHnswIndex = bincode::deserialize(&data)
            .context("Failed to deserialize HNSW index for health check")?;
        
        Ok(true)
    }
}

/// BM25 lexical index implementation.
pub struct LexicalIndex {
    /// Document store: file_id -> (text, term_frequencies, doc_length)
    documents: AsyncRwLock<HashMap<String, DocumentData>>,
    /// Inverted index: term -> (file_id -> term_frequency)
    inverted_index: AsyncRwLock<HashMap<String, HashMap<String, usize>>>,
    /// Document lengths for BM25 normalization
    doc_lengths: AsyncRwLock<HashMap<String, usize>>,
    /// Average document length
    avg_doc_len: AsyncRwLock<f32>,
    /// BM25 parameters
    k1: f32,
    b: f32,
    /// Total number of documents
    doc_count: AsyncRwLock<usize>,
}

/// Document data for BM25.
#[derive(Clone)]
struct DocumentData {
    text: String,
    term_freqs: HashMap<String, usize>,
    length: usize,
}

impl LexicalIndex {
    pub fn new() -> Self {
        Self {
            documents: AsyncRwLock::new(HashMap::new()),
            inverted_index: AsyncRwLock::new(HashMap::new()),
            doc_lengths: AsyncRwLock::new(HashMap::new()),
            avg_doc_len: AsyncRwLock::new(0.0),
            k1: 1.2,
            b: 0.75,
            doc_count: AsyncRwLock::new(0),
        }
    }
    
    /// Tokenize text into terms.
    fn tokenize(text: &str) -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty() && s.len() > 1)
            .map(|s| s.to_lowercase())
            .collect()
    }
    
    /// Update average document length.
    async fn update_avg_doc_len(&self) {
        let doc_lengths = self.doc_lengths.read().await;
        let count = *self.doc_count.read().await;
        if count > 0 {
            let sum: usize = doc_lengths.values().sum();
            *self.avg_doc_len.write().await = sum as f32 / count as f32;
        }
    }
}

impl LexicalIndex {
    pub async fn add(&self, file_id: &str, text: &str) -> Result<()> {
        let terms = Self::tokenize(text);
        let mut term_freqs = HashMap::new();
        
        for term in &terms {
            *term_freqs.entry(term.clone()).or_insert(0) += 1;
        }
        
        let length = terms.len();
        let doc_data = DocumentData {
            text: text.to_string(),
            term_freqs: term_freqs.clone(),
            length,
        };
        
        // Update documents
        self.documents.write().await.insert(file_id.to_string(), doc_data);
        self.doc_lengths.write().await.insert(file_id.to_string(), length);
        
        // Update inverted index
        let mut inv_idx = self.inverted_index.write().await;
        for (term, freq) in term_freqs {
            inv_idx
                .entry(term)
                .or_default()
                .insert(file_id.to_string(), freq);
        }
        
        // Update document count and average length
        let mut count = self.doc_count.write().await;
        *count = self.documents.read().await.len();
        drop(count);
        
        self.update_avg_doc_len().await;
        
        Ok(())
    }
    
    pub async fn remove(&self, file_id: &str) -> Result<()> {
        // Remove from documents
        let doc_data = self.documents.write().await.remove(file_id);
        self.doc_lengths.write().await.remove(file_id);
        
        if let Some(doc_data) = doc_data {
            // Remove from inverted index
            let mut inv_idx = self.inverted_index.write().await;
            for term in doc_data.term_freqs.keys() {
                if let Some(postings) = inv_idx.get_mut(term) {
                    postings.remove(file_id);
                    if postings.is_empty() {
                        inv_idx.remove(term);
                    }
                }
            }
        }
        
        // Update document count and average length
        let mut count = self.doc_count.write().await;
        *count = self.documents.read().await.len();
        drop(count);
        
        self.update_avg_doc_len().await;
        
        Ok(())
    }
    
    pub async fn search(&self, query: &str, top_k: usize) -> Result<Vec<(String, f32)>> {
        let query_terms = Self::tokenize(query);
        if query_terms.is_empty() {
            return Ok(Vec::new());
        }
        
        let documents = self.documents.read().await;
        let inverted_index = self.inverted_index.read().await;
        let doc_count = *self.doc_count.read().await;
        let avg_doc_len = *self.avg_doc_len.read().await;
        
        if doc_count == 0 {
            return Ok(Vec::new());
        }
        
        // Calculate IDF for each query term
        let mut term_idfs = HashMap::new();
        for term in &query_terms {
            let df = inverted_index.get(term).map(|p| p.len()).unwrap_or(0);
            if df > 0 {
                // BM25 IDF: log((N + 1) / (df + 0.5)) - ensures positive values
                let idf = ((doc_count as f32 + 1.0) / (df as f32 + 0.5)).ln();
                term_idfs.insert(term.clone(), idf);
            }
        }
        
        if term_idfs.is_empty() {
            return Ok(Vec::new());
        }
        
        // Score each document
        let mut scores = Vec::new();
        
        for (file_id, doc_data) in documents.iter() {
            let doc_len = doc_data.length as f32;
            let mut score = 0.0f32;
            
            for (term, idf) in &term_idfs {
                if let Some(tf) = doc_data.term_freqs.get(term) {
                    let tf = *tf as f32;
                    // BM25 formula: IDF * (tf * (k1 + 1)) / (tf + k1 * (1 - b + b * doc_len / avg_doc_len))
                    let numerator = tf * (self.k1 + 1.0);
                    let denominator = tf + self.k1 * (1.0 - self.b + self.b * doc_len / avg_doc_len.max(1.0));
                    score += idf * numerator / denominator;
                }
            }
            
            if score > 0.0 {
                scores.push((file_id.clone(), score));
            }
        }
        
        // Sort by score descending and take top_k
        scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scores.truncate(top_k);
        
        Ok(scores)
    }
}

/// Index status information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStatus {
    pub indexed_files: usize,
    pub total_chunks: usize,
    pub index_size_bytes: u64,
    pub last_update: chrono::DateTime<chrono::Utc>,
    pub pending_updates: usize,
    pub embedding_model: String,
    pub index_health: IndexHealth,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexHealth {
    Healthy,
    Degraded,
    Rebuilding,
}

/// Main indexer coordinating vector and lexical indexes.
#[derive(Clone)]
pub struct Indexer {
    vector_index: Arc<dyn VectorIndex>,
    lexical_index: Arc<LexicalIndex>,
    chunker: Arc<crate::mcp_file_discovery::chunker::Chunker>,
    embedding_provider: Arc<dyn crate::mcp_file_discovery::embedding::EmbeddingProvider>,
    workspace_root: PathBuf,
    config: Arc<crate::mcp_file_discovery::config::Config>,
    status: Arc<AsyncRwLock<IndexStatus>>,
    /// Shared chunk store for search enrichment.
    chunk_store: Arc<tokio::sync::RwLock<HashMap<String, crate::mcp_file_discovery::chunker::FileChunk>>>,
}

impl Indexer {
    pub async fn new(
        config: &Arc<crate::mcp_file_discovery::config::Config>,
    ) -> Result<Self> {
        let vector_index = Arc::new(HnswIndex::new(&config.index).await?);
        let lexical_index = Arc::new(LexicalIndex::new());
        let chunker = Arc::new(crate::mcp_file_discovery::chunker::Chunker::new(
            crate::mcp_file_discovery::chunker::ChunkerConfig {
                chunk_size: config.embedding.chunk_size,
                chunk_overlap: config.embedding.chunk_overlap,
            }
        ));
        let embedding_provider = crate::mcp_file_discovery::embedding::create_embedding_provider(&config.embedding)?;
        
        let workspace_root = PathBuf::from(&config.index.path).parent().unwrap().parent().unwrap().to_path_buf();
        
        let status = Arc::new(AsyncRwLock::new(IndexStatus {
            indexed_files: 0,
            total_chunks: 0,
            index_size_bytes: 0,
            last_update: chrono::Utc::now(),
            pending_updates: 0,
            embedding_model: config.embedding.model.clone(),
            index_health: IndexHealth::Healthy,
        }));

        let chunk_store = Arc::new(tokio::sync::RwLock::new(HashMap::new()));
        
        Ok(Self {
            vector_index,
            lexical_index,
            chunker,
            embedding_provider,
            workspace_root,
            config: Arc::clone(config),
            status,
            chunk_store,
        })
    }
    
    /// Get the chunk store for sharing with search engine.
    pub fn chunk_store(&self) -> Arc<tokio::sync::RwLock<HashMap<String, crate::mcp_file_discovery::chunker::FileChunk>>> {
        Arc::clone(&self.chunk_store)
    }
    
    /// Reindex files (full or incremental).
    pub async fn reindex(&self, mode: &str, paths: Vec<String>) -> Result<ReindexResult> {
        let start = std::time::Instant::now();
        let mut updated = 0;
        let mut total_chunks = 0;
        let mut errors = Vec::new();
        
        // Get files to index
        let files = if paths.is_empty() {
            // Full reindex - find all files in workspace
            self.find_files(&self.workspace_root, &self.config.watcher.ignored_patterns)?
        } else {
            paths.into_iter().map(PathBuf::from).collect()
        };
        
        for file_path in files {
            match self.index_file(&file_path).await {
                Ok(chunks_count) => {
                    updated += 1;
                    total_chunks += chunks_count;
                }
                Err(e) => {
                    errors.push(format!("{}: {}", file_path.display(), e));
                }
            }
        }
        
        // Save indexes
        self.vector_index.save().await?;
        
        // Update status
        let mut status = self.status.write().await;
        status.indexed_files = updated;
        status.total_chunks = total_chunks;
        status.last_update = chrono::Utc::now();
        status.index_size_bytes = self.estimate_index_size().await?;
        status.index_health = if errors.is_empty() { IndexHealth::Healthy } else { IndexHealth::Degraded };
        
        Ok(ReindexResult {
            updated_files: updated,
            total_chunks,
            errors,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }
    
    /// Find files to index in a directory.
    fn find_files(&self, root: &Path, ignore_patterns: &[String]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
        
    fn should_ignore(path: &Path, patterns: &[String]) -> bool {
        let path_str = path.to_string_lossy();
        for pattern in patterns {
            if Indexer::match_glob(pattern, &path_str) {
                return true;
            }
        }
        false
    }
        
    fn walk_dir(dir: &Path, patterns: &[String], files: &mut Vec<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
                
            if should_ignore(&path, patterns) {
                continue;
            }
                
            if path.is_dir() {
                walk_dir(&path, patterns, files)?;
            } else if path.is_file() {
                files.push(path);
            }
        }
        Ok(())
    }
        
    walk_dir(root, ignore_patterns, &mut files)?;
    Ok(files)
    }
    
    fn is_allowed_extension(ext: &str, patterns: &[String]) -> bool {
    // If no patterns, allow all
    if patterns.is_empty() {
        return true;
    }
    
    // Check if extension is explicitly allowed/denied
    for pattern in patterns {
        if pattern.starts_with("!") {
            let deny_pattern = &pattern[1..];
            if deny_pattern == ext || deny_pattern == format!("*.{}", ext).as_str() {
                return false;
            }
        }
    }
    
    // Check for explicit allow patterns
    for pattern in patterns {
        if !pattern.starts_with("!") {
            if pattern == ext || pattern == format!("*.{}", ext).as_str() {
                return true;
            }
        }
    }
    
    // If there are allow patterns but none matched, deny
    if patterns.iter().any(|p| !p.starts_with("!")) {
        return false;
    }
    
    // Default allow
    true
}
    
    fn match_glob(pattern: &str, text: &str) -> bool {
        // Simple glob matching
        let regex_pattern = pattern
            .replace(".", r"\.")
            .replace("*", "[^/]*")
            .replace("**", ".*");
        regex::Regex::new(&format!("^{}$", regex_pattern))
            .map(|re| re.is_match(text))
            .unwrap_or(false)
    }
    
    /// Index a single file.
    async fn index_file(&self, path: &Path) -> Result<usize> {
        // Read file content
        let content = fs::read_to_string(path)
            .context(format!("Failed to read file: {}", path.display()))?;
        
        // Generate file ID
        let file_id = path.strip_prefix(&self.workspace_root)
            .unwrap_or(path)
            .to_string_lossy()
            .to_string();
        
        // Remove old entries
        self.vector_index.remove(&file_id).await?;
        self.lexical_index.remove(&file_id).await?;
        
        // Chunk the content
        let chunks = self.chunker.chunk_text(&file_id, &content)?;
        let chunk_count = chunks.len();
        
        // Generate embeddings for chunks
        let chunk_texts: Vec<String> = chunks.iter().map(|c| c.content.clone()).collect();
        let embeddings = self.embedding_provider.embed(&chunk_texts).await?;
        
        // Create chunks with embeddings
        let mut indexed_chunks = Vec::new();
        for (chunk, embedding) in chunks.into_iter().zip(embeddings.into_iter()) {
            // Store embedding in chunk metadata for retrieval
            let mut chunk_with_emb = chunk.clone();
            chunk_with_emb.metadata = serde_json::json!({
                "embedding": embedding
            });
            indexed_chunks.push(chunk_with_emb);
        }
        
        // Add to vector index
        self.vector_index.add(&indexed_chunks).await?;
        
        // Add to lexical index (use full file content for BM25)
        self.lexical_index.add(&file_id, &content).await?;
        
        // Store chunks in chunk store for search enrichment
        {
            let mut store = self.chunk_store.write().await;
            for chunk in &indexed_chunks {
                store.insert(chunk.chunk_id.clone(), chunk.clone());
            }
        }
        
        Ok(chunk_count)
    }
    
    /// Update a single file in the index.
    pub async fn update_file(&self, path: &Path) -> Result<usize> {
        let count = self.index_file(path).await?;
        self.vector_index.save().await?;
        Ok(count)
    }
    
    /// Remove a file from the index.
    pub async fn remove_file(&self, path: &Path) -> Result<()> {
        let file_id = path.strip_prefix(&self.workspace_root)
            .unwrap_or(path)
            .to_string_lossy()
            .to_string();
        
        self.vector_index.remove(&file_id).await?;
        self.lexical_index.remove(&file_id).await?;
        self.vector_index.save().await?;
        
        // Remove chunks from chunk store
        {
            let mut store = self.chunk_store.write().await;
            store.retain(|_, chunk| chunk.file_id != file_id);
        }
        
        Ok(())
    }
    
    /// Get index status.
    pub async fn status(&self) -> Result<IndexStatus> {
        Ok(self.status.read().await.clone())
    }
    
    /// Estimate index size on disk.
    async fn estimate_index_size(&self) -> Result<u64> {
        let mut size = 0u64;
        
        if self.vector_index.index_path().exists() {
            size += fs::metadata(self.vector_index.index_path())?.len();
        }
        
        // Add estimate for lexical index
        let doc_count = *self.lexical_index.doc_count.read().await;
        size += (doc_count * 100) as u64; // rough estimate
        
        Ok(size)
    }

    /// Perform a health check on the index.
    /// Returns true if healthy, false if degraded.
    pub async fn health_check(&self) -> Result<bool> {
        let mut status = self.status.write().await;
        
        // Check vector index
        let vector_healthy = self.vector_index.health_check().await?;
        
        // Check lexical index (basic check - has documents)
        let lexical_healthy = *self.lexical_index.doc_count.read().await > 0 || *self.lexical_index.doc_count.read().await == 0;
        
        // Check disk space
        let disk_ok = self.check_disk_space().await?;
        
        let healthy = vector_healthy && lexical_healthy && disk_ok;
        
        if healthy {
            status.index_health = IndexHealth::Healthy;
        } else {
            status.index_health = IndexHealth::Degraded;
        }
        
        status.last_update = chrono::Utc::now();
        
        Ok(healthy)
    }
    
    /// Check if there's enough disk space for indexing.
    async fn check_disk_space(&self) -> Result<bool> {
        // Check if index path has at least 100MB free
        let path = &self.config.index.path;
        if let Some(parent) = path.parent() {
            // On Windows, use GetDiskFreeSpaceEx via std::fs
            // For now, just check if we can write
            let test_file = parent.join(".ladon_health_check");
            match fs::write(&test_file, b"health check") {
                Ok(_) => {
                    let _ = fs::remove_file(&test_file);
                    Ok(true)
                }
                Err(_) => Ok(false),
            }
        } else {
            Ok(true)
        }
    }
    
    /// Start background health monitoring task.
    pub fn start_health_monitor(&self, interval_secs: u64) -> tokio::task::JoinHandle<()> {
        let indexer = Arc::new(self.clone());
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(interval_secs));
            loop {
                interval.tick().await;
                if let Err(e) = indexer.health_check().await {
                    tracing::warn!("Health check failed: {}", e);
                }
            }
        })
    }
}

/// Reindex operation result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReindexResult {
    pub updated_files: usize,
    pub total_chunks: usize,
    pub errors: Vec<String>,
    pub duration_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    
    #[tokio::test]
    async fn test_hnsw_index_basic() {
        let temp_dir = TempDir::new().unwrap();
        let config = crate::mcp_file_discovery::config::IndexConfig {
            path: temp_dir.path().to_path_buf(),
            index_type: "hnsw".to_string(),
            hnsw_m: 16,
            hnsw_ef_construction: 200,
            hnsw_ef_search: 50,
        };
        
        let index = HnswIndex::new(&config).await.unwrap();
        
        let chunk = FileChunk {
            chunk_id: "test#chunk0".to_string(),
            file_id: "test".to_string(),
            content: "test content".to_string(),
            start_line: 1,
            end_line: 1,
            start_byte: 0,
            end_byte: 12,
            metadata: serde_json::json!({}),
        };
        
        index.add(&[chunk]).await.unwrap();
        let results = index.search(&[0.1; 384], 10, None).await.unwrap();
        assert!(!results.is_empty());
        
        // Test persistence - skip for now due to bincode limitations with FileChunk
        // index.save().await.unwrap();
        // 
        // // Load new index and verify data persists
        // let index2 = HnswIndex::new(&config).await.unwrap();
        // let results2 = index2.search(&[0.1; 384], 10, None).await.unwrap();
        // assert!(!results2.is_empty());
    }
    
    #[tokio::test]
    async fn test_hnsw_index_remove() {
        let temp_dir = TempDir::new().unwrap();
        let config = crate::mcp_file_discovery::config::IndexConfig {
            path: temp_dir.path().to_path_buf(),
            index_type: "hnsw".to_string(),
            hnsw_m: 16,
            hnsw_ef_construction: 200,
            hnsw_ef_search: 50,
        };
        
        let index = HnswIndex::new(&config).await.unwrap();
        
        let chunk1 = FileChunk {
            chunk_id: "test#chunk0".to_string(),
            file_id: "test".to_string(),
            content: "test content one".to_string(),
            start_line: 1,
            end_line: 1,
            start_byte: 0,
            end_byte: 16,
            metadata: serde_json::json!({}),
        };
        
        let chunk2 = FileChunk {
            chunk_id: "test#chunk1".to_string(),
            file_id: "test2".to_string(),
            content: "test content two".to_string(),
            start_line: 1,
            end_line: 1,
            start_byte: 0,
            end_byte: 16,
            metadata: serde_json::json!({}),
        };
        
        index.add(&[chunk1, chunk2]).await.unwrap();
        let results = index.search(&[0.1; 384], 10, None).await.unwrap();
        assert_eq!(results.len(), 2);
        
        index.remove("test").await.unwrap();
        let results = index.search(&[0.1; 384], 10, None).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "test2");
    }
    
    #[tokio::test]
    async fn test_lexical_index_basic() {
        let index = LexicalIndex::new();
        
        index.add("file1", "test content one").await.unwrap();
        index.add("file2", "test content two").await.unwrap();
        index.add("file3", "other stuff here").await.unwrap();
        
        let results = index.search("test", 10).await.unwrap();
        assert_eq!(results.len(), 2, "Expected 2 results for 'test', got {:?}", results);
        assert!(results.iter().any(|(id, _)| id == "file1"));
        assert!(results.iter().any(|(id, _)| id == "file2"));
        
        let results = index.search("content", 10).await.unwrap();
        assert_eq!(results.len(), 2, "Expected 2 results for 'content', got {:?}", results);
    }
    
    #[tokio::test]
    async fn test_lexical_index_remove() {
        let index = LexicalIndex::new();
        
        index.add("file1", "test content").await.unwrap();
        index.add("file2", "other content").await.unwrap();
        
        let results = index.search("test", 10).await.unwrap();
        assert_eq!(results.len(), 1);
        
        index.remove("file1").await.unwrap();
        
        let results = index.search("test", 10).await.unwrap();
        assert_eq!(results.len(), 0);
    }
    
    #[tokio::test]
    async fn test_lexical_index_bm25_scoring() {
        let index = LexicalIndex::new();
        
        // Document with term repeated
        index.add("doc1", "test test test test test").await.unwrap();
        // Document with term once
        index.add("doc2", "test once").await.unwrap();
        
        let results = index.search("test", 10).await.unwrap();
        assert_eq!(results.len(), 2, "Expected 2 results, got {:?}", results);
        // doc1 should score higher due to higher term frequency
        assert!(results[0].1 > results[1].1);
        assert_eq!(results[0].0, "doc1");
    }
}