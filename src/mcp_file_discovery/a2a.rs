use super::config::A2AConfig;
use super::search::{SearchMode, SearchFilters, HybridRanker, SearchResponse, SearchResult};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::sleep;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2APeer {
    pub id: String,
    pub address: SocketAddr,
    pub capabilities: Vec<String>,
    pub last_seen: u64, // Unix timestamp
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

pub struct A2AGateway {
    config: A2AConfig,
    local_peer_id: String,
    peers: Arc<Mutex<HashMap<String, A2APeer>>>,
    udp_socket: Option<UdpSocket>,
    tcp_listener: Option<Arc<TcpListener>>,
    query_handler: Option<Arc<HybridRanker>>,
    pending_queries: Arc<Mutex<HashMap<String, mpsc::Sender<A2AResponse>>>>,
}

impl A2AGateway {
    pub fn new(config: A2AConfig, query_handler: Arc<HybridRanker>) -> Result<Self> {
        let local_peer_id = Uuid::new_v4().to_string();
        
        Ok(Self {
            config,
            local_peer_id,
            peers: Arc::new(Mutex::new(HashMap::new())),
            udp_socket: None,
            tcp_listener: None,
            query_handler: Some(query_handler),
            pending_queries: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub async fn start(&mut self) -> Result<()> {
        self.start_udp_discovery().await?;
        self.start_tcp_server().await?;
        self.start_heartbeat().await?;
        Ok(())
    }

    async fn start_udp_discovery(&mut self) -> Result<()> {
        let discovery_addr: IpAddr = self.config.discovery_addr.parse()?;
        let multicast_addr = SocketAddr::new(discovery_addr, self.config.discovery_port);
        
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))?;
        socket.join_multicast_v4(&Ipv4Addr::new(239, 255, 0, 1), &Ipv4Addr::UNSPECIFIED)?;
        socket.set_multicast_ttl_v4(2)?;
        socket.set_nonblocking(true)?;
        
        self.udp_socket = Some(socket.try_clone()?);
        
        let socket = socket;
        let peers = self.peers.clone();
        let local_peer_id = self.local_peer_id.clone();
        let config = self.config.clone();

        tokio::spawn(async move {
            let mut buf = [0u8; 65536];
            loop {
                match socket.recv_from(&mut buf) {
                    Ok((len, src)) => {
                        if let Ok(msg) = serde_json::from_slice::<A2AMessage>(&buf[..len]) {
                            match msg {
                                A2AMessage::Advertise(adv) => {
                                    if adv.peer_id != local_peer_id {
                                        let mut peers_lock = peers.lock().unwrap();
                                        let now = SystemTime::now()
                                            .duration_since(UNIX_EPOCH)
                                            .unwrap()
                                            .as_secs();
                                        peers_lock.insert(adv.peer_id.clone(), A2APeer {
                                            id: adv.peer_id,
                                            address: adv.address,
                                            capabilities: adv.capabilities,
                                            last_seen: now,
                                            ttl: Duration::from_secs(adv.ttl_seconds),
                                        });
                                    }
                                }
                                A2AMessage::Heartbeat(hb) => {
                                    let mut peers_lock = peers.lock().unwrap();
                                    if let Some(peer) = peers_lock.get_mut(&hb.peer_id) {
                                        let now = SystemTime::now()
                                            .duration_since(UNIX_EPOCH)
                                            .unwrap()
                                            .as_secs();
                                        peer.last_seen = now;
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

        let socket = self.udp_socket.as_ref().unwrap().try_clone()?;
        let local_peer_id = self.local_peer_id.clone();
        let config = self.config.clone();
        
        tokio::spawn(async move {
            let advertise = A2AAdvertise {
                peer_id: local_peer_id,
                address: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), config.tcp_port),
                capabilities: vec!["search".to_string(), "rerank".to_string()],
                ttl_seconds: config.ttl_seconds,
            };
            let msg = A2AMessage::Advertise(advertise);
            let data = serde_json::to_vec(&msg).unwrap();
            
            loop {
                let _ = socket.send_to(&data, multicast_addr);
                sleep(Duration::from_secs(config.ttl_seconds / 3)).await;
            }
        });

        Ok(())
    }

    async fn start_tcp_server(&mut self) -> Result<()> {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), self.config.tcp_port);
        let listener = Arc::new(TcpListener::bind(addr).await?);
        let local_addr = listener.local_addr()?;

        log::info!("A2A TCP server listening on {}", local_addr);

        self.tcp_listener = Some(listener.clone());

        let query_handler = self.query_handler.clone();
        let pending_queries = self.pending_queries.clone();

        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, addr)) => {
                        let query_handler = query_handler.clone();
                        let pending_queries = pending_queries.clone();

                        tokio::spawn(async move {
                            if let Err(e) = handle_tcp_connection(stream, addr, query_handler, pending_queries).await {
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
        let udp_socket = self.udp_socket.as_ref().unwrap().try_clone()?;
        let discovery_addr: IpAddr = self.config.discovery_addr.parse()?;
        let multicast_addr = SocketAddr::new(discovery_addr, self.config.discovery_port);
        let local_peer_id = self.local_peer_id.clone();
        let config = self.config.clone();

        tokio::spawn(async move {
            loop {
                sleep(Duration::from_secs(10)).await;
                
                let heartbeat = A2AHeartbeat {
                    peer_id: local_peer_id.clone(),
                    timestamp: SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_secs(),
                };
                let msg = A2AMessage::Heartbeat(heartbeat);
                let data = serde_json::to_vec(&msg).unwrap();
                let _ = udp_socket.send_to(&data, multicast_addr);

                let mut peers_lock = peers.lock().unwrap();
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                peers_lock.retain(|_, peer| now.saturating_sub(peer.last_seen) < peer.ttl.as_secs());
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
            let mut pending = self.pending_queries.lock().unwrap();
            pending.insert(query_id.clone(), tx);
        }

        let peers: Vec<A2APeer> = {
            let peers_lock = self.peers.lock().unwrap();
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
            let discovery_addr: IpAddr = self.config.discovery_addr.parse()?;
            let multicast_addr = SocketAddr::new(discovery_addr, self.config.discovery_port);
            let _ = socket.send_to(&data, multicast_addr);
        }

        let mut responses = Vec::new();
        let timeout = Duration::from_millis(self.config.query_timeout_ms);
        let start = SystemTime::now();

        while start.elapsed().unwrap_or(Duration::MAX) < timeout {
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
            let mut pending = self.pending_queries.lock().unwrap();
            pending.remove(&query_id);
        }

        Ok(responses)
    }

    pub fn peers(&self) -> Vec<A2APeer> {
        self.peers.lock().unwrap().values().cloned().collect()
    }

    pub fn local_peer_id(&self) -> &str {
        &self.local_peer_id
    }
}

async fn handle_tcp_connection(
    mut stream: TcpStream,
    addr: SocketAddr,
    query_handler: Option<Arc<HybridRanker>>,
    pending_queries: Arc<Mutex<HashMap<String, mpsc::Sender<A2AResponse>>>>,
) -> Result<()> {
    let mut buf = vec![0u8; 65536];
    let len = stream.read(&mut buf).await?;
    
    if len == 0 {
        return Ok(());
    }

    let msg: A2AMessage = serde_json::from_slice(&buf[..len])?;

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
                let mut pending = pending_queries.lock().unwrap();
                pending.get(&response.query_id).cloned()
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
        results.sort_by(|a, b| b.combined_score.partial_cmp(&a.combined_score).unwrap());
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
                results: vec![crate::search::SearchResult {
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
}