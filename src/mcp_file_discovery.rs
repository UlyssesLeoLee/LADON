//! AI-assisted file discovery MCP server.
//!
//! Provides intelligent file discovery capabilities for AI agents using semantic search,
//! vector embeddings, hybrid ranking, pluggable rerankers, and A2A collaboration.

#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

pub mod a2a;
pub mod chunker;
pub mod config;
pub mod embedding;
pub mod index;
pub mod reranker;
pub mod search;
pub mod watcher;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use crate::mcp::{ServerInfo, ToolCall, ToolHost};
use serde_json::{json, Map, Value};

/// The file discovery tool host implementing the MCP ToolHost trait.
pub struct FileDiscoveryHost {
    config: Arc<config::Config>,
    search_engine: Arc<search::SearchEngine>,
    indexer: Arc<index::Indexer>,
    watcher: Arc<watcher::FileWatcher>,
    a2a_gateway: Option<Arc<a2a::A2AGateway>>,
}

impl FileDiscoveryHost {
    /// Create a new file discovery host.
    pub async fn new(workspace_root: std::path::PathBuf) -> Result<Self> {
        let config = Arc::new(config::Config::load(&workspace_root)?);
        let search_engine = Arc::new(search::SearchEngine::new(&config).await?);
        let search_engine_for_indexer = Arc::clone(&search_engine);
        let indexer = Arc::new(index::Indexer::new(&config, &search_engine_for_indexer).await?);
        let watcher_config = Arc::new(config.watcher.clone());
        let watcher = Arc::new(watcher::FileWatcher::new(&watcher_config, Arc::clone(&indexer)).await?);
        
        let a2a_gateway = if config.a2a.enabled {
            let a2a_config = Arc::new(config.a2a.clone());
            Some(Arc::new(a2a::A2AGateway::new(&a2a_config, Arc::clone(&search_engine)).await?))
        } else {
            None
        };

        Ok(Self {
            config,
            search_engine,
            indexer,
            watcher,
            a2a_gateway,
        })
    }

    /// Get the search engine for direct access.
    pub fn search_engine(&self) -> &search::SearchEngine {
        &self.search_engine
    }

    /// Get the indexer for direct access.
    pub fn indexer(&self) -> &index::Indexer {
        &self.indexer
    }
}

impl ToolHost for FileDiscoveryHost {
    fn tools(&self) -> Vec<Value> {
        tool_descriptors()
    }

    fn call<'a>(&'a mut self, name: &'a str, arguments: Value) -> ToolCall<'a> {
        if !is_known_tool(name) {
            return Box::pin(async { None::<Value> });
        }
        Box::pin(async move {
            Some(self.invoke(name, arguments).await)
        })
    }
}

impl FileDiscoveryHost {
    async fn invoke(&self, name: &str, arguments: Value) -> Value {
        match name {
            "file_discovery_search" => self.handle_search(arguments).await,
            "file_discovery_similar" => self.handle_similar(arguments).await,
            "file_discovery_rerank" => self.handle_rerank(arguments).await,
            "file_discovery_index_status" => self.handle_index_status(arguments).await,
            "file_discovery_reindex" => self.handle_reindex(arguments).await,
            "file_discovery_a2a_query" => self.handle_a2a_query(arguments).await,
            "file_discovery_a2a_advertise" => self.handle_a2a_advertise(arguments).await,
            _ => json!({ "error": "Unknown tool" }),
        }
    }

    async fn handle_search(&self, args: Value) -> Value {
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("hybrid");
        let alpha = args.get("alpha").and_then(|v| v.as_f64()).unwrap_or(0.7) as f32;
        let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
        let rerank = args.get("rerank").and_then(|v| v.as_bool()).unwrap_or(true);
        let include_chunks = args.get("include_chunks").and_then(|v| v.as_bool()).unwrap_or(false);

        let filters = args.get("filters").cloned().unwrap_or(json!({}));

        match self.search_engine.search(query, mode, alpha, top_k, rerank, include_chunks, filters).await {
            Ok(results) => json!({
                "results": results,
                "total_hits": results.len(),
                "search_time_ms": 0 // TODO: measure
            }),
            Err(e) => json!({ "error": e.to_string() }),
        }
    }

