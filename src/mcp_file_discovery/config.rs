use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

/// Debug placeholder for a secret: shows whether one is set, never its value.
fn redacted(secret: &Option<String>) -> &'static str {
    match secret {
        Some(_) => "Some(<redacted>)",
        None => "None",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDiscoveryConfig {
    pub workspace_root: PathBuf,
    pub index_path: PathBuf,
    pub embedding: EmbeddingConfig,
    pub chunker: ChunkerConfig,
    pub vector_index: VectorIndexConfig,
    pub lexical_index: LexicalIndexConfig,
    pub search: SearchConfig,
    pub reranker: RerankerConfig,
    pub watcher: WatcherConfig,
    pub a2a: A2AConfig,
}

impl Default for FileDiscoveryConfig {
    fn default() -> Self {
        Self {
            workspace_root: PathBuf::from("."),
            index_path: PathBuf::from(".ladon/file_discovery"),
            embedding: EmbeddingConfig::default(),
            chunker: ChunkerConfig::default(),
            vector_index: VectorIndexConfig::default(),
            lexical_index: LexicalIndexConfig::default(),
            search: SearchConfig::default(),
            reranker: RerankerConfig::default(),
            watcher: WatcherConfig::default(),
            a2a: A2AConfig::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EmbeddingConfig {
    pub provider: EmbeddingProviderType,
    pub model_name: String,
    pub dimension: usize,
    pub batch_size: usize,
    pub max_seq_len: usize,
    pub local_model_path: Option<PathBuf>,
    pub remote_api_base: Option<String>,
    pub remote_api_key: Option<String>,
    pub pooling: PoolingStrategy,
    pub normalize: bool,
}

// Manual Debug: `remote_api_key` must never reach logs or error text.
impl fmt::Debug for EmbeddingConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbeddingConfig")
            .field("provider", &self.provider)
            .field("model_name", &self.model_name)
            .field("dimension", &self.dimension)
            .field("batch_size", &self.batch_size)
            .field("max_seq_len", &self.max_seq_len)
            .field("local_model_path", &self.local_model_path)
            .field("remote_api_base", &self.remote_api_base)
            .field("remote_api_key", &format_args!("{}", redacted(&self.remote_api_key)))
            .field("pooling", &self.pooling)
            .field("normalize", &self.normalize)
            .finish()
    }
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            provider: EmbeddingProviderType::LocalOnnx,
            model_name: "bge-small-en-v1.5".to_string(),
            dimension: 384,
            batch_size: 32,
            max_seq_len: 512,
            local_model_path: None,
            remote_api_base: None,
            remote_api_key: None,
            pooling: PoolingStrategy::Mean,
            normalize: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingProviderType {
    LocalOnnx,
    RemoteApi,
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PoolingStrategy {
    Mean,
    Cls,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkerConfig {
    pub chunk_size: usize,
    pub chunk_overlap: usize,
    pub min_chunk_size: usize,
    pub use_code_structure: bool,
}

impl Default for ChunkerConfig {
    fn default() -> Self {
        Self {
            chunk_size: 512,
            chunk_overlap: 64,
            min_chunk_size: 50,
            use_code_structure: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorIndexConfig {
    pub m: usize,
    pub ef_construction: usize,
    pub ef_search: usize,
    pub distance_metric: DistanceMetric,
}

impl Default for VectorIndexConfig {
    fn default() -> Self {
        Self {
            m: 16,
            ef_construction: 200,
            ef_search: 50,
            distance_metric: DistanceMetric::Cosine,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DistanceMetric {
    Cosine,
    L2,
    InnerProduct,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LexicalIndexConfig {
    pub k1: f32,
    pub b: f32,
    pub tokenizer: TokenizerType,
}

impl Default for LexicalIndexConfig {
    fn default() -> Self {
        Self {
            k1: 1.2,
            b: 0.75,
            tokenizer: TokenizerType::Simple,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TokenizerType {
    Simple,
    Unicode,
    EmbeddingCompatible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    pub default_alpha: f32,
    pub default_top_k: usize,
    pub max_top_k: usize,
    pub rerank_top_k: usize,
    pub enable_rerank_by_default: bool,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            default_alpha: 0.7,
            default_top_k: 10,
            max_top_k: 100,
            rerank_top_k: 50,
            enable_rerank_by_default: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatcherConfig {
    pub debounce_ms: u64,
    pub ignored_patterns: Vec<String>,
    pub watch_hidden: bool,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            debounce_ms: 500,
            ignored_patterns: vec![
                ".git/**".to_string(),
                ".ladon/**".to_string(),
                "target/**".to_string(),
                "node_modules/**".to_string(),
                "*.tmp".to_string(),
                "*.log".to_string(),
            ],
            watch_hidden: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct A2AConfig {
    pub discovery_addr: String,
    pub discovery_port: u16,
    pub tcp_port: u16,
    pub ttl_seconds: u64,
    pub max_peers: usize,
    pub query_timeout_ms: u64,
    /// Interface the TCP server and the discovery receiver bind to. Loopback by default.
    #[serde(default = "default_a2a_bind_addr")]
    pub bind_addr: IpAddr,
    /// Explicit opt-in required before `bind_addr` may be a non-loopback address.
    #[serde(default)]
    pub allow_non_loopback: bool,
    /// Shared secret every TCP request must carry. Required when bound to a non-loopback
    /// address; checked whenever it is set.
    #[serde(default)]
    pub auth_token: Option<String>,
}

fn default_a2a_bind_addr() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

// Manual Debug: `auth_token` must never reach logs or error text.
impl fmt::Debug for A2AConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("A2AConfig")
            .field("discovery_addr", &self.discovery_addr)
            .field("discovery_port", &self.discovery_port)
            .field("tcp_port", &self.tcp_port)
            .field("ttl_seconds", &self.ttl_seconds)
            .field("max_peers", &self.max_peers)
            .field("query_timeout_ms", &self.query_timeout_ms)
            .field("bind_addr", &self.bind_addr)
            .field("allow_non_loopback", &self.allow_non_loopback)
            .field("auth_token", &format_args!("{}", redacted(&self.auth_token)))
            .finish()
    }
}

impl Default for A2AConfig {
    fn default() -> Self {
        Self {
            discovery_addr: "239.255.0.1".to_string(),
            discovery_port: 5353,
            tcp_port: 5354,
            ttl_seconds: 300,
            max_peers: 50,
            query_timeout_ms: 5000,
            bind_addr: default_a2a_bind_addr(),
            allow_non_loopback: false,
            auth_token: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RerankerConfig {
    pub provider: RerankerProviderType,
    pub model_name: String,
    pub local_model_path: Option<PathBuf>,
    pub remote_api_base: Option<String>,
    pub remote_api_key: Option<String>,
    pub max_seq_len: usize,
    pub batch_size: usize,
}

// Manual Debug: `remote_api_key` must never reach logs or error text.
impl fmt::Debug for RerankerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RerankerConfig")
            .field("provider", &self.provider)
            .field("model_name", &self.model_name)
            .field("local_model_path", &self.local_model_path)
            .field("remote_api_base", &self.remote_api_base)
            .field("remote_api_key", &format_args!("{}", redacted(&self.remote_api_key)))
            .field("max_seq_len", &self.max_seq_len)
            .field("batch_size", &self.batch_size)
            .finish()
    }
}

impl Default for RerankerConfig {
    fn default() -> Self {
        Self {
            provider: RerankerProviderType::LocalCrossEncoder,
            model_name: "bge-reranker-base".to_string(),
            local_model_path: None,
            remote_api_base: None,
            remote_api_key: None,
            max_seq_len: 512,
            batch_size: 16,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RerankerProviderType {
    LocalCrossEncoder,
    LlmBased,
    Custom,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_api_keys_and_token() {
        let embedding = EmbeddingConfig {
            remote_api_key: Some("sk-embed-secret".to_string()),
            ..EmbeddingConfig::default()
        };
        let reranker = RerankerConfig {
            remote_api_key: Some("sk-rerank-secret".to_string()),
            ..RerankerConfig::default()
        };
        let a2a = A2AConfig {
            auth_token: Some("a2a-shared-secret".to_string()),
            ..A2AConfig::default()
        };
        let all = format!(
            "{:?} {:?} {:?}",
            FileDiscoveryConfig { embedding, reranker, a2a, ..FileDiscoveryConfig::default() },
            EmbeddingConfig::default(),
            RerankerConfig::default()
        );
        assert!(!all.contains("sk-embed-secret"));
        assert!(!all.contains("sk-rerank-secret"));
        assert!(!all.contains("a2a-shared-secret"));
        assert!(all.contains("<redacted>"));
        assert!(all.contains("remote_api_key: None"));
    }

    #[test]
    fn a2a_defaults_to_loopback_without_opt_in() {
        let config = A2AConfig::default();
        assert!(config.bind_addr.is_loopback());
        assert!(!config.allow_non_loopback);
        assert!(config.auth_token.is_none());
    }

    #[test]
    fn a2a_config_without_new_fields_deserializes_to_loopback() {
        let json = r#"{"discovery_addr":"239.255.0.1","discovery_port":5353,"tcp_port":5354,
            "ttl_seconds":300,"max_peers":50,"query_timeout_ms":5000}"#;
        let config: A2AConfig = serde_json::from_str(json).unwrap();
        assert!(config.bind_addr.is_loopback());
        assert!(!config.allow_non_loopback);
    }
}
