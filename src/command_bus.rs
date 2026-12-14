//! Unified Command Bus for LADON: all write operations from GUI, CLI, MCP, Skills
//! must go through this bus. Every command is audited with actor attribution.
use crate::{engine::Engine, model::FileRecord};
use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Unique identifier for a command execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandId(pub String);

impl CommandId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

impl Default for CommandId {
    fn default() -> Self {
        Self::new()
    }
}

/// Source of a command: which interface initiated it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Copy)]
#[serde(rename_all = "lowercase")]
pub enum CommandSource {
    Cli,
    Gui,
    Mcp,
    Skill,
    Agent,
    System,
}

/// Result of a command execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResult {
    pub command_id: CommandId,
    pub source: CommandSource,
    pub actor: String,
    pub command_type: String,
    pub target: Option<String>,
    pub success: bool,
    pub message: String,
    pub timestamp: String,
    pub duration_ms: u64,
}

/// A command that can be executed through the bus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub id: CommandId,
    pub source: CommandSource,
    pub actor: String,
    pub command_type: String,
    pub payload: serde_json::Value,
    pub timestamp: String,
}

/// Audit entry for a command execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub command: Command,
    pub result: CommandResult,
    pub before_state: Option<serde_json::Value>,
    pub after_state: Option<serde_json::Value>,
}

/// Trait for command handlers.
#[async_trait::async_trait]
pub trait CommandHandler: Send + Sync {
    /// The type name this handler responds to (e.g., "tag_folder", "capture", "restore").
    fn command_type(&self) -> &'static str;

    /// Execute the command with the given engine and payload.
    async fn execute(&self, engine: &Engine, payload: &serde_json::Value, actor: &str) -> Result<CommandResult>;

    /// Optional: capture state before execution for audit.
    async fn capture_before_state(&self, _engine: &Engine, _payload: &serde_json::Value) -> Result<Option<serde_json::Value>> {
        Ok(None)
    }

    /// Optional: capture state after execution for audit.
    async fn capture_after_state(&self, _engine: &Engine, _payload: &serde_json::Value) -> Result<Option<serde_json::Value>> {
        Ok(None)
    }
}

/// The unified command bus.
pub struct CommandBus {
    engine: Arc<Engine>,
    handlers: Mutex<HashMap<String, Arc<dyn CommandHandler>>>,
    audit_log: Mutex<Vec<AuditEntry>>,
    max_audit_entries: usize,
}

impl CommandBus {
    /// Create a new command bus for the given engine.
    pub fn new(engine: Arc<Engine>) -> Self {
        Self {
            engine,
            handlers: Mutex::new(HashMap::new()),
            audit_log: Mutex::new(Vec::new()),
            max_audit_entries: 10000,
        }
    }

    /// Register a command handler.
    pub fn register_handler(&self, handler: Arc<dyn CommandHandler>) {
        let mut handlers = self.handlers.lock().unwrap();
        handlers.insert(handler.command_type().to_string(), handler);
    }

    /// Execute a command through the bus.
    pub async fn execute(
        &self,
        source: CommandSource,
        actor: &str,
        command_type: &str,
        payload: serde_json::Value,
    ) -> Result<CommandResult> {
        let command_id = CommandId::new();
        let timestamp = Utc::now().to_rfc3339();
        let start = Instant::now();

        let command = Command {
            id: command_id.clone(),
            source,
            actor: actor.to_string(),
            command_type: command_type.to_string(),
            payload: payload.clone(),
            timestamp: timestamp.clone(),
        };

        // Capture before state
        let before_state = {
            let handlers = self.handlers.lock().unwrap();
            if let Some(handler) = handlers.get(command_type) {
                handler.capture_before_state(&self.engine, &payload).await?
            } else {
                None
            }
        };

        // Execute the command
        let result = {
            let handlers = self.handlers.lock().unwrap();
            if let Some(handler) = handlers.get(command_type) {
                handler.execute(&self.engine, &payload, actor).await
            } else {
                bail!("unknown command type: {}", command_type);
            }
        };

        let duration_ms = start.elapsed().as_millis() as u64;

        let command_result = match result {
            Ok(mut r) => {
                r.command_id = command_id.clone();
                r.source = source;
                r.actor = actor.to_string();
                r.command_type = command_type.to_string();
                r.timestamp = timestamp.clone();
                r.duration_ms = duration_ms;
                r
            }
            Err(e) => CommandResult {
                command_id: command_id.clone(),
                source,
                actor: actor.to_string(),
                command_type: command_type.to_string(),
                target: None,
                success: false,
                message: e.to_string(),
                timestamp: timestamp.clone(),
                duration_ms,
            },
        };

        // Capture after state on success
        let after_state = if command_result.success {
            let handlers = self.handlers.lock().unwrap();
            if let Some(handler) = handlers.get(command_type) {
                handler.capture_after_state(&self.engine, &payload).await?
            } else {
                None
            }
        } else {
            None
        };

        // Record audit entry
        let audit_entry = AuditEntry {
            command: command.clone(),
            result: command_result.clone(),
            before_state,
            after_state,
        };

        {
            let mut audit_log = self.audit_log.lock().unwrap();
            audit_log.push(audit_entry);
            if audit_log.len() > self.max_audit_entries {
                let drain_count = audit_log.len() - self.max_audit_entries;
                audit_log.drain(0..drain_count);
            }
        }

        Ok(command_result)
    }

