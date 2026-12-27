//! mock-ai — mock OpenAI-compatible AI endpoints for LADON contract tests.
//!
//! Endpoints
//!   POST /v1/chat/completions   chat completion (tag requests return a JSON tag array)
//!   POST /v1/embeddings         embeddings
//!   POST /v1/rerank             rerank scores for documents
//!
//! Fault injection via MOCK_AI_FAULT=rate_limit|server_error|unauthorized.

use serde_json::{json, Value};
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_HEADER_BYTES: usize = 1 << 16;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Fault {
    #[default]
    None,
    RateLimit,
    ServerError,
    Unauthorized,
}

impl From<&str> for Fault {
    fn from(s: &str) -> Self {
        match s {
            "rate_limit" => Fault::RateLimit,
            "server_error" => Fault::ServerError,
            "unauthorized" => Fault::Unauthorized,
            _ => Fault::None,
        }
    }
}

struct State {
    fault: Fault,
    next_id: u64,
}

struct App {
    state: Arc<Mutex<State>>,
}

impl App {
    fn new(fault: Fault) -> Self {
        Self {
            state: Arc::new(Mutex::new(State { fault, next_id: 1 })),
        }
    }

    fn next_id(&self) -> u64 {
        let mut state = self.state.lock().unwrap();
        let id = state.next_id;
        state.next_id += 1;
        id
    }

    fn fault_response(&self) -> Option<Response> {
        match self.state.lock().unwrap().fault {
            Fault::None => None,
            Fault::RateLimit => Some(error(429, "Too Many Requests", &json!({"error": {"code": 429, "message": "rate limit exceeded"}}))),
            Fault::ServerError => {
                Some(error(500, "Internal Server Error", &json!({"error": {"code": 500, "message": "internal error"}})))
            }
            Fault::Unauthorized => Some(error(401, "Unauthorized", &json!({"error": {"code": 401, "message": "unauthorized"}}))),
        }
    }

    async fn serve(listener: TcpListener, state: Arc<Mutex<State>>) -> io::Result<()> {
        loop {
            let (stream, _) = listener.accept().await?;
            let app = App { state: state.clone() };
            tokio::spawn(async move {
                let _ = app.handle(stream).await;
            });
        }
    }

    async fn handle(&self, mut stream: TcpStream) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        loop {
            let req = match read_request(&mut stream).await? {
                Some(req) => req,
                None => return Ok(()),
            };
            let resp = self.dispatch(&req);
            write_response(&mut stream, &resp).await?;
            break;
        }
        Ok(())
    }

    fn dispatch(&self, req: &Request) -> Response {
        if let Some(resp) = self.fault_response() {
            return resp;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/v1/chat/completions") => self.chat_completions(req),
            ("POST", "/v1/embeddings") => self.embeddings(req),
            ("POST", "/v1/rerank") => self.rerank(req),
            _ => error(404, "Not Found", &json!({"error": {"code": 404, "message": "not_found"}})),
        }
    }

    fn chat_completions(&self, req: &Request) -> Response {
        let payload: Value = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(_) => return error(400, "Bad Request", &json!({"error": {"code": 400, "message": "invalid json"}})),
        };
        let wants_tag = payload
            .get("messages")
            .and_then(Value::as_array)
            .map(|messages| {
                messages.iter().any(|m| {
                    m.get("content")
                        .and_then(Value::as_str)
                        .map(|s| s.contains("tag") || s.contains("标签"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        let model = payload
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("mock-ai")
            .to_string();
        let content = if wants_tag {
            format!("```json\n{}\n```", json!(["ui", "documentation", "mock"]))
        } else {
            "mock completion".to_string()
        };
        Response::ok_json(&json!({
            "id": format!("chatcmpl-{}", self.next_id()),
            "object": "chat.completion",
            "created": now(),
            "model": model,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop",
            }],
        }))
    }

    fn embeddings(&self, req: &Request) -> Response {
        let payload: Value = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(_) => return error(400, "Bad Request", &json!({"error": {"code": 400, "message": "invalid json"}})),
        };
        let inputs: Vec<String> = match payload.get("input") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
            _ => vec![],
        };
        let data: Vec<Value> = inputs
            .iter()
            .enumerate()
            .map(|(i, input)| {
                json!({
                    "index": i,
                    "object": "embedding",
                    "embedding": embedding_for(input),
                })
            })
            .collect();
        let prompt_tokens: usize = inputs.iter().map(|s| s.len()).sum();
        Response::ok_json(&json!({
            "object": "list",
            "data": data,
            "model": "mock-ai",
            "usage": {"prompt_tokens": prompt_tokens, "total_tokens": prompt_tokens},
        }))
    }

    fn rerank(&self, req: &Request) -> Response {
        let payload: Value = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(_) => return error(400, "Bad Request", &json!({"error": {"code": 400, "message": "invalid json"}})),
        };
        let documents: Vec<String> = payload
            .get("documents")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let mut results: Vec<Value> = documents
            .iter()
            .enumerate()
            .map(|(i, doc)| {
                json!({
                    "index": i,
                    "relevance_score": 1.0 - (i as f64) * 0.1,
                    "document": doc,
                })
            })
            .collect();
        results.sort_by(|a, b| {
            let sa = a["relevance_score"].as_f64().unwrap_or(0.0);
            let sb = b["relevance_score"].as_f64().unwrap_or(0.0);
            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
        });
        Response::ok_json(&json!({"object": "rerank", "model": "mock-ai", "results": results}))
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct Response {
    status: u16,
    reason: &'static str,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn ok_json(value: &Value) -> Self {
        Self { status: 200, reason: "OK", extra_headers: vec![("Content-Type".into(), "application/json".into())], body: serde_json::to_vec(value).unwrap() }
    }
}

