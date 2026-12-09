//! A2A (Agent-to-Agent) protocol for collaborative file discovery.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use anyhow::Result;
use tokio::net::UdpSocket;
use tokio::sync::{RwLock, mpsc};
use serde::{Deserialize, Serialize};

use crate::mcp_file_discovery::search::SearchEngine;

/// A2A message types.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum A2AMessage {
    Query {
        query_id: String,
        query: String,
        capabilities: Vec<String>,
        sender_id: String,
        sender_name: String,
        sender_endpoint: String,
        ttl: u32,
    },
    Response {
        query_id: String,
        responder_id: String,
        responder_name: String,
        results: Vec<crate::mcp_file_discovery::index::SearchResult>,
        latency_ms: u64,
    },
    Advertise {
        agent_id: String,
        agent_name: String,
        capabilities: Vec<String>,
        endpoint: String,
        ttl: u32,
    },
    Heartbeat {
        agent_id: String,
    },
}

impl A2AMessage {
    pub fn encode(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        Ok(serde_json::from_slice(data)?)
    }
}

/// A2A peer information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Peer {
    pub agent_id: String,
    pub agent_name: String,
    pub capabilities: Vec<String>,
    pub endpoint: String,
    pub last_seen: u64,  // Unix timestamp
    pub expires_at: u64, // Unix timestamp
}

/// A2A gateway for peer discovery and query routing.
pub struct A2AGateway {
    config: Arc<crate::mcp_file_discovery::config::A2AConfig>,
    search_engine: Arc<SearchEngine>,
    peers: Arc<RwLock<HashMap<String, Peer>>>,
    local_agent_id: String,
    local_agent_name: String,
    local_endpoint: String,
    local_capabilities: Vec<String>,
    socket: Option<Arc<UdpSocket>>,
    // tx: Option<mpsc::Sender<A2AMessage>>, // Not used currently
}

impl A2AGateway {
    pub async fn new(
        config: &Arc<crate::mcp_file_discovery::config::A2AConfig>,
        search_engine: Arc<SearchEngine>,
    ) -> Result<Self> {
        let local_agent_id = uuid::Uuid::new_v4().to_string();
        let local_agent_name = format!("ladon-{}", &local_agent_id[..8]);
        let local_endpoint = config.listen_addr.clone();
        let local_capabilities = vec!["file_discovery".to_string(), "semantic_search".to_string()];

        Ok(Self {
            config: Arc::clone(config),
            search_engine,
            peers: Arc::new(RwLock::new(HashMap::new())),
            local_agent_id,
            local_agent_name,
            local_endpoint,
            local_capabilities,
            socket: None,
        })
    }

    /// Start the A2A gateway (bind socket, start listeners).
    pub async fn start(&mut self) -> Result<()> {
        let socket = UdpSocket::bind(&self.config.listen_addr).await?;
        let local_addr = socket.local_addr()?;
        tracing::info!("A2A gateway listening on {}", local_addr);

        self.socket = Some(Arc::new(socket));

        // Start multicast listener
        self.start_multicast_listener().await?;

        // Start peer cleanup task
        self.start_peer_cleanup().await;

        // Start heartbeat task
        self.start_heartbeat().await;

        Ok(())
    }