    async fn handle_similar(&self, args: Value) -> Value {
        let file_id = args.get("file_id").and_then(|v| v.as_str());
        let content = args.get("content").and_then(|v| v.as_str());
        let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
        let exclude_self = args.get("exclude_self").and_then(|v| v.as_bool()).unwrap_or(true);

        match (file_id, content) {
            (Some(fid), _) => {
                match self.search_engine.similar_by_file_id(fid, top_k, exclude_self).await {
                    Ok(results) => json!({ "results": results }),
                    Err(e) => json!({ "error": e.to_string() }),
                }
            }
            (_, Some(c)) => {
                match self.search_engine.similar_by_content(c, top_k).await {
                    Ok(results) => json!({ "results": results }),
                    Err(e) => json!({ "error": e.to_string() }),
                }
            }
            _ => json!({ "error": "Either file_id or content must be provided" }),
        }
    }

    async fn handle_rerank(&self, args: Value) -> Value {
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let candidates_val = args.get("candidates").and_then(|v| v.as_array());
        let empty_vec = vec![];
        let candidates = candidates_val.unwrap_or(&empty_vec);
        let model = args.get("model").and_then(|v| v.as_str());

        let candidates_vec: Vec<index::RerankCandidate> = candidates.iter()
            .filter_map(|c| {
                Some(index::RerankCandidate {
                    file_id: c.get("file_id")?.as_str()?.to_string(),
                    path: c.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    snippet: c.get("snippet").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                })
            })
            .collect();

        match self.search_engine.rerank(query, candidates_vec, model).await {
            Ok(results) => json!({ "results": results }),
            Err(e) => json!({ "error": e.to_string() }),
        }
    }

    async fn handle_index_status(&self, _args: Value) -> Value {
        match self.indexer.status().await {
            Ok(status) => json!(status),
            Err(e) => json!({ "error": e.to_string() }),
        }
    }

    async fn handle_reindex(&self, args: Value) -> Value {
        let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("incremental");
        let paths: Vec<String> = args.get("paths")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();

        match self.indexer.reindex(mode, paths).await {
            Ok(result) => json!(result),
            Err(e) => json!({ "error": e.to_string() }),
        }
    }

    async fn handle_a2a_query(&self, args: Value) -> Value {
        let Some(gateway) = &self.a2a_gateway else {
            return json!({ "error": "A2A not enabled" });
        };

        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let capabilities: Vec<String> = args.get("capabilities")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(5000) as u64;
        let max_responders = args.get("max_responders").and_then(|v| v.as_u64()).unwrap_or(5) as usize;

        match gateway.query(query, capabilities, timeout_ms, max_responders).await {
            Ok(result) => json!(result),
            Err(e) => json!({ "error": e.to_string() }),
        }
    }

    async fn handle_a2a_advertise(&self, args: Value) -> Value {
        let Some(gateway) = &self.a2a_gateway else {
            return json!({ "error": "A2A not enabled" });
        };

        let capabilities: Vec<String> = args.get("capabilities")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        let endpoint = args.get("endpoint").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let ttl_seconds = args.get("ttl_seconds").and_then(|v| v.as_u64()).unwrap_or(300) as u64;

        if capabilities.is_empty() || endpoint.is_empty() {
            return json!({ "error": "capabilities and endpoint are required" });
        }

        match gateway.advertise(capabilities, endpoint, ttl_seconds).await {
            Ok(_) => json!({ "success": true }),
            Err(e) => json!({ "error": e.to_string() }),
        }
    }
}

/// Tool names in the order they appear in tools/list.
pub const TOOL_NAMES: [&str; 7] = [
    "file_discovery_search",
    "file_discovery_similar",
    "file_discovery_rerank",
    "file_discovery_index_status",
    "file_discovery_reindex",
    "file_discovery_a2a_query",
    "file_discovery_a2a_advertise",
];

/// Tools that are read-only.
pub const READ_ONLY_TOOLS: [&str; 5] = [
    "file_discovery_search",
    "file_discovery_similar",
    "file_discovery_rerank",
    "file_discovery_index_status",
    "file_discovery_a2a_query",
];

fn is_known_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

/// Return the tool descriptors for `tools/list`.
pub fn tool_descriptors() -> Vec<Value> {
    TOOL_NAMES.iter().map(|name| descriptor(name)).collect()
}

fn descriptor(name: &str) -> Value {
    let mut tool = Map::new();
    tool.insert("name".into(), json!(name));
    tool.insert("description".into(), json!(description_of(name)));
    tool.insert("inputSchema".into(), input_schema(name));
    if READ_ONLY_TOOLS.contains(&name) {
        tool.insert("annotations".into(), json!({ "readOnlyHint": true }));
    }
    Value::Object(tool)
}

