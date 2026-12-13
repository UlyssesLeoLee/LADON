//! Unified operation audit framework.
//!
//! Every change from UI, CLI, Agent, or rules is recorded with:
//! - Timestamp (RFC3339)
//! - Actor identity and kind (human, agent, cli, rule, system)
//! - Source context (session, command, rule-id, etc.)
//! - Operation kind and payload
//! - File reference when applicable
//! - Cryptographic chain for tamper evidence

use crate::{crypto::digest, model::EventRecord};
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use turso::{params, Builder};
use uuid::Uuid;

/// Source of an operation, used for audit attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    /// Human user via GUI.
    Human,
    /// Automated agent (Hermes, etc.).
    Agent,
    /// Command-line interface.
    Cli,
    /// Policy rule engine.
    Rule,
    /// Internal system operation.
    System,
}

impl fmt::Display for ActorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ActorKind::Human => write!(f, "human"),
            ActorKind::Agent => write!(f, "agent"),
            ActorKind::Cli => write!(f, "cli"),
            ActorKind::Rule => write!(f, "rule"),
            ActorKind::System => write!(f, "system"),
        }
    }
}

/// Context attached to every audit event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditContext {
    /// Unique session identifier for this actor's session.
    pub session: String,
    /// Command or operation that triggered the event.
    pub command: Option<String>,
    /// Rule ID when triggered by policy engine.
    pub rule_id: Option<String>,
    /// Correlation ID for related operations.
    pub correlation_id: Option<String>,
    /// Additional key-value metadata.
    #[serde(default)]
    pub metadata: HashMap<String, serde_json::Value>,
}

impl Default for AuditContext {
    fn default() -> Self {
        Self {
            session: Uuid::new_v4().to_string(),
            command: None,
            rule_id: None,
            correlation_id: None,
            metadata: HashMap::new(),
        }
    }
}

/// Kind of audited operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    /// File version created.
    VersionCreated,
    /// File deleted (moved to recycle bin).
    FileDeleted,
    /// File restored from history.
    FileRestored,
    /// File moved/renamed.
    FileMoved,
    /// Archive operation.
    Archived,
    /// Policy rule changed.
    PolicyChanged,
    /// Annotation added.
    AnnotationCreated,
    /// Annotation updated.
    AnnotationUpdated,
    /// Annotation deleted.
    AnnotationDeleted,
    /// Task created.
    TaskCreated,
    /// Task state changed.
    TaskStateChanged,
    /// Task deleted.
    TaskDeleted,
    /// Governance event.
    GovernanceEvent,
    /// Note created (REQ-043).
    NoteCreated,
    /// Note updated (REQ-043).
    NoteUpdated,
    /// Note deleted (REQ-043).
    NoteDeleted,
    /// Plugin loaded (REQ-045).
    PluginLoaded,
    /// Plugin unloaded (REQ-045).
    PluginUnloaded,
    /// Plugin action (REQ-045).
    PluginAction,
    /// Settings changed.
    SettingsChanged,
    /// Schema migration applied.
    SchemaMigration,
    /// Custom operation.
    Custom,
}

impl fmt::Display for AuditKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuditKind::VersionCreated => write!(f, "version.created"),
            AuditKind::FileDeleted => write!(f, "file.deleted"),
            AuditKind::FileRestored => write!(f, "file.restored"),
            AuditKind::FileMoved => write!(f, "file.moved"),
            AuditKind::Archived => write!(f, "archived"),
            AuditKind::PolicyChanged => write!(f, "policy.changed"),
            AuditKind::AnnotationCreated => write!(f, "annotation.created"),
            AuditKind::AnnotationUpdated => write!(f, "annotation.updated"),
            AuditKind::AnnotationDeleted => write!(f, "annotation.deleted"),
            AuditKind::TaskCreated => write!(f, "task.created"),
            AuditKind::TaskStateChanged => write!(f, "task.state_changed"),
            AuditKind::TaskDeleted => write!(f, "task.deleted"),
            AuditKind::GovernanceEvent => write!(f, "governance.event"),
            AuditKind::NoteCreated => write!(f, "note.created"),
            AuditKind::NoteUpdated => write!(f, "note.updated"),
            AuditKind::NoteDeleted => write!(f, "note.deleted"),
            AuditKind::PluginLoaded => write!(f, "plugin.loaded"),
            AuditKind::PluginUnloaded => write!(f, "plugin.unloaded"),
            AuditKind::PluginAction => write!(f, "plugin.action"),
            AuditKind::SettingsChanged => write!(f, "settings.changed"),
            AuditKind::SchemaMigration => write!(f, "schema.migration"),
            AuditKind::Custom => write!(f, "custom"),
        }
    }
}

