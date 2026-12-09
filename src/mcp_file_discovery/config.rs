//! Configuration for file discovery MCP.

use std::path::{Path, PathBuf};
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Main configuration structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub embedding: EmbeddingConfig,
    pub index: IndexConfig,
    pub lexical: LexicalConfig,
    pub hybrid: HybridConfig,
    pub reranker: RerankerConfig,
    pub a2a: A2AConfig,
    pub watcher: WatcherConfig,
}

impl Config {
    /// Load configuration from `.ladon/file_discovery.toml` or return defaults.
    pub fn load(workspace_root: &Path) -> Result<Self> {
        let config_path = workspace_root.join(".ladon").join("file_discovery.toml");
        if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)?;
            let mut config: Config = toml::from_str(&content)?;
            config.resolve_paths(workspace_root);
            Ok(config)
        } else {
            Ok(Self::default())
        }
    }

    /// Save configuration to file.
    pub fn save(&self, workspace_root: &Path) -> Result<()> {
        let config_dir = workspace_root.join(".ladon");
        std::fs::create_dir_all(&config_dir)?;
        let config_path = config_dir.join("file_discovery.toml");
        let content = toml::to_string_pretty(self)?;
        std::fs::write(config_path, content)?;
        Ok(())
    }

    /// Resolve relative paths to absolute paths.
    fn resolve_paths(&mut self, workspace_root: &Path) {
        self.index.path = workspace_root.join(&self.index.path);
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            embedding: EmbeddingConfig::default(),
            index: IndexConfig::default(),
            lexical: LexicalConfig::default(),
            hybrid: HybridConfig::default(),
            reranker: RerankerConfig::default(),
            a2a: A2AConfig::default(),
            watcher: WatcherConfig::default(),
        }
    }
}

/// Embedding model configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingConfig {
    /// Model specification: "local:model-name" or "remote:url"
    pub model: String,
    /// Embedding dimensions
    pub dimensions: usize,
    /// Batch size for embedding generation
    pub batch_size: usize,
    /// Chunk size in tokens
    pub chunk_size: usize,
    /// Chunk overlap in tokens
    pub chunk_overlap: usize,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            model: "local:bge-small-en-v1.5".to_string(),
            dimensions: 384,
            batch_size: 32,
            chunk_size: 512,
            chunk_overlap: 50,
        }
    }
}

/// Vector index configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexConfig {
    /// Index type: "hnsw" or "faiss"
    pub index_type: String,
    /// HNSW M parameter
    pub hnsw_m: usize,
    /// HNSW ef_construction
    pub hnsw_ef_construction: usize,
    /// HNSW ef_search
    pub hnsw_ef_search: usize,
    /// Index storage path
    pub path: PathBuf,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            index_type: "hnsw".to_string(),
            hnsw_m: 16,
            hnsw_ef_construction: 200,
            hnsw_ef_search: 100,
            path: PathBuf::from(".ladon/file_discovery/index"),
        }
    }
}

/// Lexical (BM25) index configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LexicalConfig {
    pub enabled: bool,
    pub bm25_k1: f32,
    pub bm25_b: f32,
}

impl Default for LexicalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bm25_k1: 1.2,
            bm25_b: 0.75,
        }
    }
}

/// Hybrid search configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HybridConfig {
    /// Default semantic weight (0.0 = lexical only, 1.0 = semantic only)
    pub default_alpha: f32,
}

impl Default for HybridConfig {
    fn default() -> Self {
        Self { default_alpha: 0.7 }
    }
}

/// Reranker configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankerConfig {
    pub enabled: bool,
    /// Model: "local:model-name" or path to ONNX file
    pub model: String,
    pub batch_size: usize,
}

impl Default for RerankerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            model: "local:bge-reranker-base".to_string(),
            batch_size: 16,
        }
    }
}

/// A2A (Agent-to-Agent) configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2AConfig {
    pub enabled: bool,
    /// Listen address for incoming A2A connections
    pub listen_addr: String,
    /// Multicast discovery address
    pub discovery_addr: String,
    /// TTL for peer advertisements (seconds)
    pub ttl_seconds: u64,
    /// Maximum number of peers
    pub max_peers: usize,
}

impl Default for A2AConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            listen_addr: "127.0.0.1:0".to_string(),
            discovery_addr: "224.0.0.1:9876".to_string(),
            ttl_seconds: 300,
            max_peers: 10,
        }
    }
}