fn description_of(name: &str) -> &'static str {
    match name {
        "file_discovery_search" => "Search files using hybrid semantic + lexical search with optional reranking",
        "file_discovery_similar" => "Find files similar to a given file or content",
        "file_discovery_rerank" => "Rerank a list of candidate files using a cross-encoder or LLM",
        "file_discovery_index_status" => "Get indexing status and statistics",
        "file_discovery_reindex" => "Trigger full or incremental reindexing",
        "file_discovery_a2a_query" => "Broadcast a discovery query to other agents via A2A protocol",
        "file_discovery_a2a_advertise" => "Advertise this agent's discovery capabilities to the A2A network",
        _ => "",
    }
}

fn input_schema(name: &str) -> Value {
    match name {
        "file_discovery_search" => json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Natural language search query" },
                "mode": { "type": "string", "enum": ["hybrid", "semantic", "lexical"], "default": "hybrid" },
                "alpha": { "type": "number", "minimum": 0, "maximum": 1, "default": 0.7 },
                "filters": {
                    "type": "object",
                    "properties": {
                        "path_prefix": { "type": "string" },
                        "file_types": { "type": "array", "items": { "type": "string" } },
                        "modified_after": { "type": "string", "format": "date-time" },
                        "modified_before": { "type": "string", "format": "date-time" },
                        "size_range": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 }
                    }
                },
                "top_k": { "type": "integer", "minimum": 1, "maximum": 100, "default": 10 },
                "rerank": { "type": "boolean", "default": true },
                "include_chunks": { "type": "boolean", "default": false }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        "file_discovery_similar" => json!({
            "type": "object",
            "oneOf": [
                { "required": ["file_id"] },
                { "required": ["content"] }
            ],
            "properties": {
                "file_id": { "type": "string" },
                "content": { "type": "string" },
                "top_k": { "type": "integer", "default": 10 },
                "exclude_self": { "type": "boolean", "default": true }
            },
            "additionalProperties": false
        }),
        "file_discovery_rerank" => json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "candidates": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "file_id": { "type": "string" },
                            "path": { "type": "string" },
                            "snippet": { "type": "string" }
                        },
                        "required": ["file_id"]
                    }
                },
                "model": { "type": "string" }
            },
            "required": ["query", "candidates"],
            "additionalProperties": false
        }),
        "file_discovery_index_status" => json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
        "file_discovery_reindex" => json!({
            "type": "object",
            "properties": {
                "mode": { "type": "string", "enum": ["full", "incremental"], "default": "incremental" },
                "paths": { "type": "array", "items": { "type": "string" } }
            },
            "additionalProperties": false
        }),
        "file_discovery_a2a_query" => json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "capabilities": { "type": "array", "items": { "type": "string" } },
                "timeout_ms": { "type": "integer", "default": 5000 },
                "max_responders": { "type": "integer", "default": 5 }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        "file_discovery_a2a_advertise" => json!({
            "type": "object",
            "properties": {
                "capabilities": { "type": "array", "items": { "type": "string" } },
                "endpoint": { "type": "string" },
                "ttl_seconds": { "type": "integer", "default": 300 }
            },
            "required": ["capabilities", "endpoint"],
            "additionalProperties": false
        }),
        _ => json!({ "type": "object", "properties": {} }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tool_descriptors_count() {
        let descriptors = tool_descriptors();
        assert_eq!(descriptors.len(), 7);
    }

    #[test]
    fn test_tool_names_match() {
        let descriptors = tool_descriptors();
        let names: Vec<&str> = descriptors.iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, TOOL_NAMES.to_vec());
    }

    #[test]
    fn test_read_only_tools_have_annotation() {
        let descriptors = tool_descriptors();
        for d in &descriptors {
            let name = d["name"].as_str().unwrap();
            let has_annotation = d.get("annotations").is_some();
            let is_read_only = READ_ONLY_TOOLS.contains(&name);
            assert_eq!(has_annotation, is_read_only, "tool {name} annotation mismatch");
        }
    }

    #[test]
    fn test_is_known_tool() {
        assert!(is_known_tool("file_discovery_search"));
        assert!(is_known_tool("file_discovery_similar"));
        assert!(!is_known_tool("unknown_tool"));
    }
}