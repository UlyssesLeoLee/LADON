use super::config::A2AConfig;
use super::search::{SearchMode, SearchFilters, HybridRanker, SearchResult};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::sleep;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct A2APeer {
    pub id: String,
    pub address: SocketAddr,
    pub capabilities: Vec<String>,
    pub last_seen: Instant,
    pub ttl: Duration,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum A2AMessage {
    Query(A2AQuery),
    Response(A2AResponse),
    Advertise(A2AAdvertise),
    Heartbeat(A2AHeartbeat),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2AQuery {
    pub query_id: String,
    pub query: String,
    pub mode: SearchMode,
    pub alpha: Option<f32>,
    pub top_k: usize,
    pub filters: Option<SearchFilters>,
    pub rerank: bool,
    pub origin_peer_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2AResponse {
    pub query_id: String,
    pub results: Vec<SearchResult>,
    pub total_hits: usize,
    pub took_ms: u64,
    pub peer_id: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2AAdvertise {
    pub peer_id: String,
    pub address: SocketAddr,
    pub capabilities: Vec<String>,
    pub ttl_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2AHeartbeat {
    pub peer_id: String,
    pub timestamp: u64,
}

/// Frame of every TCP request: the message plus the shared secret, when the receiving
/// gateway has one configured.
#[derive(Clone, Serialize, Deserialize)]
pub struct A2AEnvelope {
    #[serde(default)]
    pub token: Option<String>,
    pub message: A2AMessage,
}

/// Checks the bind policy: loopback unless `allow_non_loopback` is set, a non-empty
/// `auth_token` whenever the gateway is reachable from other hosts, and an IPv4 multicast
/// discovery group.
pub fn validate_config(config: &A2AConfig) -> Result<()> {
    if config.auth_token.as_deref() == Some("") {
        anyhow::bail!("a2a.auth_token must not be empty");
    }
    if !config.bind_addr.is_loopback() {
        if !config.allow_non_loopback {
            anyhow::bail!(
                "a2a.bind_addr {} is not loopback; set a2a.allow_non_loopback to expose the gateway",
                config.bind_addr
            );
        }
        if config.auth_token.is_none() {
            anyhow::bail!("a2a.auth_token is required when the gateway binds a non-loopback address");
        }
    }
    let group: Ipv4Addr = config
        .discovery_addr
        .parse()
        .map_err(|_| anyhow::anyhow!("a2a.discovery_addr {} is not an IPv4 address", config.discovery_addr))?;
    if !group.is_multicast() {
        anyhow::bail!("a2a.discovery_addr {} is not a multicast group", group);
    }
    Ok(())
}

/// Constant-time token check. Both sides are hashed first, so neither the length nor the
/// position of the first difference shows in the timing.
fn token_matches(expected: &str, presented: &str) -> bool {
    let a = Sha256::digest(expected.as_bytes());
    let b = Sha256::digest(presented.as_bytes());
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// True when the request may be served: no secret configured, or the presented one matches.
fn authorized(expected: Option<&str>, presented: Option<&str>) -> bool {
    match expected {
        None => true,
        Some(expected) => presented.is_some_and(|p| token_matches(expected, p)),
    }
}

pub struct A2AGateway {
    config: A2AConfig,
    local_peer_id: String,
    peers: Arc<Mutex<HashMap<String, A2APeer>>>,
    udp_socket: Option<UdpSocket>,
    tcp_listener: Option<Arc<TcpListener>>,
    tcp_local_addr: Option<SocketAddr>,
    query_handler: Option<Arc<HybridRanker>>,
    pending_queries: Arc<Mutex<HashMap<String, mpsc::Sender<A2AResponse>>>>,
}

impl A2AGateway {
    /// Refuses a configuration that would expose the gateway without opt-in and a token.
    pub fn new(config: A2AConfig, query_handler: Arc<HybridRanker>) -> Result<Self> {
        validate_config(&config)?;
        let local_peer_id = Uuid::new_v4().to_string();
        
        Ok(Self {
            config,
            local_peer_id,
            peers: Arc::new(Mutex::new(HashMap::new())),
            udp_socket: None,
            tcp_listener: None,
            tcp_local_addr: None,
            query_handler: Some(query_handler),
            pending_queries: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Starts the TCP server on `bind_addr`. Multicast discovery reaches other hosts, so it
    /// runs only when the gateway is opted in to a non-loopback address; a loopback gateway
    /// serves local clients only.
    pub async fn start(&mut self) -> Result<()> {
        self.start_tcp_server().await?;
        if self.config.bind_addr.is_loopback() {
            log::info!("A2A gateway is loopback-only; multicast discovery is disabled");
            return Ok(());
        }
        self.start_udp_discovery().await?;
        self.start_heartbeat().await?;
        Ok(())
    }

    /// Address the TCP server actually listens on (after `start`).
    pub fn tcp_local_addr(&self) -> Option<SocketAddr> {
        self.tcp_local_addr
    }

    fn multicast_group(&self) -> Result<SocketAddrV4> {
        let group: Ipv4Addr = self.config.discovery_addr.parse()?;
        Ok(SocketAddrV4::new(group, self.config.discovery_port))
    }

    async fn start_udp_discovery(&mut self) -> Result<()> {
        // Sender and receiver share one socket bound to the configured discovery port and
        // joined to the configured group, so peers using the same config hear each other.
        let group = self.multicast_group()?;
        let multicast_addr = SocketAddr::V4(group);
        let interface = match self.config.bind_addr {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
        };

        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), group.port()))?;
        socket.join_multicast_v4(group.ip(), &interface)?;
        socket.set_multicast_ttl_v4(2)?;
        socket.set_nonblocking(true)?;
        
        self.udp_socket = Some(socket.try_clone()?);
        let sender = socket.try_clone()?;
        
        let peers = self.peers.clone();
        let local_peer_id = self.local_peer_id.clone();
        let max_peers = self.config.max_peers;

        tokio::spawn(async move {
            let mut buf = [0u8; 65536];
            loop {
                match socket.recv_from(&mut buf) {
                    Ok((len, _src)) => {
                        if let Ok(msg) = serde_json::from_slice::<A2AMessage>(&buf[..len]) {
                            match msg {
                                A2AMessage::Advertise(adv) => {
                                    if adv.peer_id != local_peer_id {
                                        let mut peers_lock = peers.lock().await;
                                        // Advertisements are unauthenticated: cap the table.
                                        if peers_lock.len() >= max_peers && !peers_lock.contains_key(&adv.peer_id) {
                                            continue;
                                        }
                                        peers_lock.insert(adv.peer_id.clone(), A2APeer {
                                            id: adv.peer_id,
                                            address: adv.address,
                                            capabilities: adv.capabilities,
                                            last_seen: Instant::now(),
                                            ttl: Duration::from_secs(adv.ttl_seconds),
                                        });
                                    }
                                }
                                A2AMessage::Heartbeat(hb) => {
                                    let mut peers_lock = peers.lock().await;
                                    if let Some(peer) = peers_lock.get_mut(&hb.peer_id) {
                                        peer.last_seen = Instant::now();
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        sleep(Duration::from_millis(100)).await;
                    }
                    Err(e) => {
                        log::warn!("UDP recv error: {}", e);
                        sleep(Duration::from_millis(1000)).await;
                    }
                }
            }
        });

        let socket = sender;
        let local_peer_id = self.local_peer_id.clone();
        let config = self.config.clone();
        let tcp_port = self.tcp_local_addr.map_or(config.tcp_port, |a| a.port());

        tokio::spawn(async move {
            let advertise = A2AAdvertise {
                peer_id: local_peer_id,
                address: SocketAddr::new(config.bind_addr, tcp_port),
                capabilities: vec!["search".to_string(), "rerank".to_string()],
                ttl_seconds: config.ttl_seconds,
            };
            let msg = A2AMessage::Advertise(advertise);
            let Ok(data) = serde_json::to_vec(&msg) else { return };
            
            loop {
                let _ = socket.send_to(&data, multicast_addr);
                sleep(Duration::from_secs((config.ttl_seconds / 3).max(1))).await;
            }
        });

        Ok(())
    }

    async fn start_tcp_server(&mut self) -> Result<()> {
        let addr = SocketAddr::new(self.config.bind_addr, self.config.tcp_port);
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        
        log::info!("A2A TCP server listening on {}", local_addr);

        let listener = Arc::new(listener);
        self.tcp_listener = Some(listener.clone());
        self.tcp_local_addr = Some(local_addr);

        let query_handler = self.query_handler.clone();
        let pending_queries = self.pending_queries.clone();
        let auth_token: Option<Arc<str>> = self.config.auth_token.as_deref().map(Arc::from);

        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, addr)) => {
                        let query_handler = query_handler.clone();
                        let pending_queries = pending_queries.clone();
                        let auth_token = auth_token.clone();

                        tokio::spawn(async move {
                            if let Err(e) = handle_tcp_connection(stream, addr, auth_token.as_deref(), query_handler, pending_queries).await {
                                log::warn!("TCP connection error: {}", e);
                            }
                        });
                    }
                    Err(e) => {
                        log::warn!("TCP accept error: {}", e);
                    }
                }
            }
        });

        Ok(())
    }

    async fn start_heartbeat(&self) -> Result<()> {
        let peers = self.peers.clone();
        let Some(udp_socket) = self.udp_socket.as_ref() else { return Ok(()) };
        let udp_socket = udp_socket.try_clone()?;
        let multicast_addr = SocketAddr::V4(self.multicast_group()?);
        let local_peer_id = self.local_peer_id.clone();
        let _config = self.config.clone();

        tokio::spawn(async move {
            loop {
                sleep(Duration::from_secs(10)).await;
                
                let heartbeat = A2AHeartbeat {
                    peer_id: local_peer_id.clone(),
                    timestamp: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs()),
                };
                let msg = A2AMessage::Heartbeat(heartbeat);
                if let Ok(data) = serde_json::to_vec(&msg) {
                    let _ = udp_socket.send_to(&data, multicast_addr);
                }
                
                let mut peers_lock = peers.lock().await;
                let now = Instant::now();
                peers_lock.retain(|_, peer| now.duration_since(peer.last_seen) < peer.ttl);
            }
        });

        Ok(())
    }

    pub async fn query_peers(
        &self,
        query: &str,
        mode: SearchMode,
        alpha: Option<f32>,
        top_k: usize,
        filters: Option<SearchFilters>,
        rerank: bool,
    ) -> Result<Vec<A2AResponse>> {
        let query_id = Uuid::new_v4().to_string();
        let (tx, mut rx) = mpsc::channel(32);

        {
            let mut pending = self.pending_queries.lock().await;
            pending.insert(query_id.clone(), tx);
        }

        let peers: Vec<A2APeer> = {
            let peers_lock = self.peers.lock().await;
            peers_lock.values().cloned().collect()
        };

        let a2a_query = A2AQuery {
            query_id: query_id.clone(),
            query: query.to_string(),
            mode,
            alpha,
            top_k,
            filters,
            rerank,
            origin_peer_id: self.local_peer_id.clone(),
        };

        let msg = A2AMessage::Query(a2a_query);
        let data = serde_json::to_vec(&msg)?;

        if let Some(socket) = &self.udp_socket {
            let _ = socket.send_to(&data, SocketAddr::V4(self.multicast_group()?));
        }

        let mut responses = Vec::new();
        let timeout = Duration::from_millis(self.config.query_timeout_ms);
        let start = Instant::now();

        while start.elapsed() < timeout {
            tokio::select! {
                Some(response) = rx.recv() => {
                    responses.push(response);
                }
                _ = sleep(Duration::from_millis(10)) => {
                    if responses.len() >= peers.len() {
                        break;
                    }
                }
            }
        }

        {
            let mut pending = self.pending_queries.lock().await;
            pending.remove(&query_id);
        }

        Ok(responses)
    }

    pub async fn peers(&self) -> Vec<A2APeer> {
        self.peers.lock().await.values().cloned().collect()
    }

    pub fn local_peer_id(&self) -> &str {
        &self.local_peer_id
    }
}

/// Serves one request framed as an [`A2AEnvelope`]. A request whose token does not match
/// the configured secret is dropped unanswered.
async fn handle_tcp_connection(
    mut stream: TcpStream,
    addr: SocketAddr,
    auth_token: Option<&str>,
    query_handler: Option<Arc<HybridRanker>>,
    pending_queries: Arc<Mutex<HashMap<String, mpsc::Sender<A2AResponse>>>>,
) -> Result<()> {
    let mut buf = vec![0u8; 65536];
    let len = stream.read(&mut buf).await?;
    
    if len == 0 {
        return Ok(());
    }

    let envelope: A2AEnvelope = serde_json::from_slice(&buf[..len])?;
    if !authorized(auth_token, envelope.token.as_deref()) {
        anyhow::bail!("unauthorized A2A request from {}", addr);
    }
    let msg = envelope.message;

    match msg {
        A2AMessage::Query(query) => {
            if let Some(handler) = query_handler {
                let response = handler
                    .search(
                        &query.query,
                        query.mode,
                        query.alpha,
                        query.top_k,
                        query.filters,
                        query.rerank,
                    )
                    .await
                    .map(|sr| A2AResponse {
                        query_id: query.query_id.clone(),
                        results: sr.results,
                        total_hits: sr.total_hits,
                        took_ms: sr.took_ms,
                        peer_id: "local".to_string(),
                        error: None,
                    })
                    .unwrap_or_else(|e| A2AResponse {
                        query_id: query.query_id,
                        results: Vec::new(),
                        total_hits: 0,
                        took_ms: 0,
                        peer_id: "local".to_string(),
                        error: Some(e.to_string()),
                    });

                let response_data = serde_json::to_vec(&A2AMessage::Response(response))?;
                stream.write_all(&response_data).await?;
            }
        }
        A2AMessage::Response(response) => {
            let tx = {
                let mut pending = pending_queries.lock().await;
                pending.remove(&response.query_id)
            };
            if let Some(tx) = tx {
                let _ = tx.send(response).await;
            }
        }
        _ => {}
    }

    Ok(())
}

pub struct ResponseMerger;

impl ResponseMerger {
    pub fn merge(responses: Vec<A2AResponse>, top_k: usize) -> Vec<SearchResult> {
        let mut all_results: HashMap<String, SearchResult> = HashMap::new();

        for response in responses {
            for result in response.results {
                let key = format!("{}:{}", result.file_id, result.chunk_index);
                let entry = all_results.entry(key).or_insert(result.clone());
                if result.combined_score > entry.combined_score {
                    *entry = result;
                }
            }
        }

        let mut results: Vec<SearchResult> = all_results.into_values().collect();
        results.sort_by(|a, b| b.combined_score.total_cmp(&a.combined_score));
        results.truncate(top_k);
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a2a_config_default() {
        let config = A2AConfig::default();
        assert_eq!(config.discovery_addr, "239.255.0.1");
        assert_eq!(config.discovery_port, 5353);
        assert_eq!(config.tcp_port, 5354);
    }

    #[test]
    fn test_response_merger() {
        let responses = vec![
            A2AResponse {
                query_id: "q1".to_string(),
                results: vec![crate::mcp_file_discovery::search::SearchResult {
                    file_id: "f1".to_string(),
                    file_path: "test1.rs".to_string(),
                    chunk_index: 0,
                    content: "test".to_string(),
                    start_line: 1,
                    end_line: 10,
                    semantic_score: Some(0.9),
                    lexical_score: Some(0.8),
                    combined_score: 0.85,
                    language: Some("rust".to_string()),
                }],
                total_hits: 1,
                took_ms: 10,
                peer_id: "p1".to_string(),
                error: None,
            },
        ];

        let merged = ResponseMerger::merge(responses, 10);
        assert_eq!(merged.len(), 1);
    }

    fn scored(file_id: &str, score: f32) -> SearchResult {
        SearchResult {
            file_id: file_id.to_string(),
            file_path: format!("{}.rs", file_id),
            chunk_index: 0,
            content: String::new(),
            start_line: 1,
            end_line: 1,
            semantic_score: None,
            lexical_score: None,
            combined_score: score,
            language: None,
        }
    }

    #[test]
    fn response_merger_tolerates_nan_scores() {
        let responses = vec![A2AResponse {
            query_id: "q".to_string(),
            results: vec![scored("a", f32::NAN), scored("b", 0.9), scored("c", 0.1)],
            total_hits: 3,
            took_ms: 0,
            peer_id: "p".to_string(),
            error: None,
        }];
        let merged = ResponseMerger::merge(responses, 10);
        assert_eq!(merged.len(), 3);
        let b = merged.iter().position(|r| r.file_id == "b").unwrap();
        let c = merged.iter().position(|r| r.file_id == "c").unwrap();
        assert!(b < c);
    }

    #[test]
    fn validate_config_enforces_loopback_opt_in_and_token() {
        assert!(validate_config(&A2AConfig::default()).is_ok());

        let exposed = A2AConfig { bind_addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED), ..A2AConfig::default() };
        assert!(validate_config(&exposed).is_err());

        let opted_in_no_token = A2AConfig { allow_non_loopback: true, ..exposed.clone() };
        assert!(validate_config(&opted_in_no_token).is_err());

        let opted_in = A2AConfig { auth_token: Some("s3cret".to_string()), ..opted_in_no_token.clone() };
        assert!(validate_config(&opted_in).is_ok());

        let empty_token = A2AConfig { auth_token: Some(String::new()), ..A2AConfig::default() };
        assert!(validate_config(&empty_token).is_err());

        let unicast_group = A2AConfig { discovery_addr: "10.0.0.1".to_string(), ..A2AConfig::default() };
        assert!(validate_config(&unicast_group).is_err());
    }

    #[test]
    fn multicast_group_uses_the_configured_address_and_port() {
        let dir = tempfile::tempdir().unwrap();
        let config = A2AConfig { discovery_addr: "239.1.2.3".to_string(), discovery_port: 47000, ..A2AConfig::default() };
        let gateway = A2AGateway::new(config, test_ranker(dir.path())).unwrap();
        let group = gateway.multicast_group().unwrap();
        assert_eq!(*group.ip(), Ipv4Addr::new(239, 1, 2, 3));
        assert_eq!(group.port(), 47000);
    }

    #[test]
    fn authorization_requires_matching_token() {
        assert!(authorized(None, None));
        assert!(authorized(None, Some("anything")));
        assert!(authorized(Some("s3cret"), Some("s3cret")));
        assert!(!authorized(Some("s3cret"), None));
        assert!(!authorized(Some("s3cret"), Some("s3cre")));
        assert!(!authorized(Some("s3cret"), Some("s3cret!")));
        assert!(!authorized(Some("s3cret"), Some("")));
    }

    fn test_ranker(dir: &std::path::Path) -> Arc<HybridRanker> {
        use crate::mcp_file_discovery::config::{LexicalIndexConfig, SearchConfig, VectorIndexConfig};
        use crate::mcp_file_discovery::embedding::tests::FakeEmbeddingProvider;
        use crate::mcp_file_discovery::index::{HnswIndex, LexicalIndex};
        let vector = HnswIndex::new(VectorIndexConfig::default(), dir.join("v"), 3).unwrap();
        let lexical = LexicalIndex::new(LexicalIndexConfig::default(), dir.join("l")).unwrap();
        Arc::new(HybridRanker::new(
            Arc::new(std::sync::RwLock::new(vector)),
            Arc::new(std::sync::RwLock::new(lexical)),
            SearchConfig::default(),
            Arc::new(FakeEmbeddingProvider),
        ))
    }

    async fn send(addr: SocketAddr, token: Option<&str>) -> Vec<u8> {
        let query = A2AQuery {
            query_id: "q1".to_string(),
            query: "hello".to_string(),
            mode: SearchMode::Lexical,
            alpha: None,
            top_k: 5,
            filters: None,
            rerank: false,
            origin_peer_id: "tester".to_string(),
        };
        let envelope = A2AEnvelope { token: token.map(String::from), message: A2AMessage::Query(query) };
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(&serde_json::to_vec(&envelope).unwrap()).await.unwrap();
        let mut reply = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut reply)).await;
        reply
    }

    #[tokio::test]
    async fn loopback_gateway_serves_only_requests_with_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let config = A2AConfig { tcp_port: 0, auth_token: Some("s3cret".to_string()), ..A2AConfig::default() };
        let mut gateway = A2AGateway::new(config, test_ranker(dir.path())).unwrap();
        gateway.start().await.unwrap();
        let addr = gateway.tcp_local_addr().unwrap();
        assert!(addr.ip().is_loopback());
        assert!(gateway.udp_socket.is_none(), "loopback gateway must not join multicast");

        assert!(send(addr, None).await.is_empty());
        assert!(send(addr, Some("wrong")).await.is_empty());

        let reply = send(addr, Some("s3cret")).await;
        match serde_json::from_slice::<A2AMessage>(&reply).unwrap() {
            A2AMessage::Response(r) => {
                assert_eq!(r.query_id, "q1");
                assert!(r.error.is_none());
            }
            _ => panic!("expected a response"),
        }
    }
}