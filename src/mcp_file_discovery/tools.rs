use super::config::FileDiscoveryConfig;
use super::FileDiscoveryEngine;
use super::search::{SearchMode, SearchFilters, SearchResponse, SimilarRequest, SimilarResponse};
use super::index::IndexStats;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReindexMode {
    Full,
    Incremental,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReindexResult {
    pub updated_files: usize,
    pub total_chunks: usize,
    pub errors: Vec<String>,
    pub duration_ms: u64,
    pub mode: ReindexMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStatus {
    pub vector_index: IndexStats,
    pub lexical_index: IndexStats,
    pub health: HealthStatus,
    pub pending_updates: usize,
    pub last_reindex: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Rebuilding,
    Corrupted,
}

pub struct FileDiscoveryTools {
    engine: Arc<Mutex<FileDiscoveryEngine>>,
}

impl FileDiscoveryTools {
    pub fn new(engine: Arc<Mutex<FileDiscoveryEngine>>) -> Self {
        Self { engine }
    }

    pub fn tool_descriptors() -> Vec<Value> {
        vec![
            Self::search_descriptor(),
            Self::similar_descriptor(),
            Self::rerank_descriptor(),
            Self::reindex_descriptor(),
            Self::index_status_descriptor(),
            Self::a2a_query_descriptor(),
            Self::a2a_advertise_descriptor(),
        ]
    }

    fn search_descriptor() -> Value {
        json!({
            "name": "file_discovery_search",
            "description": "Search files using semantic, lexical, or hybrid search",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query"},
                    "mode": {"type": "string", "enum": ["semantic", "lexical", "hybrid"], "default": "hybrid"},
                    "alpha": {"type": "number", "minimum": 0.0, "maximum": 1.0, "default": 0.7},
                    "top_k": {"type": "integer", "minimum": 1, "maximum": 100, "default": 10},
                    "filters": {
                        "type": "object",
                        "properties": {
                            "path_prefix": {"type": "string"},
                            "file_types": {"type": "array", "items": {"type": "string"}},
                            "modified_after": {"type": "string", "format": "date-time"},
                            "modified_before": {"type": "string", "format": "date-time"},
                            "size_min": {"type": "integer"},
                            "size_max": {"type": "integer"}
                        }
                    },
                    "rerank": {"type": "boolean", "default": false}
                },
                "required": ["query"]
            }
        })
    }

    fn similar_descriptor() -> Value {
        json!({
            "name": "file_discovery_similar",
            "description": "Find files similar to a given file or content",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_id": {"type": "string"},
                    "content": {"type": "string"},
                    "top_k": {"type": "integer", "minimum": 1, "maximum": 100, "default": 10},
                    "mode": {"type": "string", "enum": ["semantic", "lexical", "hybrid"], "default": "hybrid"},
                    "alpha": {"type": "number", "minimum": 0.0, "maximum": 1.0, "default": 0.7},
                    "filters": {
                        "type": "object",
                        "properties": {
                            "path_prefix": {"type": "string"},
                            "file_types": {"type": "array", "items": {"type": "string"}},
                            "modified_after": {"type": "string", "format": "date-time"},
                            "modified_before": {"type": "string", "format": "date-time"},
                            "size_min": {"type": "integer"},
                            "size_max": {"type": "integer"}
                        }
                    }
                },
                "oneOf": [
                    {"required": ["file_id"]},
                    {"required": ["content"]}
                ]
            }
        })
    }

    fn rerank_descriptor() -> Value {
        json!({
            "name": "file_discovery_rerank",
            "description": "Rerank search results using a cross-encoder or LLM",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "results": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "file_id": {"type": "string"},
                                "file_path": {"type": "string"},
                                "chunk_index": {"type": "integer"},
                                "content": {"type": "string"},
                                "combined_score": {"type": "number"}
                            },
                            "required": ["file_id", "file_path", "chunk_index", "content", "combined_score"]
                        }
                    },
                    "top_k": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10},
                    "model": {"type": "string"}
                },
                "required": ["query", "results"]
            }
        })
    }

    fn reindex_descriptor() -> Value {
        json!({
            "name": "file_discovery_reindex",
            "description": "Reindex files (full or incremental)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["full", "incremental"], "default": "incremental"},
                    "paths": {"type": "array", "items": {"type": "string"}}
                }
            }
        })
    }

    fn index_status_descriptor() -> Value {
        json!({
            "name": "file_discovery_index_status",
            "description": "Get index health and statistics",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        })
    }

    fn a2a_query_descriptor() -> Value {
        json!({
            "name": "file_discovery_a2a_query",
            "description": "Broadcast query to A2A peers and merge results",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "mode": {"type": "string", "enum": ["semantic", "lexical", "hybrid"], "default": "hybrid"},
                    "alpha": {"type": "number", "minimum": 0.0, "maximum": 1.0, "default": 0.7},
                    "top_k": {"type": "integer", "minimum": 1, "maximum": 100, "default": 10},
                    "filters": {
                        "type": "object",
                        "properties": {
                            "path_prefix": {"type": "string"},
                            "file_types": {"type": "array", "items": {"type": "string"}},
                            "modified_after": {"type": "string", "format": "date-time"},
                            "modified_before": {"type": "string", "format": "date-time"},
                            "size_min": {"type": "integer"},
                            "size_max": {"type": "integer"}
                        }
                    },
                    "rerank": {"type": "boolean", "default": false}
                },
                "required": ["query"]
            }
        })
    }

    fn a2a_advertise_descriptor() -> Value {
        json!({
            "name": "file_discovery_a2a_advertise",
            "description": "Advertise local capabilities to A2A peers",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        })
    }

    pub async fn handle_search(&self, args: Value) -> Result<Value> {
        let query = args["query"].as_str().unwrap_or("").to_string();
        let mode = match args["mode"].as_str().unwrap_or("hybrid") {
            "semantic" => SearchMode::Semantic,
            "lexical" => SearchMode::Lexical,
            _ => SearchMode::Hybrid,
        };
        let alpha = args["alpha"].as_f64().map(|v| v as f32);
        let top_k = args["top_k"].as_u64().unwrap_or(10) as usize;
        let rerank = args["rerank"].as_bool().unwrap_or(false);

        let filters = if let Some(f) = args.get("filters") {
            Some(SearchFilters {
                path_prefix: f["path_prefix"].as_str().map(String::from),
                file_types: f["file_types"].as_array().map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect()),
                modified_after: f["modified_after"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&chrono::Utc)),
                modified_before: f["modified_before"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&chrono::Utc)),
                size_min: f["size_min"].as_u64(),
                size_max: f["size_max"].as_u64(),
            })
        } else {
            None
        };

        let engine = self.engine.lock().unwrap();
        let response = engine.ranker.search(&query, mode, alpha, top_k, filters, rerank).await?;

        Ok(json!({
            "results": response.results,
            "total_hits": response.total_hits,
            "query": response.query,
            "mode": response.mode,
            "alpha": response.alpha,
            "took_ms": response.took_ms
        }))
    }

    pub async fn handle_similar(&self, args: Value) -> Result<Value> {
        let file_id = args["file_id"].as_str().map(String::from);
        let content = args["content"].as_str().map(String::from);
        let top_k = args["top_k"].as_u64().unwrap_or(10) as usize;
        let mode = match args["mode"].as_str().unwrap_or("hybrid") {
            "semantic" => SearchMode::Semantic,
            "lexical" => SearchMode::Lexical,
            _ => SearchMode::Hybrid,
        };
        let alpha = args["alpha"].as_f64().map(|v| v as f32);

        let filters = if let Some(f) = args.get("filters") {
            Some(SearchFilters {
                path_prefix: f["path_prefix"].as_str().map(String::from),
                file_types: f["file_types"].as_array().map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect()),
                modified_after: f["modified_after"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&chrono::Utc)),
                modified_before: f["modified_before"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&chrono::Utc)),
                size_min: f["size_min"].as_u64(),
                size_max: f["size_max"].as_u64(),
            })
        } else {
            None
        };

        let request = SimilarRequest {
            file_id,
            content,
            top_k,
            mode,
            alpha,
            filters,
        };

        let engine = self.engine.lock().unwrap();
        let response = engine.ranker.similar(request).await?;

        Ok(json!({
            "results": response.results,
            "total_hits": response.total_hits,
            "took_ms": response.took_ms
        }))
    }

    pub async fn handle_rerank(&self, args: Value) -> Result<Value> {
        let query = args["query"].as_str().unwrap_or("").to_string();
        let results: Vec<super::search::SearchResult> = serde_json::from_value(args["results"].clone())?;
        let top_k = args["top_k"].as_u64().unwrap_or(10) as usize;

        let engine = self.engine.lock().unwrap();
        if let Some(reranker) = &engine.reranker {
            let mut results = results;
            super::reranker::rerank_search_results(reranker.as_ref(), &query, &mut results, top_k).await?;

            Ok(json!({
                "results": results,
                "reranked": true
            }))
        } else {
            Ok(json!({
                "results": results,
                "reranked": false,
                "error": "No reranker configured"
            }))
        }
    }

    pub async fn handle_reindex(&self, args: Value) -> Result<Value> {
        let mode = match args["mode"].as_str().unwrap_or("incremental") {
            "full" => ReindexMode::Full,
            _ => ReindexMode::Incremental,
        };

        let paths: Vec<PathBuf> = args["paths"]
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(PathBuf::from)).collect())
            .unwrap_or_default();

        let mut engine = self.engine.lock().unwrap();
        let result = match mode {
            ReindexMode::Full => {
                engine.reindex_full().await?
            }
            ReindexMode::Incremental => {
                engine.reindex_incremental(paths).await?
            }
        };

        Ok(json!({
            "updated_files": result.updated_files,
            "total_chunks": result.total_chunks,
            "errors": result.errors,
            "duration_ms": result.duration_ms,
            "mode": result.mode
        }))
    }

    pub async fn handle_index_status(&self, _args: Value) -> Result<Value> {
        let engine = self.engine.lock().unwrap();
        let (vector_stats, lexical_stats) = engine.indexer.lock().unwrap().stats();

        Ok(json!({
            "vector_index": {
                "total_chunks": vector_stats.total_chunks,
                "indexed_files": vector_stats.indexed_files,
                "dimension": vector_stats.dimension
            },
            "lexical_index": {
                "total_chunks": lexical_stats.total_chunks,
                "indexed_files": lexical_stats.indexed_files
            },
            "health": "healthy",
            "pending_updates": 0,
            "last_reindex": chrono::Utc::now()
        }))
    }

    pub async fn handle_a2a_query(&self, args: Value) -> Result<Value> {
        let query = args["query"].as_str().unwrap_or("").to_string();
        let mode = match args["mode"].as_str().unwrap_or("hybrid") {
            "semantic" => SearchMode::Semantic,
            "lexical" => SearchMode::Lexical,
            _ => SearchMode::Hybrid,
        };
        let alpha = args["alpha"].as_f64().map(|v| v as f32);
        let top_k = args["top_k"].as_u64().unwrap_or(10) as usize;
        let rerank = args["rerank"].as_bool().unwrap_or(false);

        let filters = if let Some(f) = args.get("filters") {
            Some(SearchFilters {
                path_prefix: f["path_prefix"].as_str().map(String::from),
                file_types: f["file_types"].as_array().map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect()),
                modified_after: f["modified_after"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&chrono::Utc)),
                modified_before: f["modified_before"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&chrono::Utc)),
                size_min: f["size_min"].as_u64(),
                size_max: f["size_max"].as_u64(),
            })
        } else {
            None
        };

        let engine = self.engine.lock().unwrap();
        if let Some(gateway) = &engine.a2a_gateway {
            let responses = gateway.query_peers(&query, mode, alpha, top_k, filters, rerank).await?;
            let merged = super::a2a::ResponseMerger::merge(responses, top_k);

            Ok(json!({
                "results": merged,
                "total_hits": merged.len(),
                "query": query,
                "peers_queried": gateway.peers().len()
            }))
        } else {
            Ok(json!({
                "results": [],
                "total_hits": 0,
                "query": query,
                "error": "A2A gateway not started"
            }))
        }
    }

    pub async fn handle_a2a_advertise(&self, _args: Value) -> Result<Value> {
        let engine = self.engine.lock().unwrap();
        if let Some(gateway) = &engine.a2a_gateway {
            Ok(json!({
                "peer_id": gateway.local_peer_id(),
                "peers": gateway.peers().len()
            }))
        } else {
            Ok(json!({
                "error": "A2A gateway not started"
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tool_descriptors() {
        let descriptors = FileDiscoveryTools::tool_descriptors();
        assert_eq!(descriptors.len(), 7);
        
        let names: Vec<String> = descriptors.iter()
            .map(|d| d["name"].as_str().unwrap().to_string())
            .collect();
        
        assert!(names.contains(&"file_discovery_search".to_string()));
        assert!(names.contains(&"file_discovery_similar".to_string()));
        assert!(names.contains(&"file_discovery_rerank".to_string()));
        assert!(names.contains(&"file_discovery_reindex".to_string()));
        assert!(names.contains(&"file_discovery_index_status".to_string()));
        assert!(names.contains(&"file_discovery_a2a_query".to_string()));
        assert!(names.contains(&"file_discovery_a2a_advertise".to_string()));
    }

    #[test]
    fn test_reindex_mode_serialization() {
        let mode = ReindexMode::Full;
        let json = serde_json::to_value(&mode).unwrap();
        assert_eq!(json, "full");

        let mode = ReindexMode::Incremental;
        let json = serde_json::to_value(&mode).unwrap();
        assert_eq!(json, "incremental");
    }
}