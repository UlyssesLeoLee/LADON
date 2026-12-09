use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use anyhow::Result;

/// Configuration for the file indexer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexerConfig {
    pub index_path: String,
    pub chunk_size: usize,
    pub chunk_overlap: usize,
    pub ignored_patterns: Vec<String>,
}

impl Default for IndexerConfig {
    fn default() -> Self {
        Self {
            index_path: ".ladon/index".to_string(),
            chunk_size: 512,
            chunk_overlap: 50,
            ignored_patterns: vec![
                ".git/**".to_string(),
                "target/**".to_string(),
                "*.log".to_string(),
            ],
        }
    }
}

/// A file entry in the index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub id: String,
    pub path: String,
    pub content_hash: String,
    pub chunk_count: usize,
    pub last_modified: chrono::DateTime<chrono::Utc>,
}

/// Search query parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    pub mode: SearchMode,
    pub top_k: usize,
    pub filters: SearchFilters,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SearchMode {
    Semantic,
    Lexical,
    Hybrid,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SearchFilters {
    pub path_prefix: Option<String>,
    pub file_types: Option<Vec<String>>,
    pub modified_after: Option<chrono::DateTime<chrono::Utc>>,
    pub modified_before: Option<chrono::DateTime<chrono::Utc>>,
}

/// Search result with relevance scores.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub file_id: String,
    pub path: String,
    pub score: f32,
    pub semantic_score: f32,
    pub lexical_score: f32,
    pub matched_chunks: Vec<MatchedChunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchedChunk {
    pub chunk_id: String,
    pub text: String,
    pub start_line: u32,
    pub end_line: u32,
    pub score: f32,
}

/// Main indexer struct.
pub struct Indexer {
    config: IndexerConfig,
    files: HashMap<String, FileEntry>,
}

impl Indexer {
    pub fn new(config: IndexerConfig) -> Self {
        Self {
            config,
            files: HashMap::new(),
        }
    }

    pub async fn index_file(&mut self, path: &str, content: &str) -> Result<()> {
        let file_id = self.compute_file_id(path);
        let content_hash = self.compute_hash(content);
        let chunks = self.chunk_content(content);
        
        let entry = FileEntry {
            id: file_id.clone(),
            path: path.to_string(),
            content_hash,
            chunk_count: chunks.len(),
            last_modified: chrono::Utc::now(),
        };
        
        self.files.insert(file_id, entry);
        Ok(())
    }

    pub async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResult>> {
        // Simplified search implementation for testing
        let mut results = Vec::new();
        
        for entry in self.files.values() {
            if query.filters.path_prefix.as_ref().map_or(true, |prefix| entry.path.starts_with(prefix)) {
                let score = self.compute_relevance(&query.query, entry);
                if score > 0.0 {
                    results.push(SearchResult {
                        file_id: entry.id.clone(),
                        path: entry.path.clone(),
                        score,
                        semantic_score: score * 0.7,
                        lexical_score: score * 0.3,
                        matched_chunks: vec![],
                    });
                }
            }
        }
        
        results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());
        results.truncate(query.top_k);
        Ok(results)
    }

    fn compute_file_id(&self, path: &str) -> String {
        format!("file-{}", self.compute_hash(path))
    }

    fn compute_hash(&self, content: &str) -> String {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        content.hash(&mut hasher);
        format!("{:x}", hasher.finish())
    }

    fn chunk_content(&self, content: &str) -> Vec<String> {
        let lines: Vec<&str> = content.lines().collect();
        let mut chunks = Vec::new();
        
        for window in lines.chunks(self.config.chunk_size) {
            chunks.push(window.join("\n"));
        }
        
        chunks
    }

    fn compute_relevance(&self, query: &str, entry: &FileEntry) -> f32 {
        // Simple keyword matching for testing
        let query_lower = query.to_lowercase();
        let path_lower = entry.path.to_lowercase();
        
        if path_lower.contains(&query_lower) {
            0.9
        } else if entry.path.contains(&query) {
            0.7
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_indexer_basic() {
        let config = IndexerConfig::default();
        let mut indexer = Indexer::new(config);
        
        indexer.index_file("src/main.rs", "fn main() { println!(\"hello\"); }").await.unwrap();
        indexer.index_file("src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }").await.unwrap();
        
        let query = SearchQuery {
            query: "main".to_string(),
            mode: SearchMode::Lexical,
            top_k: 10,
            filters: SearchFilters::default(),
        };
        
        let results = indexer.search(&query).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].path, "src/main.rs");
    }
}