    async fn start_multicast_listener(&self) -> Result<()> {
        let socket = Arc::clone(self.socket.as_ref().unwrap());
        let peers = Arc::clone(&self.peers);
        let config = Arc::clone(&self.config);
        let local_agent_id = self.local_agent_id.clone();

        let discovery_addr: SocketAddr = self.config.discovery_addr.parse()?;
        let multicast_ip = match discovery_addr.ip() {
            IpAddr::V4(ip) => ip,
            IpAddr::V6(_) => return Err(anyhow::anyhow!("IPv6 multicast not supported yet")),
        };

        // Join multicast group
        socket.join_multicast_v4(multicast_ip, Ipv4Addr::UNSPECIFIED)?;

        let (tx, mut rx) = mpsc::channel::<(Vec<u8>, SocketAddr)>(1000);

        // Spawn receive task
        let socket_clone = Arc::clone(&socket);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            loop {
                match socket_clone.recv_from(&mut buf).await {
                    Ok((len, addr)) => {
                        let data = buf[..len].to_vec();
                        let _ = tx.send((data, addr)).await;
                    }
                    Err(e) => {
                        tracing::warn!("A2A recv error: {}", e);
                    }
                }
            }
        });

        // Spawn message processing task
        let peers_clone = Arc::clone(&peers);
        let config_clone = Arc::clone(&config);
        let local_agent_id_clone = local_agent_id.clone();
        tokio::spawn(async move {
            while let Some((data, addr)) = rx.recv().await {
                if let Ok(msg) = A2AMessage::decode(&data) {
                    Self::process_message(msg, addr, &peers_clone, &config_clone, &local_agent_id_clone).await;
                }
            }
        });

        tracing::info!("A2A multicast listener started on {}", discovery_addr);
        Ok(())
    }

    async fn process_message(
        msg: A2AMessage,
        from: SocketAddr,
        peers: &Arc<RwLock<HashMap<String, Peer>>>,
        config: &Arc<crate::mcp_file_discovery::config::A2AConfig>,
        local_agent_id: &str,
    ) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();

        match msg {
            A2AMessage::Advertise { agent_id, agent_name, capabilities, endpoint, ttl } => {
                if agent_id == local_agent_id {
                    return; // Ignore own advertisements
                }

                let mut peers_guard = peers.write().await;
                if peers_guard.len() >= config.max_peers {
                    tracing::warn!("Max peers reached, ignoring advertise from {}", agent_id);
                    return;
                }

                let expires_at = now + ttl as u64;
                let agent_id_for_log = agent_id.clone();
                let peer = Peer {
                    agent_id: agent_id.clone(),
                    agent_name,
                    capabilities,
                    endpoint,
                    last_seen: now,
                    expires_at,
                };
                peers_guard.insert(agent_id, peer);
                tracing::debug!("Discovered peer: {}", agent_id_for_log);
            }
            A2AMessage::Heartbeat { agent_id } => {
                if agent_id == local_agent_id {
                    return;
                }
                let mut peers_guard = peers.write().await;
                if let Some(peer) = peers_guard.get_mut(&agent_id) {
                    peer.last_seen = now;
                    peer.expires_at = now + config.ttl_seconds;
                }
            }
            A2AMessage::Query { query_id, query, capabilities, sender_id, sender_name, sender_endpoint, ttl } => {
                if sender_id == local_agent_id {
                    return;
                }

                // Update peer info
                {
                    let mut peers_guard = peers.write().await;
                    let peer = peers_guard.entry(sender_id.clone()).or_insert(Peer {
                        agent_id: sender_id.clone(),
                        agent_name: sender_name.clone(),
                        capabilities: capabilities.clone(),
                        endpoint: sender_endpoint.clone(),
                        last_seen: now,
                        expires_at: now + config.ttl_seconds,
                    });
                    peer.last_seen = now;
                    peer.expires_at = now + config.ttl_seconds;
                }

                // TODO: Process query and send response
                tracing::debug!("Received query {} from {}", query_id, sender_id);
            }
            A2AMessage::Response { query_id, responder_id, responder_name, results, latency_ms } => {
                tracing::debug!("Received response for query {} from {}", query_id, responder_id);
                // TODO: Handle response aggregation
            }
        }
    }

    async fn start_peer_cleanup(&self) {
        let peers = Arc::clone(&self.peers);
        let ttl = self.config.ttl_seconds;

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            loop {
                interval.tick().await;
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                let mut peers_guard = peers.write().await;
                peers_guard.retain(|_, peer| peer.expires_at > now);
            }
        });
    }

    async fn start_heartbeat(&self) {
        let socket = Arc::clone(self.socket.as_ref().unwrap());
        let config = Arc::clone(&self.config);
        let agent_id = self.local_agent_id.clone();
        let agent_name = self.local_agent_name.clone();
        let capabilities = self.local_capabilities.clone();
        let endpoint = self.local_endpoint.clone();
        let ttl = self.config.ttl_seconds;

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(ttl / 3));
            loop {
                interval.tick().await;

                let msg = A2AMessage::Heartbeat {
                    agent_id: agent_id.clone(),
                };

                if let Ok(data) = msg.encode() {
                    if let Ok(addr) = config.discovery_addr.parse::<SocketAddr>() {
                        let _ = socket.send_to(&data, addr).await;
                    }
                }
            }
        });
    }

    /// Broadcast a query to peers.
    pub async fn query(
        &self,
        query: &str,
        capabilities: Vec<String>,
        timeout_ms: u64,
        max_responders: usize,
    ) -> Result<A2AQueryResult> {
        let query_id = uuid::Uuid::new_v4().to_string();

        // Search locally
        let local_results = self.search_engine
            .search(query, "hybrid", 0.7, max_responders, true, false, serde_json::json!({}))
            .await?;

        // Broadcast query to peers
        if let Some(socket) = &self.socket {
            let msg = A2AMessage::Query {
                query_id: query_id.clone(),
                query: query.to_string(),
                capabilities,
                sender_id: self.local_agent_id.clone(),
                sender_name: self.local_agent_name.clone(),
                sender_endpoint: self.local_endpoint.clone(),
                ttl: 3,
            };

            if let Ok(data) = msg.encode() {
                if let Ok(addr) = self.config.discovery_addr.parse::<SocketAddr>() {
                    let _ = socket.send_to(&data, addr).await;
                }
            }
        }

        // Wait for responses (simplified - in production would collect responses)
        tokio::time::sleep(Duration::from_millis(timeout_ms)).await;

        Ok(A2AQueryResult {
            responses: vec![A2AResponse {
                agent_id: self.local_agent_id.clone(),
                agent_name: self.local_agent_name.clone(),
                results: local_results,
                latency_ms: 0,
            }],
            merged_results: vec![], // TODO: merge peer responses
        })
    }

    /// Advertise capabilities to the network.
    pub async fn advertise(&self, capabilities: Vec<String>, endpoint: String, ttl_seconds: u64) -> Result<()> {
        let msg = A2AMessage::Advertise {
            agent_id: self.local_agent_id.clone(),
            agent_name: self.local_agent_name.clone(),
            capabilities,
            endpoint,
            ttl: ttl_seconds as u32,
        };

        if let Some(socket) = &self.socket {
            if let Ok(data) = msg.encode() {
                if let Ok(addr) = self.config.discovery_addr.parse::<SocketAddr>() {
                    socket.send_to(&data, addr).await?;
                }
            }
        }

        Ok(())
    }

    /// Get known peers.
    pub async fn peers(&self) -> Vec<Peer> {
        let peers_guard = self.peers.read().await;
        peers_guard.values().cloned().collect()
    }
}