    /// Get the audit log (most recent first).
    pub fn audit_log(&self, limit: Option<usize>) -> Vec<AuditEntry> {
        let audit_log = self.audit_log.lock().unwrap();
        let limit = limit.unwrap_or(audit_log.len()).min(audit_log.len());
        audit_log.iter().rev().take(limit).cloned().collect()
    }

    /// Get audit entries for a specific actor.
    pub fn audit_log_for_actor(&self, actor: &str, limit: Option<usize>) -> Vec<AuditEntry> {
        let audit_log = self.audit_log.lock().unwrap();
        let limit = limit.unwrap_or(audit_log.len());
        audit_log
            .iter()
            .rev()
            .filter(|e| e.command.actor == actor)
            .take(limit)
            .cloned()
            .collect()
    }

    /// Get audit entries for a specific file/target.
    pub fn audit_log_for_target(&self, target: &str, limit: Option<usize>) -> Vec<AuditEntry> {
        let audit_log = self.audit_log.lock().unwrap();
        let limit = limit.unwrap_or(audit_log.len());
        audit_log
            .iter()
            .rev()
            .filter(|e| e.result.target.as_deref() == Some(target))
            .take(limit)
            .cloned()
            .collect()
    }

    /// List registered command types.
    pub fn command_types(&self) -> Vec<String> {
        let handlers = self.handlers.lock().unwrap();
        handlers.keys().cloned().collect()
    }
}

/// Built-in command handlers for core operations.
pub mod handlers {
    use super::*;
    use crate::{tagging, engine::Engine};
    use anyhow::Result;

    /// Handler for tag-folder command.
    pub struct TagFolderHandler;

    #[async_trait::async_trait]
    impl CommandHandler for TagFolderHandler {
        fn command_type(&self) -> &'static str {
            "tag_folder"
        }

