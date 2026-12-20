//! MCP tool host for `ladon mcp-file-discovery-serve`: the file discovery MCP tools.
#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

#[cfg(feature = "onnx")]
mod inner {
    use crate::mcp_file_discovery::{config::FileDiscoveryConfig, FileDiscoveryEngine, tools::FileDiscoveryTools};
    use crate::mcp::{Server, ServerInfo, ToolCall, ToolHost};
    use anyhow::Result;
    use serde_json::{json, Value};
    use std::future::Future;
    use std::io::Write;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use std::time::Instant;

    pub const TOOL_COUNT: usize = 7;

    /// Largest tool result text sent back, matching the doc-task MCP server.
    pub(crate) const RESULT_LIMIT_BYTES: usize = 32 * 1024;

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
        tools: FileDiscoveryTools,
    }

    /// Diagnostic line on stderr; stdout carries the JSON-RPC stream.
    fn write_stderr(line: &str) {
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "{line}");
    }

    /// Error envelope text, built with serde so any message is escaped into valid JSON.
    pub(crate) fn error_text(code: &str, message: &str, hint: &str) -> String {
        json!({"ok": false, "code": code, "message": message, "hint": hint}).to_string()
    }

    fn error_envelope(code: &str, message: &str, hint: &str) -> Value {
        json!({
            "content": [{"type": "text", "text": error_text(code, message, hint)}],
            "isError": true
        })
    }

    /// Serialises a successful result within `limit` bytes. An oversized result that carries
    /// a `results` array keeps as many leading (best-ranked) entries as fit and is marked
    /// `"truncated": true`; anything else that cannot fit yields `None`.
    pub(crate) fn fit_result(mut data: Value, limit: usize) -> Option<String> {
        let text = serde_json::to_string(&data).ok()?;
        if text.len() <= limit {
            return Some(text);
        }
        let total = data.get("results").and_then(Value::as_array).map(Vec::len)?;
        data["truncated"] = Value::Bool(true);
        let all = data["results"].as_array().cloned().unwrap_or_default();
        // Binary search for the largest prefix that fits.
        let (mut lo, mut hi) = (0usize, total);
        let mut best = None;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            data["results"] = Value::Array(all[..mid].to_vec());
            let candidate = serde_json::to_string(&data).ok()?;
            if candidate.len() <= limit {
                best = Some(candidate);
                lo = mid + 1;
            } else if mid == 0 {
                break;
            } else {
                hi = mid - 1;
            }
        }
        best
    }

    impl FileDiscoveryToolHost {
        pub fn new(config: FileDiscoveryConfig) -> Result<Self> {
            let engine = Arc::new(FileDiscoveryEngine::new(config)?);
            let tools = FileDiscoveryTools::new(engine);
            Ok(Self { tools })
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
                Ok(data) => match fit_result(data, RESULT_LIMIT_BYTES) {
                    Some(text) => json!({
                        "content": [{"type": "text", "text": text}],
                        "isError": false
                    }),
                    None => error_envelope("result_too_large", "Response too large", "Reduce top_k or narrow the filters"),
                },
                Err(e) => {
                    let text = error_text("internal", &e.to_string(), "Check server logs");
                    if text.len() > RESULT_LIMIT_BYTES {
                        error_envelope("internal", "Internal error (message too long)", "Check server logs")
                    } else {
                        json!({"content": [{"type": "text", "text": text}], "isError": true})
                    }
                }
            };

            write_stderr(&format!(
                "mcp-file-discovery tool={} ms={} code={}",
                name,
                started.elapsed().as_millis(),
                if envelope["isError"].as_bool().unwrap_or(false) { "error" } else { "ok" }
            ));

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

    // `ToolCall` is a boxed, pinned future and therefore `Unpin`, so the wrapper is too and
    // can be polled through `Pin::get_mut`.
    impl Future for CatchPanic<'_> {
        type Output = Option<Value>;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let inner = &mut self.get_mut().inner;
            match catch_unwind(AssertUnwindSafe(|| inner.as_mut().poll(cx))) {
                Ok(Poll::Ready(output)) => Poll::Ready(output),
                Ok(Poll::Pending) => Poll::Pending,
                Err(_) => Poll::Ready(Some(error_envelope("internal", "Panic in tool handler", "Report this issue"))),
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

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn error_text_escapes_the_message_into_valid_json() {
            let text = error_text("internal", "bad \"quote\" and \\ backslash\nnewline", "hint");
            let parsed: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(parsed["ok"], false);
            assert_eq!(parsed["message"], "bad \"quote\" and \\ backslash\nnewline");
        }

        #[test]
        fn fit_result_keeps_small_results_intact() {
            let data = json!({"results": [1, 2, 3], "total_hits": 3});
            let text = fit_result(data.clone(), 1024).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), data);
        }

        #[test]
        fn fit_result_truncates_results_to_fit() {
            let results: Vec<Value> = (0..200).map(|i| json!({"rank": i, "content": "x".repeat(400)})).collect();
            let data = json!({"results": results, "total_hits": 200});
            let text = fit_result(data, RESULT_LIMIT_BYTES).unwrap();
            assert!(text.len() <= RESULT_LIMIT_BYTES);
            let parsed: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(parsed["truncated"], true);
            assert_eq!(parsed["total_hits"], 200);
            let kept = parsed["results"].as_array().unwrap();
            assert!(!kept.is_empty() && kept.len() < 200);
            assert_eq!(kept[0]["rank"], 0);
        }

        #[test]
        fn fit_result_gives_up_without_a_results_array() {
            let data = json!({"blob": "x".repeat(RESULT_LIMIT_BYTES * 2)});
            assert!(fit_result(data, RESULT_LIMIT_BYTES).is_none());
        }

        #[test]
        fn catch_panic_turns_a_panic_into_an_error_envelope() {
            fn boom() -> Option<Value> {
                panic!("boom")
            }
            let call: ToolCall<'static> = Box::pin(async { boom() });
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let out = rt.block_on(CatchPanic::new(call)).unwrap();
            assert_eq!(out["isError"], true);
            let text: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(text["code"], "internal");
        }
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