/// A2A query result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2AQueryResult {
    pub responses: Vec<A2AResponse>,
    pub merged_results: Vec<crate::mcp_file_discovery::index::SearchResult>,
}

/// A2A response from a peer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2AResponse {
    pub agent_id: String,
    pub agent_name: String,
    pub results: Vec<crate::mcp_file_discovery::index::SearchResult>,
    pub latency_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a2a_message_serialization() {
        let msg = A2AMessage::Query {
            query_id: "test".to_string(),
            query: "test query".to_string(),
            capabilities: vec!["search".to_string()],
            sender_id: "agent1".to_string(),
            sender_name: "Agent 1".to_string(),
            sender_endpoint: "127.0.0.1:1234".to_string(),
            ttl: 3,
        };

        let json = serde_json::to_string(&msg).unwrap();
        let parsed: A2AMessage = serde_json::from_str(&json).unwrap();

        match parsed {
            A2AMessage::Query { query_id, .. } => assert_eq!(query_id, "test"),
            _ => panic!("Wrong message type"),
        }
    }

    #[test]
    fn test_a2a_message_encode_decode() {
        let msg = A2AMessage::Advertise {
            agent_id: "agent1".to_string(),
            agent_name: "Agent 1".to_string(),
            capabilities: vec!["search".to_string()],
            endpoint: "127.0.0.1:1234".to_string(),
            ttl: 300,
        };

        let encoded = msg.encode().unwrap();
        let decoded = A2AMessage::decode(&encoded).unwrap();

        match decoded {
            A2AMessage::Advertise { agent_id, .. } => assert_eq!(agent_id, "agent1"),
            _ => panic!("Wrong message type"),
        }
    }

    #[test]
    fn test_all_message_types_serialization() {
        // Test Query
        let query = A2AMessage::Query {
            query_id: "q1".to_string(),
            query: "test".to_string(),
            capabilities: vec!["search".to_string()],
            sender_id: "agent1".to_string(),
            sender_name: "Agent 1".to_string(),
            sender_endpoint: "127.0.0.1:1234".to_string(),
            ttl: 3,
        };
        let encoded = query.encode().unwrap();
        let decoded = A2AMessage::decode(&encoded).unwrap();
        match decoded {
            A2AMessage::Query { query_id, .. } => assert_eq!(query_id, "q1"),
            _ => panic!(),
        }

        // Test Response
        let response = A2AMessage::Response {
            query_id: "q1".to_string(),
            responder_id: "agent2".to_string(),
            responder_name: "Agent 2".to_string(),
            results: vec![],
            latency_ms: 10,
        };
        let encoded = response.encode().unwrap();
        let decoded = A2AMessage::decode(&encoded).unwrap();
        match decoded {
            A2AMessage::Response { query_id, .. } => assert_eq!(query_id, "q1"),
            _ => panic!(),
        }

        // Test Advertise
        let advertise = A2AMessage::Advertise {
            agent_id: "agent1".to_string(),
            agent_name: "Agent 1".to_string(),
            capabilities: vec!["search".to_string()],
            endpoint: "127.0.0.1:1234".to_string(),
            ttl: 300,
        };
        let encoded = advertise.encode().unwrap();
        let decoded = A2AMessage::decode(&encoded).unwrap();
        match decoded {
            A2AMessage::Advertise { agent_id, .. } => assert_eq!(agent_id, "agent1"),
            _ => panic!(),
        }

        // Test Heartbeat
        let heartbeat = A2AMessage::Heartbeat {
            agent_id: "agent1".to_string(),
        };
        let encoded = heartbeat.encode().unwrap();
        let decoded = A2AMessage::decode(&encoded).unwrap();
        match decoded {
            A2AMessage::Heartbeat { agent_id } => assert_eq!(agent_id, "agent1"),
            _ => panic!(),
        }
    }

    #[test]
    fn test_peer_serialization() {
        let peer = Peer {
            agent_id: "agent1".to_string(),
            agent_name: "Agent 1".to_string(),
            capabilities: vec!["search".to_string(), "index".to_string()],
            endpoint: "127.0.0.1:1234".to_string(),
            last_seen: 1234567890,
            expires_at: 1234567890 + 300,
        };

        let json = serde_json::to_string(&peer).unwrap();
        let parsed: Peer = serde_json::from_str(&json).unwrap();
        
        assert_eq!(parsed.agent_id, "agent1");
        assert_eq!(parsed.capabilities.len(), 2);
        assert_eq!(parsed.endpoint, "127.0.0.1:1234");
    }

    #[test]
    fn test_a2a_query_result_serialization() {
        let result = A2AQueryResult {
            responses: vec![
                A2AResponse {
                    agent_id: "agent1".to_string(),
                    agent_name: "Agent 1".to_string(),
                    results: vec![],
                    latency_ms: 10,
                }
            ],
            merged_results: vec![],
        };

        let json = serde_json::to_string(&result).unwrap();
        let parsed: A2AQueryResult = serde_json::from_str(&json).unwrap();
        
        assert_eq!(parsed.responses.len(), 1);
        assert_eq!(parsed.responses[0].agent_id, "agent1");
    }

    #[tokio::test]
    async fn test_a2a_gateway_creation() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let config = Arc::new(crate::mcp_file_discovery::config::Config {
            a2a: crate::mcp_file_discovery::config::A2AConfig {
                listen_addr: "127.0.0.1:0".to_string(),
                discovery_addr: "239.255.0.1:9999".to_string(),
                ttl_seconds: 30,
                max_peers: 10,
            },
            index: crate::mcp_file_discovery::config::IndexConfig {
                path: temp_dir.path().join(".ladon").join("index").to_string_lossy().to_string(),
                ..Default::default()
            },
            watcher: crate::mcp_file_discovery::config::WatcherConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        });
        let search_engine = Arc::new(SearchEngine::new(&config).await.unwrap());
        
        let gateway = A2AGateway::new(&config.a2a, search_engine).await;
        assert!(gateway.is_ok());
        
        let gateway = gateway.unwrap();
        assert!(!gateway.local_agent_id.is_empty());
        assert!(gateway.local_agent_name.starts_with("ladon-"));
        assert_eq!(gateway.local_capabilities, vec!["file_discovery", "semantic_search"]);
    }

    #[tokio::test]
    async fn test_peer_expiration() {
        use std::time::{SystemTime, UNIX_EPOCH};
        
        let peers: Arc<RwLock<HashMap<String, Peer>>> = Arc::new(RwLock::new(HashMap::new()));
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        
        // Add expired peer
        let expired_peer = Peer {
            agent_id: "expired".to_string(),
            agent_name: "Expired".to_string(),
            capabilities: vec![],
            endpoint: "127.0.0.1:1111".to_string(),
            last_seen: now - 1000,
            expires_at: now - 100,
        };
        peers.write().await.insert("expired".to_string(), expired_peer);
        
        // Add valid peer
        let valid_peer = Peer {
            agent_id: "valid".to_string(),
            agent_name: "Valid".to_string(),
            capabilities: vec![],
            endpoint: "127.0.0.1:2222".to_string(),
            last_seen: now,
            expires_at: now + 300,
        };
        peers.write().await.insert("valid".to_string(), valid_peer);
        
        // Cleanup expired
        let mut peers_guard = peers.write().await;
        peers_guard.retain(|_, peer| peer.expires_at > now);
        
        assert!(peers_guard.contains_key("valid"));
        assert!(!peers_guard.contains_key("expired"));
    }
}