        async fn execute(&self, engine: &Engine, payload: &serde_json::Value, actor: &str) -> Result<CommandResult> {
            // Extract parameters from payload
            let presets = payload.get("presets").and_then(|v| v.as_str()).unwrap_or("topic,project,stage");
            let description = payload.get("description").and_then(|v| v.as_str()).unwrap_or("");
            let endpoint = payload.get("endpoint").and_then(|v| v.as_str());
            let model = payload.get("model").and_then(|v| v.as_str());
            let recursive = payload.get("recursive").and_then(|v| v.as_bool()).unwrap_or(false);
            let incremental = payload.get("incremental").and_then(|v| v.as_bool()).unwrap_or(true);
            let respect_locks = payload.get("respect_locks").and_then(|v| v.as_bool()).unwrap_or(true);

            let options = tagging::TagFolderOptions {
                presets,
                description,
                endpoint,
                model,
                recursive,
                incremental,
                respect_locks,
            };

            // Use the existing tag_folder logic but with incremental support
            let count = tagging::tag_folder_incremental(
                engine,
                &options,
                incremental,
                respect_locks,
            ).await?;

            Ok(CommandResult {
                command_id: CommandId::new(),
                source: CommandSource::System, // Will be overridden by bus
                actor: actor.to_string(),
                command_type: "tag_folder".to_string(),
                target: None,
                success: true,
                message: format!("tagged {} file(s)", count),
                timestamp: Utc::now().to_rfc3339(),
                duration_ms: 0, // Will be overridden by bus
            })
        }
    }

    /// Handler for capture command.
    pub struct CaptureHandler;

    #[async_trait::async_trait]
    impl CommandHandler for CaptureHandler {
        fn command_type(&self) -> &'static str {
            "capture"
        }

        async fn execute(&self, engine: &Engine, payload: &serde_json::Value, actor: &str) -> Result<CommandResult> {
            let file = payload.get("file").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("missing file parameter"))?;
            let reason = payload.get("reason").and_then(|v| v.as_str()).unwrap_or("manual capture");

            let result = engine.capture(&std::path::PathBuf::from(file), actor, reason).await?;

            Ok(CommandResult {
                command_id: CommandId::new(),
                source: CommandSource::System,
                actor: actor.to_string(),
                command_type: "capture".to_string(),
                target: Some(file.to_string()),
                success: true,
                message: format!("captured: {}", result.status),
                timestamp: Utc::now().to_rfc3339(),
                duration_ms: 0,
            })
        }

        async fn capture_before_state(&self, engine: &Engine, payload: &serde_json::Value) -> Result<Option<serde_json::Value>> {
            let file = payload.get("file").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("missing file parameter"))?;
            if let Ok(record) = engine.file_by_path(file).await {
                return Ok(Some(serde_json::to_value(&record)?));
            }
            Ok(None)
        }

        async fn capture_after_state(&self, engine: &Engine, payload: &serde_json::Value) -> Result<Option<serde_json::Value>> {
            let file = payload.get("file").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("missing file parameter"))?;
            if let Ok(record) = engine.file_by_path(file).await {
                return Ok(Some(serde_json::to_value(&record)?));
            }
            Ok(None)
        }
    }

    /// Handler for restore command.
    pub struct RestoreHandler;

    #[async_trait::async_trait]
    impl CommandHandler for RestoreHandler {
        fn command_type(&self) -> &'static str {
            "restore"
        }

        async fn execute(&self, engine: &Engine, payload: &serde_json::Value, actor: &str) -> Result<CommandResult> {
            let version_id = payload.get("version_id").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("missing version_id parameter"))?;
            let approve = payload.get("approve").and_then(|v| v.as_bool()).unwrap_or(false);

            let result = engine.restore(version_id, approve, None).await?;

            Ok(CommandResult {
                command_id: CommandId::new(),
                source: CommandSource::System,
                actor: actor.to_string(),
                command_type: "restore".to_string(),
                target: Some(version_id.to_string()),
                success: true,
                message: format!("restored: {}", result.status),
                timestamp: Utc::now().to_rfc3339(),
                duration_ms: 0,
            })
        }
    }

    /// Register all built-in handlers.
    pub fn register_all(bus: &CommandBus) {
        bus.register_handler(Arc::new(TagFolderHandler));
        bus.register_handler(Arc::new(CaptureHandler));
        bus.register_handler(Arc::new(RestoreHandler));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    async fn test_engine() -> (TempDir, Arc<Engine>) {
        let tmp = TempDir::new().unwrap();
        let engine = Arc::new(Engine::init(tmp.path()).await.unwrap());
        (tmp, engine)
    }

    #[tokio::test]
    async fn test_command_bus_basic() {
        let (_tmp, engine) = test_engine().await;
        let bus = CommandBus::new(engine.clone());
        handlers::register_all(&bus);

        let result = bus.execute(
            CommandSource::Cli,
            "tester",
            "capture",
            serde_json::json!({"file": "test.txt", "reason": "test"}),
        ).await.unwrap();

        // Should fail because file doesn't exist, but command should be audited
        assert!(!result.success);
        assert_eq!(result.actor, "tester");
        assert_eq!(result.command_type, "capture");

        let audit = bus.audit_log(Some(10));
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].command.actor, "tester");
    }

    #[tokio::test]
    async fn test_command_bus_unknown_command() {
        let (_tmp, engine) = test_engine().await;
        let bus = CommandBus::new(engine.clone());
        handlers::register_all(&bus);

        let result = bus.execute(
            CommandSource::Cli,
            "tester",
            "unknown_command",
            serde_json::json!({}),
        ).await;

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("unknown command type"));
    }

    #[tokio::test]
    async fn test_audit_log_filtering() {
        let (_tmp, engine) = test_engine().await;
        let bus = CommandBus::new(engine.clone());
        handlers::register_all(&bus);

        bus.execute(CommandSource::Cli, "alice", "capture", serde_json::json!({"file": "a.txt"})).await;
        bus.execute(CommandSource::Gui, "bob", "capture", serde_json::json!({"file": "b.txt"})).await;
        bus.execute(CommandSource::Mcp, "alice", "capture", serde_json::json!({"file": "c.txt"})).await;

        let alice_log = bus.audit_log_for_actor("alice", None);
        assert_eq!(alice_log.len(), 2);

        let bob_log = bus.audit_log_for_actor("bob", None);
        assert_eq!(bob_log.len(), 1);
    }
}