/// Complete audit event record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    /// Unique event ID.
    pub id: String,
    /// File ID this event relates to (empty for global events).
    pub file_id: String,
    /// Version ID when applicable.
    pub version_id: String,
    /// Kind of operation.
    pub kind: AuditKind,
    /// Human-readable reason.
    pub reason: String,
    /// JSON payload with operation-specific data.
    pub payload: serde_json::Value,
    /// Actor identity (user ID, agent slug, etc.).
    pub actor: String,
    /// Kind of actor.
    pub actor_kind: ActorKind,
    /// Context of the operation.
    pub context: AuditContext,
    /// RFC3339 timestamp.
    pub timestamp: String,
    /// Previous event's hash in the file's audit chain.
    pub prev_hash: String,
    /// This event's hash (includes prev_hash for chaining).
    pub hash: String,
}

impl AuditEvent {
    /// Creates a new audit event with proper chaining.
    pub fn new(
        file_id: &str,
        version_id: &str,
        kind: AuditKind,
        reason: &str,
        payload: serde_json::Value,
        actor: &str,
        actor_kind: ActorKind,
        context: AuditContext,
        prev_hash: &str,
    ) -> Self {
        let id = Uuid::new_v4().to_string();
        let timestamp = Utc::now().to_rfc3339();

        // Hash includes all fields except the hash itself.
        let hash_input = serde_json::json!({
            "id": &id,
            "file_id": file_id,
            "version_id": version_id,
            "kind": kind.to_string(),
            "reason": reason,
            "payload": &payload,
            "actor": actor,
            "actor_kind": actor_kind.to_string(),
            "context": &context,
            "timestamp": &timestamp,
            "prev_hash": prev_hash,
        });

        let hash = digest(serde_json::to_vec(&hash_input).unwrap_or_default().as_slice());

        Self {
            id,
            file_id: file_id.to_string(),
            version_id: version_id.to_string(),
            kind,
            reason: reason.to_string(),
            payload,
            actor: actor.to_string(),
            actor_kind,
            context,
            timestamp,
            prev_hash: prev_hash.to_string(),
            hash,
        }
    }

    /// Creates a global (non-file) audit event.
    pub fn global(
        kind: AuditKind,
        reason: &str,
        payload: serde_json::Value,
        actor: &str,
        actor_kind: ActorKind,
        context: AuditContext,
        prev_hash: &str,
    ) -> Self {
        Self::new("", "", kind, reason, payload, actor, actor_kind, context, prev_hash)
    }

    /// Verifies the event's hash integrity.
    pub fn verify(&self) -> bool {
        let hash_input = serde_json::json!({
            "id": &self.id,
            "file_id": &self.file_id,
            "version_id": &self.version_id,
            "kind": self.kind.to_string(),
            "reason": &self.reason,
            "payload": &self.payload,
            "actor": &self.actor,
            "actor_kind": self.actor_kind.to_string(),
            "context": &self.context,
            "timestamp": &self.timestamp,
            "prev_hash": &self.prev_hash,
        });
        let expected = digest(serde_json::to_vec(&hash_input).unwrap_or_default().as_slice());
        expected == self.hash
    }
}

/// Audit store for writing and querying audit events.
#[derive(Debug, Clone)]
pub struct AuditStore {
    path: std::path::PathBuf,
}

