//! mock-google — mock Google OAuth 2.0 + Drive v3 for LADON contract tests.
//!
//! Endpoints
//!   GET    /oauth2/v2/auth         authorization (approve automatically with `?auto=1`)
//!   POST   /oauth2/v2/approve      approval form post (redirects with `code`)
//!   POST   /oauth2/v2/token        token / refresh (PKCE verified)
//!   POST   /drive/v3/files         create (resumable initiate with `?uploadType=resumable`,
//!                                  otherwise direct upload of the body, optional `?parents=a,b`)
//!   PUT    /upload/drive/v3/resumable/<id>  complete a resumable upload
//!   GET    /drive/v3/files/<id>    file metadata
//!   GET    /drive/v3/files         file list (`q='appDataFolder' in parents` supported)
//!   DELETE /drive/v3/files/<id>    delete
//!   GET    /drive/v3/changes       empty changes feed
//!
//! Fault injection via MOCK_GOOGLE_FAULT=rate_limit|server_error|unauthorized (applies to every
//! reply while set; the process is restarted between fault modes by the contract tests).

use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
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

#[derive(Clone)]
struct DriveFile {
    id: String,
    name: String,
    mime_type: String,
    size: u64,
    parents: Vec<String>,
    created: String,
}

#[derive(Clone)]
struct CodeEntry {
    verifier: String,
    challenge: String,
    method: String,
    redirect_uri: String,
    state: String,
}

struct State {
    fault: Fault,
    codes: HashMap<String, CodeEntry>,
    files: HashMap<String, DriveFile>,
    sessions: HashMap<String, (Value, Vec<u8>)>,
    next_id: u64,
}

struct App {
    state: Arc<Mutex<State>>,
}

