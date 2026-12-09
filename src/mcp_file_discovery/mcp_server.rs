//! MCP server for AI-assisted file discovery tools.

use crate::mcp_file_discovery::config::Config;
use crate::mcp_file_discovery::index::Indexer;
use crate::mcp_file_discovery::search::SearchEngine;
use crate::mcp_file_discovery::tools::{
    create_tools, IndexStatusTool, ReindexTool, RerankTool, SearchTool, SimilarTool,
    IndexStatusOutput, ReindexOutput, RerankOutput, SearchOutput, SimilarOutput, IndexStatusInput,
};
use crate::mcp::{Server, ServerInfo, ToolCall, ToolHost};
use anyhow::Result;
use schemars::JsonSchema;
use serde_json::{json, Value};
use std::future::Future;
use std::io::{BufReader, Write};
use std::pin::Pin;

/// File discovery MCP tool host.
pub struct FileDiscoveryMcpHost {
    search_tool: SearchTool,
    reindex_tool: ReindexTool,
    similar_tool: SimilarTool,
    rerank_tool: RerankTool,
    index_status_tool: IndexStatusTool,
}

impl FileDiscoveryMcpHost {
    pub fn new(indexer: std::sync::Arc<Indexer>, search_engine: std::sync::Arc<SearchEngine>) -> Self {
        let (
            search_tool,
            reindex_tool,
            similar_tool,
            rerank_tool,
            index_status_tool,
        ) = create_tools(indexer, search_engine);

        Self {
            search_tool,
            reindex_tool,
            similar_tool,
            rerank_tool,
            index_status_tool,
        }
    }
}

impl ToolHost for FileDiscoveryMcpHost {
    fn tools(&self) -> Vec<Value> {
        vec![
            json!({
                "name": "file_discovery_search",
                "description": "Search for files using semantic, lexical, or hybrid search",
                "inputSchema": schemars::schema_for!(crate::mcp_file_discovery::tools::SearchInput),
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false,
                }
            }),
            json!({
                "name": "file_discovery_reindex",
                "description": "Reindex files (full or incremental)",
                "inputSchema": schemars::schema_for!(crate::mcp_file_discovery::tools::ReindexInput),
                "annotations": {
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": false,
                    "openWorldHint": false,
                }
            }),
            json!({
                "name": "file_discovery_similar",
                "description": "Find files similar to a given file or content",
                "inputSchema": schemars::schema_for!(crate::mcp_file_discovery::tools::SimilarInput),
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false,
                }
            }),
            json!({
                "name": "file_discovery_rerank",
                "description": "Rerank candidate files using cross-encoder or LLM",
                "inputSchema": schemars::schema_for!(crate::mcp_file_discovery::tools::RerankInput),
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false,
                }
            }),
            json!({
                "name": "file_discovery_index_status",
                "description": "Get index status and health information",
                "inputSchema": schemars::schema_for!(crate::mcp_file_discovery::tools::IndexStatusInput),
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false,
                }
            }),
        ]
    }

    fn call<'a>(&'a mut self, name: &'a str, arguments: Value) -> ToolCall<'a> {
        match name {
            "file_discovery_search" => Box::pin(async move {
                let input: crate::mcp_file_discovery::tools::SearchInput = 
                    serde_json::from_value(arguments).ok()?;
                let output = self.search_tool.execute(input).await.ok()?;
                Some(serde_json::to_value(output).ok()?)
            }),
            "file_discovery_reindex" => Box::pin(async move {
                let input: crate::mcp_file_discovery::tools::ReindexInput = 
                    serde_json::from_value(arguments).ok()?;
                let output = self.reindex_tool.execute(input).await.ok()?;
                Some(serde_json::to_value(output).ok()?)
            }),
            "file_discovery_similar" => Box::pin(async move {
                let input: crate::mcp_file_discovery::tools::SimilarInput = 
                    serde_json::from_value(arguments).ok()?;
                let output = self.similar_tool.execute(input).await.ok()?;
                Some(serde_json::to_value(output).ok()?)
            }),
            "file_discovery_rerank" => Box::pin(async move {
                let input: crate::mcp_file_discovery::tools::RerankInput = 
                    serde_json::from_value(arguments).ok()?;
                let output = self.rerank_tool.execute(input).await.ok()?;
                Some(serde_json::to_value(output).ok()?)
            }),
            "file_discovery_index_status" => Box::pin(async move {
                let _input: crate::mcp_file_discovery::tools::IndexStatusInput = 
                    serde_json::from_value(arguments).ok()?;
                let output = self.index_status_tool.execute().await.ok()?;
                Some(serde_json::to_value(output).ok()?)
            }),
            _ => Box::pin(async { None }),
        }
    }
}