impl AuditStore {
    pub fn new(path: std::path::PathBuf) -> Self {
        Self { path }
    }

    async fn connect(&self) -> Result<turso::Connection> {
        let db = Builder::new_local(&self.path.to_string_lossy()).build().await?;
        let conn = db.connect()?;
        conn.execute("PRAGMA foreign_keys = ON", ()).await?;
        Ok(conn)
    }

    /// Initializes the audit schema.
    pub async fn init(&self) -> Result<()> {
        let conn = self.connect().await?;
        conn.execute(
            r#"
            CREATE TABLE IF NOT EXISTS audit_events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                id TEXT NOT NULL UNIQUE,
                file_id TEXT NOT NULL DEFAULT '',
                version_id TEXT NOT NULL DEFAULT '',
                kind TEXT NOT NULL,
                reason TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                actor TEXT NOT NULL,
                actor_kind TEXT NOT NULL,
                context_json TEXT NOT NULL,
                timestamp TEXT NOT NULL,
                prev_hash TEXT NOT NULL,
                hash TEXT NOT NULL
            )
            "#,
            (),
        )
        .await?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_audit_file ON audit_events(file_id, seq DESC)",
            (),
        )
        .await?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_audit_actor ON audit_events(actor, seq DESC)",
            (),
        )
        .await?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_audit_kind ON audit_events(kind, seq DESC)",
            (),
        )
        .await?;
        conn.execute(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_audit_prev ON audit_events(prev_hash)",
            (),
        )
        .await?;
        Ok(())
    }

    /// Appends an audit event. Returns the event with its computed hash.
    pub async fn append(&self, mut event: AuditEvent) -> Result<AuditEvent> {
        let mut conn = self.connect().await?;
        let tx = conn.transaction().await?;

        // Get the previous hash for this file's chain.
        let mut prev_row = tx
            .query(
                "SELECT hash FROM audit_events WHERE file_id = ?1 ORDER BY seq DESC LIMIT 1",
                [event.file_id.as_str()],
            )
            .await?;
        let prev_hash = if let Some(row) = prev_row.next().await? {
            row.get::<String>(0)?
        } else {
            String::new()
        };
        drop(prev_row);

        // Recompute hash with the actual prev_hash.
        event.prev_hash = prev_hash;
        let hash_input = serde_json::json!({
            "id": &event.id,
            "file_id": &event.file_id,
            "version_id": &event.version_id,
            "kind": event.kind.to_string(),
            "reason": &event.reason,
            "payload": &event.payload,
            "actor": &event.actor,
            "actor_kind": event.actor_kind.to_string(),
            "context": &event.context,
            "timestamp": &event.timestamp,
            "prev_hash": &event.prev_hash,
        });
        event.hash = digest(serde_json::to_vec(&hash_input).unwrap_or_default().as_slice());

        let context_json = serde_json::to_string(&event.context)?;
        let payload_json = serde_json::to_string(&event.payload)?;

        tx.execute(
            r#"
            INSERT INTO audit_events (
                id, file_id, version_id, kind, reason, payload_json,
                actor, actor_kind, context_json, timestamp, prev_hash, hash
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
            "#,
            params![
                event.id.as_str(),
                event.file_id.as_str(),
                event.version_id.as_str(),
                event.kind.to_string().as_str(),
                event.reason.as_str(),
                payload_json.as_str(),
                event.actor.as_str(),
                event.actor_kind.to_string().as_str(),
                context_json.as_str(),
                event.timestamp.as_str(),
                event.prev_hash.as_str(),
                event.hash.as_str(),
            ],
        )
        .await?;

        tx.commit().await?;
        Ok(event)
    }

    /// Queries audit events for a file.
    pub async fn query_file(&self, file_id: &str, limit: usize, offset: usize) -> Result<Vec<AuditEvent>> {
        let conn = self.connect().await?;
        let mut rows = conn
            .query(
                "SELECT id, file_id, version_id, kind, reason, payload_json, actor, actor_kind, context_json, timestamp, prev_hash, hash FROM audit_events WHERE file_id = ?1 ORDER BY seq DESC LIMIT ?2 OFFSET ?3",
                params![file_id, limit as i64, offset as i64],
            )
            .await?;

        let mut events = Vec::new();
        while let Some(row) = rows.next().await? {
            events.push(parse_audit_event(&row)?);
        }
        Ok(events)
    }

    /// Queries audit events by actor.
    pub async fn query_actor(&self, actor: &str, limit: usize, offset: usize) -> Result<Vec<AuditEvent>> {
        let conn = self.connect().await?;
        let mut rows = conn
            .query(
                "SELECT id, file_id, version_id, kind, reason, payload_json, actor, actor_kind, context_json, timestamp, prev_hash, hash FROM audit_events WHERE actor = ?1 ORDER BY seq DESC LIMIT ?2 OFFSET ?3",
                params![actor, limit as i64, offset as i64],
            )
            .await?;

        let mut events = Vec::new();
        while let Some(row) = rows.next().await? {
            events.push(parse_audit_event(&row)?);
        }
        Ok(events)
    }

    /// Queries audit events by kind.
    pub async fn query_kind(&self, kind: AuditKind, limit: usize, offset: usize) -> Result<Vec<AuditEvent>> {
        let conn = self.connect().await?;
        let mut rows = conn
            .query(
                "SELECT id, file_id, version_id, kind, reason, payload_json, actor, actor_kind, context_json, timestamp, prev_hash, hash FROM audit_events WHERE kind = ?1 ORDER BY seq DESC LIMIT ?2 OFFSET ?3",
                params![kind.to_string(), limit as i64, offset as i64],
            )
            .await?;

        let mut events = Vec::new();
        while let Some(row) = rows.next().await? {
            events.push(parse_audit_event(&row)?);
        }
        Ok(events)
    }

    /// Verifies the integrity of a file's audit chain.
    pub async fn verify_chain(&self, file_id: &str) -> Result<bool> {
        let conn = self.connect().await?;
        let mut rows = conn
            .query(
                "SELECT id, file_id, version_id, kind, reason, payload_json, actor, actor_kind, context_json, timestamp, prev_hash, hash FROM audit_events WHERE file_id = ?1 ORDER BY seq ASC",
                [file_id],
            )
            .await?;

        let mut prev_hash = String::new();
        while let Some(row) = rows.next().await? {
            let event = parse_audit_event(&row)?;
            if event.prev_hash != prev_hash {
                return Ok(false);
            }
            if !event.verify() {
                return Ok(false);
            }
            prev_hash = event.hash;
        }
        Ok(true)
    }

    /// Verifies all audit chains.
    pub async fn verify_all_chains(&self) -> Result<Vec<(String, bool)>> {
        let conn = self.connect().await?;
        let mut rows = conn
            .query("SELECT DISTINCT file_id FROM audit_events WHERE file_id != ''", ())
            .await?;

        let mut results = Vec::new();
        while let Some(row) = rows.next().await? {
            let file_id: String = row.get(0)?;
            let valid = self.verify_chain(&file_id).await?;
            results.push((file_id, valid));
        }
        Ok(results)
    }
}

