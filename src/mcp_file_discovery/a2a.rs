//! A2A (Agent-to-Agent) protocol for collaborative file discovery.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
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
        
        Ok(())
    }

    async fn start_multicast_listener(&self) -> Result<()> {
        // TODO: Implement multicast listener
        // For now, just log
        tracing::info!("A2A multicast listener started on {}", self.config.discovery_addr);
        Ok(())
    }

    async fn start_peer_cleanup(&self) {
        let peers = Arc::clone(&self.peers);
        let ttl = self.config.ttl_seconds;

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            loop {
                interval.tick().await;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                let mut peers_guard = peers.write().await;
                peers_guard.retain(|_, peer| peer.expires_at > now);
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
        
        // For now, just search locally
        let local_results = self.search_engine
            .search(query, "hybrid", 0.7, max_responders, true, false, serde_json::json!({}))
            .await?;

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
        // TODO: Send advertise message via multicast
        tracing::info!("Advertising capabilities: {:?}", capabilities);
        Ok(())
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
}