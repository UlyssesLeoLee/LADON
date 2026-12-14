//! MCP tool host for `ladon mcp-file-discovery-serve`: the file discovery MCP tools.
#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

#[cfg(feature = "onnx")]
mod inner {
    use crate::mcp_file_discovery::{config::FileDiscoveryConfig, FileDiscoveryEngine, tools::FileDiscoveryTools};
    use crate::mcp::{Server, ServerInfo, ToolCall, ToolHost};
    use anyhow::Result;
    use serde_json::{json, Map, Value};
    use std::future::Future;
    use std::io::Write;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::path::Path;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use std::time::Instant;

    pub const TOOL_COUNT: usize = 7;

    pub const TOOL_NAMES: [&str; TOOL_COUNT] = [
        "file_discovery_search",
        "file_discovery_similar",
        "file_discovery_rerank",
        "file_discovery_reindex",
        "file_discovery_index_status",
        "file_discovery_a2a_query",
        "file_discovery_a2a_advertise",
    ];

    pub fn tool_descriptors() -> Vec<Value> {
        FileDiscoveryTools::tool_descriptors()
    }

    struct FileDiscoveryToolHost {
        engine: Arc<FileDiscoveryEngine>,
        tools: FileDiscoveryTools,
        disclosed: std::collections::HashSet<String>,
    }

    impl FileDiscoveryToolHost {
        pub fn new(config: FileDiscoveryConfig) -> Result<Self> {
            let engine = Arc::new(FileDiscoveryEngine::new(config)?);
            let tools = FileDiscoveryTools::new(engine.clone());
            Ok(Self {
                engine,
                tools,
                disclosed: std::collections::HashSet::new(),
            })
        }

        async fn invoke(&mut self, name: &str, arguments: Value) -> Value {
            let started = Instant::now();

            let result = match name {
                "file_discovery_search" => self.tools.handle_search(arguments).await,
                "file_discovery_similar" => self.tools.handle_similar(arguments).await,
                "file_discovery_rerank" => self.tools.handle_rerank(arguments).await,
                "file_discovery_reindex" => self.tools.handle_reindex(arguments).await,
                "file_discovery_index_status" => self.tools.handle_index_status(arguments).await,
                "file_discovery_a2a_query" => self.tools.handle_a2a_query(arguments).await,
                "file_discovery_a2a_advertise" => self.tools.handle_a2a_advertise(arguments).await,
                _ => Err(anyhow::anyhow!("Unknown tool: {}", name)),
            };

            let envelope = match result {
                Ok(data) => json!({
                    "content": [{"type": "text", "text": serde_json::to_string(&data).unwrap_or_default()}],
                    "isError": false
                }),
                Err(e) => json!({
                    "content": [{"type": "text", "text": format!("{{\"ok\":false,\"code\":\"internal\",\"message\":\"{}\",\"hint\":\"Check server logs\"}}", e)}],
                    "isError": true
                }),
            };

            let mut envelope = envelope;
            if let Some(text) = envelope["content"][0]["text"].as_str() {
                if text.len() > 32 * 1024 {
                    envelope = json!({
                        "content": [{"type": "text", "text": "{\"ok\":false,\"code\":\"internal\",\"message\":\"Response too large\",\"hint\":\"Reduce result size\"}"}],
                        "isError": true
                    });
                }
            }

            eprintln!(
                "mcp-file-discovery tool={} ms={} code={}",
                name,
                started.elapsed().as_millis(),
                if envelope["isError"].as_bool().unwrap_or(false) { "error" } else { "ok" }
            );

            envelope
        }
    }

    impl ToolHost for FileDiscoveryToolHost {
        fn tools(&self) -> Vec<Value> {
            tool_descriptors()
        }

        fn call<'a>(&'a mut self, name: &'a str, arguments: Value) -> ToolCall<'a> {
            if !TOOL_NAMES.contains(&name) {
                return Box::pin(async { None::<Value> });
            }
            Box::pin(CatchPanic::new(Box::pin(async move {
                Some(self.invoke(name, arguments).await)
            })))
        }
    }

    struct CatchPanic<'a> {
        inner: ToolCall<'a>,
    }

    impl<'a> CatchPanic<'a> {
        pub fn new(inner: ToolCall<'a>) -> CatchPanic<'a> {
            CatchPanic { inner }
        }
    }

    impl<F: Future<Output = Option<Value>>> Future for CatchPanic<F> {
        type Output = Option<Value>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let inner = &mut self.inner;
            match catch_unwind(AssertUnwindSafe(|| inner.as_mut().poll(cx))) {
                Ok(Poll::Ready(output)) => Poll::Ready(output),
                Ok(Poll::Pending) => Poll::Pending,
                Err(_) => Poll::Ready(Some(json!({
                    "content": [{"type": "text", "text": "{\"ok\":false,\"code\":\"internal\",\"message\":\"Panic in tool handler\",\"hint\":\"Report this issue\"}"}],
                    "isError": true
                }))),
            }
        }
    }

    pub async fn serve(config: FileDiscoveryConfig) -> Result<i32> {
        let host = FileDiscoveryToolHost::new(config)?;
        let mut server = Server::new(
            ServerInfo {
                name: "ladon-file-discovery",
                version: env!("CARGO_PKG_VERSION"),
            },
            host,
        );
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        server.serve(stdin.lock(), stdout.lock()).await?;
        Ok(0)
    }
}

#[cfg(feature = "onnx")]
pub use inner::{serve, tool_descriptors, TOOL_COUNT, TOOL_NAMES};

#[cfg(not(feature = "onnx"))]
pub fn serve(_config: crate::mcp_file_discovery::config::FileDiscoveryConfig) -> anyhow::Result<i32> {
    anyhow::bail!("mcp-file-discovery-serve requires the 'onnx' feature to be enabled")
}

#[cfg(not(feature = "onnx"))]
pub fn tool_descriptors() -> Vec<serde_json::Value> {
    Vec::new()
}

#[cfg(not(feature = "onnx"))]
pub const TOOL_COUNT: usize = 0;

#[cfg(not(feature = "onnx"))]
pub const TOOL_NAMES: [&str; 0] = [];