fn parse_audit_event(row: &turso::Row) -> Result<AuditEvent> {
    let kind_str: String = row.get(3)?;
    let kind = match kind_str.as_str() {
        "version.created" => AuditKind::VersionCreated,
        "file.deleted" => AuditKind::FileDeleted,
        "file.restored" => AuditKind::FileRestored,
        "file.moved" => AuditKind::FileMoved,
        "archived" => AuditKind::Archived,
        "policy.changed" => AuditKind::PolicyChanged,
        "annotation.created" => AuditKind::AnnotationCreated,
        "annotation.updated" => AuditKind::AnnotationUpdated,
        "annotation.deleted" => AuditKind::AnnotationDeleted,
        "task.created" => AuditKind::TaskCreated,
        "task.state_changed" => AuditKind::TaskStateChanged,
        "task.deleted" => AuditKind::TaskDeleted,
        "governance.event" => AuditKind::GovernanceEvent,
        "note.created" => AuditKind::NoteCreated,
        "note.updated" => AuditKind::NoteUpdated,
        "note.deleted" => AuditKind::NoteDeleted,
        "plugin.loaded" => AuditKind::PluginLoaded,
        "plugin.unloaded" => AuditKind::PluginUnloaded,
        "plugin.action" => AuditKind::PluginAction,
        "settings.changed" => AuditKind::SettingsChanged,
        "schema.migration" => AuditKind::SchemaMigration,
        _ => AuditKind::Custom,
    };

    let actor_kind_str: String = row.get(7)?;
    let actor_kind = match actor_kind_str.as_str() {
        "human" => ActorKind::Human,
        "agent" => ActorKind::Agent,
        "cli" => ActorKind::Cli,
        "rule" => ActorKind::Rule,
        "system" => ActorKind::System,
        _ => ActorKind::System,
    };

    let context_json: String = row.get(8)?;
    let context: AuditContext = serde_json::from_str(&context_json).unwrap_or_default();

    let payload_json: String = row.get(5)?;
    let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap_or(serde_json::Value::Null);

    Ok(AuditEvent {
        id: row.get(0)?,
        file_id: row.get(1)?,
        version_id: row.get(2)?,
        kind,
        reason: row.get(4)?,
        payload,
        actor: row.get(6)?,
        actor_kind,
        context,
        timestamp: row.get(9)?,
        prev_hash: row.get(10)?,
        hash: row.get(11)?,
    })
}