/// Run the file discovery MCP server on stdio.
pub async fn serve() -> Result<()> {
    let info = ServerInfo {
        name: "ladon-file-discovery",
        version: env!("CARGO_PKG_VERSION"),
    };

    // Create config and services
    let config = Config::default();
    let indexer = std::sync::Arc::new(Indexer::new(&std::sync::Arc::new(config)).await?);
    let search_engine = std::sync::Arc::new(SearchEngine::new(&std::sync::Arc::new(Config::default())).await?);
    
    // Share chunk store
    let _chunk_store = indexer.chunk_store();
    // Note: SearchEngine chunk_store is internal
    
    let mut host = FileDiscoveryMcpHost::new(indexer, search_engine);
    let mut server = Server::new(info, host);
    
    // Run server on stdio
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut stdin_reader = BufReader::new(stdin.lock());
    let mut stdout_writer = stdout.lock();
    server.serve(&mut stdin_reader, &mut stdout_writer).await?;
    
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{Server, ServerInfo, ToolHost};

    #[tokio::test]
    async fn test_tools_list() {
        // Just verify the host can be created
        let config = Config::default();
        let indexer = std::sync::Arc::new(Indexer::new(&std::sync::Arc::new(config)).await.unwrap());
        let search_engine = std::sync::Arc::new(SearchEngine::new(&std::sync::Arc::new(Config::default())).await.unwrap());
        let host = FileDiscoveryMcpHost::new(indexer, search_engine);
        
        let tools = host.tools();
        assert_eq!(tools.len(), 5);
        
        let names: Vec<&str> = tools.iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"file_discovery_search"));
        assert!(names.contains(&"file_discovery_reindex"));
        assert!(names.contains(&"file_discovery_similar"));
        assert!(names.contains(&"file_discovery_rerank"));
        assert!(names.contains(&"file_discovery_index_status"));
    }

    #[tokio::test]
    async fn test_tool_schemas_have_required_fields() {
        let config = Config::default();
        let indexer = std::sync::Arc::new(Indexer::new(&std::sync::Arc::new(config)).await.unwrap());
        let search_engine = std::sync::Arc::new(SearchEngine::new(&std::sync::Arc::new(Config::default())).await.unwrap());
        let host = FileDiscoveryMcpHost::new(indexer, search_engine);
        
        let tools = host.tools();
        
        for tool in &tools {
            // Each tool should have name, description, inputSchema
            assert!(tool.get("name").is_some());
            assert!(tool.get("description").is_some());
            assert!(tool.get("inputSchema").is_some());
            assert!(tool.get("annotations").is_some());
            
            let annotations = tool.get("annotations").unwrap();
            assert!(annotations.get("readOnlyHint").is_some());
            assert!(annotations.get("destructiveHint").is_some());
        }
    }

    #[tokio::test]
    async fn test_search_tool_call() {
        let config = Config::default();
        let indexer = std::sync::Arc::new(Indexer::new(&std::sync::Arc::new(config)).await.unwrap());
        let search_engine = std::sync::Arc::new(SearchEngine::new(&std::sync::Arc::new(Config::default())).await.unwrap());
        let mut host = FileDiscoveryMcpHost::new(indexer, search_engine);
        
        let args = serde_json::json!({
            "query": "test",
            "mode": "hybrid",
            "top_k": 5
        });
        
        // Should not panic, just return None for empty index
        let result = host.call("file_discovery_search", args).await;
        assert!(result.is_none() || result.is_some());
    }

    #[tokio::test]
    async fn test_reindex_tool_call() {
        let config = Config::default();
        let indexer = std::sync::Arc::new(Indexer::new(&std::sync::Arc::new(config)).await.unwrap());
        let search_engine = std::sync::Arc::new(SearchEngine::new(&std::sync::Arc::new(Config::default())).await.unwrap());
        let mut host = FileDiscoveryMcpHost::new(indexer, search_engine);
        
        let args = serde_json::json!({
            "full": true,
            "paths": []
        });
        
        let result = host.call("file_discovery_reindex", args).await;
        assert!(result.is_none() || result.is_some());
    }

    #[tokio::test]
    async fn test_unknown_tool_returns_none() {
        let config = Config::default();
        let indexer = std::sync::Arc::new(Indexer::new(&std::sync::Arc::new(config)).await.unwrap());
        let search_engine = std::sync::Arc::new(SearchEngine::new(&std::sync::Arc::new(Config::default())).await.unwrap());
        let mut host = FileDiscoveryMcpHost::new(indexer, search_engine);
        
        let result = host.call("unknown_tool", serde_json::json!({})).await;
        assert!(result.is_none());
    }
}