/// File watcher configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatcherConfig {
    /// Whether the watcher is enabled
    pub enabled: bool,
    /// Debounce time in milliseconds
    pub debounce_ms: u64,
    /// Glob patterns to ignore
    pub ignored_patterns: Vec<String>,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            debounce_ms: 500,
            ignored_patterns: vec![
                "**/target/**".to_string(),
                "**/.git/**".to_string(),
                "**/node_modules/**".to_string(),
                "**/*.lock".to_string(),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.embedding.dimensions, 384);
        assert_eq!(config.hybrid.default_alpha, 0.7);
        assert!(config.a2a.enabled);
    }

    #[test]
    fn test_config_load_save() {
        let dir = tempdir().unwrap();
        let workspace = dir.path();
        
        let config = Config::default();
        config.save(workspace).unwrap();
        
        let loaded = Config::load(workspace).unwrap();
        assert_eq!(loaded.embedding.dimensions, config.embedding.dimensions);
    }

    #[test]
    fn test_config_toml_roundtrip() {
        let config = Config::default();
        let toml = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml).unwrap();
        assert_eq!(parsed.embedding.model, config.embedding.model);
    }

    #[test]
    fn test_embedding_config_defaults() {
        let config = EmbeddingConfig::default();
        assert_eq!(config.model, "local:bge-small-en-v1.5");
        assert_eq!(config.dimensions, 384);
        assert_eq!(config.batch_size, 32);
        assert_eq!(config.chunk_size, 512);
        assert_eq!(config.chunk_overlap, 50);
    }

    #[test]
    fn test_index_config_defaults() {
        let config = IndexConfig::default();
        assert_eq!(config.index_type, "hnsw");
        assert_eq!(config.hnsw_m, 16);
        assert_eq!(config.hnsw_ef_construction, 200);
        assert_eq!(config.hnsw_ef_search, 100);
    }

    #[test]
    fn test_lexical_config_defaults() {
        let config = LexicalConfig::default();
        assert!(config.enabled);
        assert_eq!(config.bm25_k1, 1.2);
        assert_eq!(config.bm25_b, 0.75);
    }

    #[test]
    fn test_hybrid_config_defaults() {
        let config = HybridConfig::default();
        assert_eq!(config.default_alpha, 0.7);
    }

    #[test]
    fn test_reranker_config_defaults() {
        let config = RerankerConfig::default();
        assert!(config.enabled);
        assert_eq!(config.model, "local:bge-reranker-base");
        assert_eq!(config.batch_size, 16);
    }

    #[test]
    fn test_a2a_config_defaults() {
        let config = A2AConfig::default();
        assert!(config.enabled);
        assert_eq!(config.listen_addr, "127.0.0.1:0");
        assert_eq!(config.discovery_addr, "224.0.0.1:9876");
        assert_eq!(config.ttl_seconds, 300);
        assert_eq!(config.max_peers, 10);
    }

    #[test]
    fn test_watcher_config_defaults() {
        let config = WatcherConfig::default();
        assert!(config.enabled);
        assert_eq!(config.debounce_ms, 500);
        assert_eq!(config.ignored_patterns.len(), 4);
        assert!(config.ignored_patterns.contains(&"**/target/**".to_string()));
        assert!(config.ignored_patterns.contains(&"**/.git/**".to_string()));
    }

    #[test]
    fn test_config_load_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(dir.path()).unwrap();
        // Should return defaults when file doesn't exist
        assert_eq!(config.embedding.dimensions, 384);
    }

    #[test]
    fn test_config_save_creates_directory() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path();
        
        let config = Config::default();
        config.save(workspace).unwrap();
        
        let config_file = workspace.join(".ladon").join("file_discovery.toml");
        assert!(config_file.exists());
        
        let content = fs::read_to_string(&config_file).unwrap();
        assert!(content.contains("embedding"));
        assert!(content.contains("index"));
    }

    #[test]
    fn test_config_path_resolution() {
        let mut config = Config::default();
        let workspace = tempfile::tempdir().unwrap();
        let workspace_path = workspace.path();
        
        // Path should be relative initially
        assert!(config.index.path.is_relative());
        
        config.resolve_paths(workspace_path);
        
        // Path should now be absolute
        assert!(config.index.path.is_absolute());
        assert!(config.index.path.starts_with(workspace_path));
    }
}