/// Convenience function to create a human actor context.
pub fn human_context(session: Option<String>) -> AuditContext {
    AuditContext {
        session: session.unwrap_or_else(|| Uuid::new_v4().to_string()),
        command: None,
        rule_id: None,
        correlation_id: None,
        metadata: HashMap::new(),
    }
}

/// Convenience function to create an agent actor context.
pub fn agent_context(session: Option<String>, agent_slug: &str) -> AuditContext {
    let mut ctx = AuditContext {
        session: session.unwrap_or_else(|| Uuid::new_v4().to_string()),
        command: None,
        rule_id: None,
        correlation_id: None,
        metadata: HashMap::new(),
    };
    ctx.metadata.insert("agent_slug".into(), serde_json::json!(agent_slug));
    ctx
}

/// Convenience function to create a CLI actor context.
pub fn cli_context(session: Option<String>, command: &str) -> AuditContext {
    AuditContext {
        session: session.unwrap_or_else(|| Uuid::new_v4().to_string()),
        command: Some(command.to_string()),
        rule_id: None,
        correlation_id: None,
        metadata: HashMap::new(),
    }
}

/// Convenience function to create a rule actor context.
pub fn rule_context(session: Option<String>, rule_id: &str) -> AuditContext {
    AuditContext {
        session: session.unwrap_or_else(|| Uuid::new_v4().to_string()),
        command: None,
        rule_id: Some(rule_id.to_string()),
        correlation_id: None,
        metadata: HashMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn store_in(dir: &TempDir) -> AuditStore {
        AuditStore::new(dir.path().join("audit.turso"))
    }

    #[tokio::test]
    async fn ut_audit_01_init_and_append() {
        let tmp = TempDir::new().unwrap();
        let store = store_in(&tmp);
        store.init().await.unwrap();

        let ctx = human_context(None);
        let event = AuditEvent::new(
            "file-123",
            "version-456",
            AuditKind::VersionCreated,
            "initial capture",
            serde_json::json!({}),
            "alice",
            ActorKind::Human,
            ctx,
            "",
        );

        let appended = store.append(event).await.unwrap();
        assert!(!appended.hash.is_empty());
        assert_eq!(appended.prev_hash, "");
    }

    #[tokio::test]
    async fn ut_audit_02_chain_verification() {
        let tmp = TempDir::new().unwrap();
        let store = store_in(&tmp);
        store.init().await.unwrap();

        let ctx = human_context(Some("session-1".into()));

        // First event
        let e1 = AuditEvent::new(
            "file-1",
            "v1",
            AuditKind::VersionCreated,
            "first",
            serde_json::json!({}),
            "alice",
            ActorKind::Human,
            ctx.clone(),
            "",
        );
        store.append(e1).await.unwrap();

        // Second event
        let e2 = AuditEvent::new(
            "file-1",
            "v2",
            AuditKind::VersionCreated,
            "second",
            serde_json::json!({}),
            "alice",
            ActorKind::Human,
            ctx.clone(),
            "", // Will be replaced by store
        );
        store.append(e2).await.unwrap();

        // Third event
        let e3 = AuditEvent::new(
            "file-1",
            "v3",
            AuditKind::FileDeleted,
            "deleted",
            serde_json::json!({}),
            "alice",
            ActorKind::Human,
            ctx,
            "",
        );
        store.append(e3).await.unwrap();

        let valid = store.verify_chain("file-1").await.unwrap();
        assert!(valid);
    }

    #[tokio::test]
    async fn ut_audit_03_global_events() {
        let tmp = TempDir::new().unwrap();
        let store = store_in(&tmp);
        store.init().await.unwrap();

        let ctx = cli_context(None, "ladon init");
        let event = AuditEvent::global(
            AuditKind::SchemaMigration,
            "applied migration 004",
            serde_json::json!({"version": 4}),
            "ladon",
            ActorKind::System,
            ctx,
            "",
        );
        store.append(event).await.unwrap();

        let events = store.query_kind(AuditKind::SchemaMigration, 10, 0).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, AuditKind::SchemaMigration);
        assert_eq!(events[0].file_id, "");
    }

    #[tokio::test]
    async fn ut_audit_04_actor_kind_display() {
        assert_eq!(ActorKind::Human.to_string(), "human");
        assert_eq!(ActorKind::Agent.to_string(), "agent");
        assert_eq!(ActorKind::Cli.to_string(), "cli");
        assert_eq!(ActorKind::Rule.to_string(), "rule");
        assert_eq!(ActorKind::System.to_string(), "system");
    }

    #[tokio::test]
    async fn ut_audit_05_kind_display() {
        assert_eq!(AuditKind::VersionCreated.to_string(), "version.created");
        assert_eq!(AuditKind::NoteCreated.to_string(), "note.created");
        assert_eq!(AuditKind::PluginLoaded.to_string(), "plugin.loaded");
    }

    #[tokio::test]
    async fn ut_audit_06_verify_hash() {
        let ctx = human_context(None);
        let event = AuditEvent::new(
            "file-1",
            "v1",
            AuditKind::VersionCreated,
            "test",
            serde_json::json!({}),
            "alice",
            ActorKind::Human,
            ctx,
            "prev-hash",
        );
        assert!(event.verify());

        // Tamper with the event
        let mut tampered = event.clone();
        tampered.reason = "tampered".to_string();
        assert!(!tampered.verify());
    }

    #[tokio::test]
    async fn ut_audit_07_context_helpers() {
        let h = human_context(Some("sess-1".into()));
        assert_eq!(h.session, "sess-1");
        assert!(h.command.is_none());

        let a = agent_context(Some("sess-2".into()), "hermes-abc");
        assert_eq!(a.session, "sess-2");
        assert_eq!(a.metadata.get("agent_slug"), Some(&serde_json::json!("hermes-abc")));

        let c = cli_context(Some("sess-3".into()), "ladon capture");
        assert_eq!(c.session, "sess-3");
        assert_eq!(c.command, Some("ladon capture".into()));

        let r = rule_context(Some("sess-4".into()), "rule-123");
        assert_eq!(r.session, "sess-4");
        assert_eq!(r.rule_id, Some("rule-123".into()));
    }
}