fn redirect(_location: &str) -> Response {
    Response { status: 302, reason: "Found", extra_headers: vec![("Location".into(), _location.to_string())], body: Vec::new() }
}

fn error(status: u16, reason: &'static str, json: &Value) -> Response {
    let body = serde_json::to_vec(json).unwrap();
    Response { status, reason, extra_headers: vec![("Content-Type".into(), "application/json".into())], body }
}

fn now() -> String {
    format!("{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs())
}

fn embedding_for(input: &str) -> Vec<f64> {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    (0..16).map(|i| {
        let k = h.wrapping_add((i as u64).wrapping_mul(0x9e3779b97f4a7c15));
        (k as f64) / 1000.0
    }).collect()
}

async fn read_request(stream: &mut TcpStream) -> Result<Option<Request>, Box<dyn std::error::Error + Send + Sync>> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return if buf.is_empty() { Ok(None) } else { Err("unexpected EOF in request headers".into()) };
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_HEADER_BYTES {
            return Err("request headers too large".into());
        }
        if let Some(pos) = find_crlfcrlf(&buf) {
            let end = pos + 4;
            let head = String::from_utf8_lossy(&buf[..end]);
            let mut rest = buf[end..].to_vec();
            let mut lines = head.split("\r\n");
            let request_line = lines.next().ok_or("empty request")?;
            let mut parts = request_line.split_whitespace();
            let method = parts.next().ok_or("no method")?.to_string();
            let target = parts.next().ok_or("no target")?;
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let mut headers = Vec::new();
            let mut content_length = 0usize;
            for line in lines {
                if line.is_empty() {
                    continue;
                }
                if let Some((k, v)) = line.split_once(':') {
                    headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if content_length > MAX_BODY_BYTES {
                return Err("request body too large".into());
            }
            rest.truncate(content_length);
            while rest.len() < content_length {
                let n = stream.read(&mut tmp).await?;
                if n == 0 {
                    break;
                }
                let take = (content_length - rest.len()).min(n);
                rest.extend_from_slice(&tmp[..take]);
                if take < n {
                    break;
                }
            }
            return Ok(Some(Request { method, path: path.to_string(), query: query.to_string(), headers, body: rest }));
        }
    }
}

fn find_crlfcrlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn write_response(stream: &mut TcpStream, resp: &Response) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut out = format!("HTTP/1.1 {} {}\r\nConnection: close\r\n", resp.status, resp.reason);
    for (k, v) in &resp.extra_headers {
        out.push_str(&format!("{}: {}\r\n", k, v));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", resp.body.len()));
    stream.write_all(out.as_bytes()).await?;
    if !resp.body.is_empty() {
        stream.write_all(&resp.body).await?;
    }
    let _ = stream.shutdown().await;
    Ok(())
}

fn file_json(_f: &Value) -> Value {
    json!({})
}

fn url_decode(_s: &str) -> String {
    String::new()
}

fn hex_digit(_b: u8) -> Option<u8> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn spawn(fault: Fault) -> (String, tokio::task::AbortHandle) {
        let app = App::new(fault);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(App::serve(listener, app.state)).abort_handle();
        (addr, handle)
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
    }

    #[tokio::test]
    async fn chat_basic() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.post(format!("{addr}/v1/chat/completions"))
            .json(&json!({"model": "mock-ai", "messages": [{"role": "user", "content": "hello"}]}))
            .send().await.unwrap();
        assert_eq!(res.status(), 200);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["object"], "chat.completion");
        assert_eq!(body["choices"][0]["message"]["role"], "assistant");
        assert!(!body["choices"][0]["message"]["content"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn chat_tag_request_returns_json_array() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.post(format!("{addr}/v1/chat/completions"))
            .json(&json!({"model": "mock-ai", "messages": [{"role": "user", "content": "extract tags from this file"}]}))
            .send().await.unwrap();
        assert_eq!(res.status(), 200);
        let body: Value = res.json().await.unwrap();
        let content = body["choices"][0]["message"]["content"].as_str().unwrap();
        let clean = content.trim_start_matches("```json").trim_start_matches("```").trim_end_matches("```").trim();
        let tags: Value = serde_json::from_str(clean).expect("tags must be a JSON array");
        assert!(tags.is_array());
        assert!(!tags.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn embeddings_matches_inputs() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.post(format!("{addr}/v1/embeddings"))
            .json(&json!({"model": "mock-ai", "input": ["one", "two", "three"]}))
            .send().await.unwrap();
        assert_eq!(res.status(), 200);
        let body: Value = res.json().await.unwrap();
        let data = body["data"].as_array().unwrap();
        assert_eq!(data.len(), 3);
        for item in data {
            let emb = item["embedding"].as_array().unwrap();
            assert_eq!(emb.len(), 16);
        }
    }

    #[tokio::test]
    async fn rerank_returns_sorted_scores() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.post(format!("{addr}/v1/rerank"))
            .json(&json!({"query": "q", "documents": ["alpha", "beta", "gamma"]}))
            .send().await.unwrap();
        assert_eq!(res.status(), 200);
        let body: Value = res.json().await.unwrap();
        let results = body["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        let mut scores: Vec<f64> = results.iter().map(|r| r["relevance_score"].as_f64().unwrap()).collect();
        scores.sort_by(|a, b| b.partial_cmp(a).unwrap());
        let actual: Vec<f64> = results.iter().map(|r| r["relevance_score"].as_f64().unwrap()).collect();
        assert_eq!(actual, scores);
        for s in &actual {
            assert!((0.0..=1.0).contains(s));
        }
    }

    #[tokio::test]
    async fn fault_server_error() {
        let (addr, _handle) = spawn(Fault::ServerError).await;
        let c = client();
        assert_eq!(c.post(format!("{addr}/v1/rerank")).json(&json!({"documents": ["a"]})).send().await.unwrap().status(), 500);
    }

    #[tokio::test]
    async fn fault_rate_limit() {
        let (addr, _handle) = spawn(Fault::RateLimit).await;
        let c = client();
        assert_eq!(c.post(format!("{addr}/v1/embeddings")).json(&json!({"input": ["a"]})).send().await.unwrap().status(), 429);
    }

    #[tokio::test]
    async fn fault_unauthorized() {
        let (addr, _handle) = spawn(Fault::Unauthorized).await;
        let c = client();
        assert_eq!(c.post(format!("{addr}/v1/chat/completions")).json(&json!({"messages": []})).send().await.unwrap().status(), 401);
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let fault = Fault::from(std::env::var("MOCK_AI_FAULT").as_deref().unwrap_or(""));
    let addr: SocketAddr = std::env::var("MOCK_AI_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:18081".to_string())
        .parse()
        .expect("MOCK_AI_ADDR must be host:port");
    let listener = TcpListener::bind(addr).await?;
    println!("mock-ai listening on {addr}");
    App::serve(listener, App::new(fault).state).await
}