impl App {
    fn new(fault: Fault) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                fault,
                codes: HashMap::new(),
                files: HashMap::new(),
                sessions: HashMap::new(),
                next_id: 1,
            })),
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
            ("GET", "/oauth2/v2/auth") => self.oauth_auth(req),
            ("POST", "/oauth2/v2/approve") => self.oauth_approve(req),
            ("POST", "/oauth2/v2/token") => self.oauth_token(req),
            ("POST", "/drive/v3/files") => self.drive_create(req),
            ("PUT", p) if p.starts_with("/upload/drive/v3/resumable/") => self.drive_upload_complete(req),
            ("GET", "/drive/v3/files") => self.drive_list(req),
            ("GET", p) if p.starts_with("/drive/v3/files/") => self.drive_get(req),
            ("DELETE", p) if p.starts_with("/drive/v3/files/") => self.drive_delete(req),
            ("GET", "/drive/v3/changes") => self.drive_changes(req),
            _ => error(404, "Not Found", &json!({"error": {"code": 404, "message": "not_found"}})),
        }
    }

    fn oauth_auth(&self, req: &Request) -> Response {
        let params = parse_query(&req.query);
        let auto = params.get("auto").map(|v| v == "1").unwrap_or(false);
        let redirect_uri = params.get("redirect_uri").map(|s| s.as_str()).unwrap_or("");
        let state = params.get("state").map(|s| s.as_str()).unwrap_or("");
        if auto {
            let code = format!("code-{}", self.next_id());
            let challenge = params.get("code_challenge").cloned().unwrap_or_default();
            let verifier = params.get("code_verifier").cloned().unwrap_or_default();
            let method = params.get("code_challenge_method").cloned().unwrap_or_default();
            self.state.lock().unwrap().codes.insert(
                code.clone(),
                CodeEntry { verifier, challenge, method, redirect_uri: redirect_uri.to_string(), state: state.to_string() },
            );
            let sep = if redirect_uri.contains('?') { "&" } else { "?" };
            return redirect(&format!("{redirect_uri}{sep}code={code}&state={state}"));
        }
        let html = format!(
            r#"<!doctype html><html><body><form method="POST" action="/oauth2/v2/approve">
<input type=hidden name="client_id" value="{client_id}">
<input type=hidden name="redirect_uri" value="{redirect_uri}">
<input type=hidden name="state" value="{state}">
<input type=hidden name="code_challenge" value="{challenge}">
<input type=hidden name="code_challenge_method" value="{method}">
<button type="submit">Approve</button></form></body></html>"#,
            client_id = params.get("client_id").map(|s| s.as_str()).unwrap_or(""),
            redirect_uri = redirect_uri,
            state = state,
            challenge = params.get("code_challenge").map(|s| s.as_str()).unwrap_or(""),
            method = params.get("code_challenge_method").map(|s| s.as_str()).unwrap_or(""),
        );
        Response { status: 200, reason: "OK", extra_headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())], body: html.into_bytes() }
    }

    fn oauth_approve(&self, req: &Request) -> Response {
        let params = parse_form(&req.body);
        let redirect_uri = params.get("redirect_uri").map(|s| s.as_str()).unwrap_or("");
        let state = params.get("state").map(|s| s.as_str()).unwrap_or("");
        let code = format!("code-{}", self.next_id());
        let challenge = params.get("code_challenge").cloned().unwrap_or_default();
        let verifier = params.get("code_verifier").cloned().unwrap_or_default();
        let method = params.get("code_challenge_method").cloned().unwrap_or_default();
        self.state.lock().unwrap().codes.insert(
            code.clone(),
            CodeEntry { verifier, challenge, method, redirect_uri: redirect_uri.to_string(), state: state.to_string() },
        );
        let sep = if redirect_uri.contains('?') { "&" } else { "?" };
        redirect(&format!("{redirect_uri}{sep}code={code}&state={state}"))
    }

    fn oauth_token(&self, req: &Request) -> Response {
        let params = parse_form(&req.body);
        let grant_type = params.get("grant_type").map(|s| s.as_str()).unwrap_or("");
        match grant_type {
            "authorization_code" => {
                let code = params.get("code").map(|s| s.as_str()).unwrap_or("");
                let verifier = params.get("code_verifier").map(|s| s.as_str()).unwrap_or("");
                let mut state = self.state.lock().unwrap();
                let entry = match state.codes.get(code) {
                    Some(entry) => entry.clone(),
                    None => return error(400, "Bad Request", &json!({"error": "invalid_grant", "error_description": "unknown code"})),
                };
                let ok = if entry.challenge.is_empty() {
                    true
                } else if entry.method == "plain" {
                    entry.verifier == verifier
                } else {
                    pkce_challenge(verifier) == entry.challenge
                };
                if !ok {
                    return error(400, "Bad Request", &json!({"error": "invalid_grant", "error_description": "code_verifier mismatch"}));
                }
                let access = format!("access-{}", state.next_id);
                state.next_id += 1;
                state.codes.remove(code);
                Response::ok_json(&json!({
                    "access_token": access,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "scope": "https://www.googleapis.com/auth/drive.file https://www.googleapis.com/auth/drive.appdata",
                }))
            }
            "refresh_token" => {
                let mut state = self.state.lock().unwrap();
                let access = format!("access-{}", state.next_id);
                state.next_id += 1;
                Response::ok_json(&json!({
                    "access_token": access,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "scope": "https://www.googleapis.com/auth/drive.file",
                }))
            }
            _ => error(400, "Bad Request", &json!({"error": "unsupported_grant_type"})),
        }
    }

    fn drive_create(&self, req: &Request) -> Response {
        let params = parse_query(&req.query);
        if params.get("uploadType").map(|s| s.as_str()) == Some("resumable") {
            let meta: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
            let name = meta.get("name").and_then(Value::as_str).map(|s| s.to_string()).unwrap_or_else(|| "file.ladon".to_string());
            let mime_type = meta.get("mimeType").and_then(Value::as_str).map(|s| s.to_string()).unwrap_or_else(|| "application/octet-stream".to_string());
            let parents: Vec<String> = meta
                .get("parents")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let id = format!("file-{}", self.next_id());
            let mut state = self.state.lock().unwrap();
            state.sessions.insert(id.clone(), (json!({"name": name, "mimeType": mime_type, "parents": parents}), Vec::new()));
            let location = format!("/upload/drive/v3/resumable/{id}");
            Response { status: 200, reason: "OK", extra_headers: vec![("Location".into(), location), ("Content-Type".into(), "application/json".into())], body: Vec::new() }
        } else {
            let name = params.get("name").map(|s| s.to_string()).unwrap_or_else(|| "file.ladon".to_string());
            let parents: Vec<String> = params
                .get("parents")
                .map(|s| s.split(',').filter(|p| !p.is_empty()).map(String::from).collect())
                .unwrap_or_default();
            let id = format!("file-{}", self.next_id());
            let mut state = self.state.lock().unwrap();
            let file = DriveFile { id: id.clone(), name, mime_type: "application/octet-stream".to_string(), size: req.body.len() as u64, parents, created: now() };
            state.files.insert(id.clone(), file.clone());
            Response::ok_json(&file_json(&file))
        }
    }

    fn drive_upload_complete(&self, req: &Request) -> Response {
        let id = &req.path["/upload/drive/v3/resumable/".len()..];
        let mut state = self.state.lock().unwrap();
        let (meta, content) = match state.sessions.get_mut(id) {
            Some(pair) => pair,
            None => return error(404, "Not Found", &json!({"error": {"code": 404, "message": "not_found"}})),
        };
        content.extend_from_slice(&req.body);
        let name = meta.get("name").and_then(Value::as_str).map(|s| s.to_string()).unwrap_or_default();
        let mime_type = meta.get("mimeType").and_then(Value::as_str).map(|s| s.to_string()).unwrap_or_default();
        let parents: Vec<String> = meta.get("parents").and_then(Value::as_array).map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        let file = DriveFile { id: id.to_string(), name, mime_type, size: content.len() as u64, parents, created: now() };
        state.files.insert(id.to_string(), file.clone());
        state.sessions.remove(id);
        Response::ok_json(&file_json(&file))
    }

    fn drive_list(&self, req: &Request) -> Response {
        let params = parse_query(&req.query);
        let q = params.get("q").map(|s| s.as_str()).unwrap_or("");
        let want_appdata = q.contains("appDataFolder");
        let state = self.state.lock().unwrap();
        let mut files: Vec<&DriveFile> = state.files.values().filter(|f| {
            if want_appdata { f.parents.contains(&"appDataFolder".to_string()) } else { true }
        }).collect();
        files.sort_by(|a, b| a.id.cmp(&b.id));
        Response::ok_json(&json!({"files": files.iter().map(|f: &&DriveFile| file_json(*f)).collect::<Vec<_>>(), "nextPageToken": Value::Null}))
    }

    fn drive_get(&self, req: &Request) -> Response {
        let id = &req.path["/drive/v3/files/".len()..];
        let state = self.state.lock().unwrap();
        match state.files.get(id) {
            Some(file) => Response::ok_json(&file_json(file)),
            None => error(404, "Not Found", &json!({"error": {"code": 404, "message": "not_found"}})),
        }
    }

    fn drive_delete(&self, req: &Request) -> Response {
        let id = &req.path["/drive/v3/files/".len()..];
        let mut state = self.state.lock().unwrap();
        if state.files.remove(id).is_some() {
            Response { status: 204, reason: "No Content", extra_headers: vec![], body: Vec::new() }
        } else {
            error(404, "Not Found", &json!({"error": {"code": 404, "message": "not_found"}}))
        }
    }

    fn drive_changes(&self, _req: &Request) -> Response {
        Response::ok_json(&json!({"newStartPageToken": "1", "changes": []}))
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

fn redirect(location: &str) -> Response {
    Response { status: 302, reason: "Found", extra_headers: vec![("Location".into(), location.to_string())], body: Vec::new() }
}

fn error(status: u16, reason: &'static str, json: &Value) -> Response {
    let body = serde_json::to_vec(json).unwrap();
    Response { status, reason, extra_headers: vec![("Content-Type".into(), "application/json".into())], body }
}

fn now() -> String {
    format!("{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs())
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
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

fn parse_query(s: &str) -> HashMap<String, String> {
    parse_pairs(s)
}

fn parse_form(body: &[u8]) -> HashMap<String, String> {
    parse_pairs(std::str::from_utf8(body).unwrap_or(""))
}

fn parse_pairs(s: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for pair in s.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            m.insert(url_decode(k), url_decode(v));
        } else if !pair.is_empty() {
            m.insert(url_decode(pair), String::new());
        }
    }
    m
}

fn url_decode(s: &str) -> String {
    let mut out = String::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_digit(bytes[i + 1]);
            let lo = hex_digit(bytes[i + 2]);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as char);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn file_json(f: &DriveFile) -> Value {
    json!({"id": f.id, "name": f.name, "mimeType": f.mime_type, "size": f.size, "parents": f.parents, "createdTime": f.created})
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

    fn verifier_challenge() -> (String, String) {
        let verifier = "dGVzdC12ZXJpZmllcg1234567890abcdef";
        let challenge = pkce_challenge(&verifier);
        (verifier.to_string(), challenge)
    }

    #[tokio::test]
    async fn auth_auto_approve_issues_code() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.get(format!("{addr}/oauth2/v2/auth"))
            .query(&[("client_id", "cid"), ("redirect_uri", "http://127.0.0.1/cb"), ("response_type", "code"), ("code_challenge", "ch"), ("code_challenge_method", "S256"), ("state", "st-1"), ("auto", "1")])
            .send().await.unwrap();
        assert_eq!(res.status(), 302, "redirect expected, got {:?}", res.status());
        let loc = res.headers().get("location").unwrap().to_str().unwrap();
        assert!(loc.contains("code="), "location missing code: {loc}");
        assert!(loc.contains("state=st-1"), "location missing state: {loc}");
        assert!(!loc.contains("/oauth2/v2/auth"), "approval did not redirect away: {loc}");
    }

    #[tokio::test]
    async fn auth_form_shows_challenge() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.get(format!("{addr}/oauth2/v2/auth"))
            .query(&[("client_id", "cid"), ("redirect_uri", "http://127.0.0.1/cb"), ("response_type", "code"), ("code_challenge", "ch"), ("state", "st-2")])
            .send().await.unwrap();
        assert_eq!(res.status(), 200);
        let html = res.text().await.unwrap();
        assert!(html.contains("/oauth2/v2/approve"));
        assert!(html.contains("ch"));
    }

    #[tokio::test]
    async fn token_pkce_success() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let (verifier, challenge) = verifier_challenge();
        let res = c.get(format!("{addr}/oauth2/v2/auth"))
            .query(&[("client_id", "cid"), ("redirect_uri", "http://127.0.0.1/cb"), ("response_type", "code"), ("code_challenge", challenge.as_str()), ("code_challenge_method", "S256"), ("state", "st-3"), ("auto", "1")])
            .send().await.unwrap();
        let loc = res.headers().get("location").unwrap().to_str().unwrap();
        let code = loc.split("code=").nth(1).unwrap().split('&').next().unwrap();
        let res = c.post(format!("{addr}/oauth2/v2/token"))
            .form(&[("grant_type", "authorization_code"), ("code", code), ("code_verifier", &verifier)])
            .send().await.unwrap();
        assert_eq!(res.status(), 200, "token exchange failed: {:?}", res.text().await);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["token_type"], "Bearer");
        assert!(body["access_token"].as_str().unwrap().starts_with("access-"));
        assert_eq!(body["expires_in"], 3600);
    }

    #[tokio::test]
    async fn token_pkce_mismatch_rejected() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let (_verifier, challenge) = verifier_challenge();
        let res = c.get(format!("{addr}/oauth2/v2/auth"))
            .query(&[("code_challenge", challenge.as_str()), ("code_challenge_method", "S256"), ("state", "st-4"), ("auto", "1")])
            .send().await.unwrap();
        let loc = res.headers().get("location").unwrap().to_str().unwrap();
        let code = loc.split("code=").nth(1).unwrap().split('&').next().unwrap();
        let res = c.post(format!("{addr}/oauth2/v2/token"))
            .form(&[("grant_type", "authorization_code"), ("code", code), ("code_verifier", "wrong-verifier")])
            .send().await.unwrap();
        assert_eq!(res.status(), 400);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["error"], "invalid_grant");
    }

    #[tokio::test]
    async fn token_unknown_code_rejected() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.post(format!("{addr}/oauth2/v2/token"))
            .form(&[("grant_type", "authorization_code"), ("code", "does-not-exist"), ("code_verifier", "x")])
            .send().await.unwrap();
        assert_eq!(res.status(), 400);
    }

    #[tokio::test]
    async fn token_refresh_works() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.post(format!("{addr}/oauth2/v2/token"))
            .form(&[("grant_type", "refresh_token"), ("refresh_token", "any-refresh-token")])
            .send().await.unwrap();
        assert_eq!(res.status(), 200);
        let body: Value = res.json().await.unwrap();
        assert!(body["access_token"].as_str().unwrap().starts_with("access-"));
    }

    #[tokio::test]
    async fn drive_resumable_upload_round_trip() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.post(format!("{addr}/drive/v3/files"))
            .query(&[("uploadType", "resumable")])
            .json(&json!({"name": "report.ladon", "mimeType": "application/octet-stream", "parents": ["appDataFolder"]}))
            .send().await.unwrap();
        assert_eq!(res.status(), 200, "resumable initiate failed: {:?}", res.text().await);
        let location = res.headers().get("location").unwrap().to_str().unwrap();
        assert!(location.starts_with("/upload/drive/v3/resumable/"));
        let id = location.trim_start_matches("/upload/drive/v3/resumable/");

        let res = c.put(format!("{addr}{location}")).body("hello drive").send().await.unwrap();
        assert_eq!(res.status(), 200, "resumable upload failed: {:?}", res.text().await);
        let file: Value = res.json().await.unwrap();
        assert_eq!(file["id"], id);
        assert_eq!(file["name"], "report.ladon");
        assert_eq!(file["size"], 11);

        let res = c.get(format!("{addr}/drive/v3/files/{id}")).send().await.unwrap();
        assert_eq!(res.status(), 200);
        let file: Value = res.json().await.unwrap();
        assert_eq!(file["parents"], json!(["appDataFolder"]));

        let res = c.get(format!("{addr}/drive/v3/files")).query(&[("q", "'appDataFolder' in parents")]).send().await.unwrap();
        assert_eq!(res.status(), 200);
        let list: Value = res.json().await.unwrap();
        assert!(list["files"].as_array().unwrap().iter().any(|f| f["id"] == id));

        let res = c.delete(format!("{addr}/drive/v3/files/{id}")).send().await.unwrap();
        assert_eq!(res.status(), 204);
        let res = c.get(format!("{addr}/drive/v3/files/{id}")).send().await.unwrap();
        assert_eq!(res.status(), 404);
    }

    #[tokio::test]
    async fn drive_direct_upload() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.post(format!("{addr}/drive/v3/files")).query(&[("name", "direct.ladon"), ("parents", "appDataFolder")]).body("direct payload").send().await.unwrap();
        assert_eq!(res.status(), 200, "direct upload failed: {:?}", res.text().await);
        let file: Value = res.json().await.unwrap();
        assert_eq!(file["size"], 14);
        assert_eq!(file["parents"], json!(["appDataFolder"]));
    }

    #[tokio::test]
    async fn drive_changes_empty() {
        let (addr, _handle) = spawn(Fault::None).await;
        let c = client();
        let res = c.get(format!("{addr}/drive/v3/changes")).send().await.unwrap();
        assert_eq!(res.status(), 200);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["newStartPageToken"], "1");
        assert!(body["changes"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn fault_server_error() {
        let (addr, _handle) = spawn(Fault::ServerError).await;
        let c = client();
        let res = c.get(format!("{addr}/drive/v3/changes")).send().await.unwrap();
        assert_eq!(res.status(), 500);
    }

    #[tokio::test]
    async fn fault_rate_limit() {
        let (addr, _handle) = spawn(Fault::RateLimit).await;
        let c = client();
        let res = c.post(format!("{addr}/drive/v3/files")).body("x").send().await.unwrap();
        assert_eq!(res.status(), 429);
    }

    #[tokio::test]
    async fn fault_unauthorized_blocks_token() {
        let (addr, _handle) = spawn(Fault::Unauthorized).await;
        let c = client();
        let res = c.post(format!("{addr}/oauth2/v2/token")).form(&[("grant_type", "refresh_token"), ("refresh_token", "x")]).send().await.unwrap();
        assert_eq!(res.status(), 401);
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let fault = Fault::from(std::env::var("MOCK_GOOGLE_FAULT").as_deref().unwrap_or(""));
    let addr: SocketAddr = std::env::var("MOCK_GOOGLE_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:18080".to_string())
        .parse()
        .expect("MOCK_GOOGLE_ADDR must be host:port");
    let listener = TcpListener::bind(addr).await?;
    println!("mock-google listening on {addr}");
    App::serve(listener, App::new(fault).state).await
}
