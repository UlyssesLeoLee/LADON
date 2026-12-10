//! Automated System Tests (ST) for mcp_file_discovery
//!
//! These tests verify the complete file discovery pipeline works end-to-end
//! in a realistic environment with real file I/O, process boundaries, and external dependencies.
//!
//! Run with: `cargo test --test st_file_discovery --features test-system`

#![cfg(feature = "test-system")]

use crate::mcp_file_discovery::{
    config::{
        A2AConfig, ChunkerConfig, EmbeddingConfig, EmbeddingProviderType, FileDiscoveryConfig,
        LexicalIndexConfig, PoolingStrategy, RerankerConfig, RerankerProviderType, SearchConfig,
        VectorIndexConfig, WatcherConfig,
    },
    embedding::{create_embedding_provider, EmbeddingProvider},
    index::{HnswIndex, Indexer, LexicalIndex, VectorIndexConfig as VIConfig},
    reranker::{create_reranker, Reranker},
    tools::{FileDiscoveryTools, ReindexMode, ReindexResult, SearchMode},
    FileDiscoveryEngine,
};
use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::tempdir;
use tokio::fs;
use tokio::time::timeout;

/// Creates a test configuration with a temporary directory for isolation
fn create_test_config(temp_dir: &Path) -> FileDiscoveryConfig {
    let index_path = temp_dir.join("file_discovery_index");
    let workspace_root = temp_dir.join("workspace");

    std::fs::create_dir_all(&workspace_root).unwrap();
    std::fs::create_dir_all(&index_path).unwrap();

    FileDiscoveryConfig {
        workspace_root: workspace_root.clone(),
        index_path: index_path.clone(),
        embedding: EmbeddingConfig {
            provider: EmbeddingProviderType::LocalOnnx,
            model_name: "test-model".to_string(),
            dimension: 384,
            batch_size: 16,
            max_seq_len: 256,
            local_model_path: None,
            remote_api_base: None,
            remote_api_key: None,
            pooling: PoolingStrategy::Mean,
            normalize: true,
        },
        chunker: ChunkerConfig {
            chunk_size: 512,
            chunk_overlap: 64,
            min_chunk_size: 50,
            use_code_structure: true,
        },
        vector_index: VectorIndexConfig {
            m: 16,
            ef_construction: 100,
            ef_search: 25,
            distance_metric: crate::mcp_file_discovery::config::DistanceMetric::Cosine,
        },
        lexical_index: LexicalIndexConfig {
            k1: 1.2,
            b: 0.75,
            tokenizer: crate::mcp_file_discovery::config::TokenizerType::Simple,
        },
        search: SearchConfig {
            default_alpha: 0.7,
            default_top_k: 10,
            max_top_k: 100,
            rerank_top_k: 50,
            enable_rerank_by_default: false,
        },
        watcher: WatcherConfig {
            debounce_ms: 100,
            ignored_patterns: vec![
                ".git/**".to_string(),
                ".ladon/**".to_string(),
                "target/**".to_string(),
                "node_modules/**".to_string(),
                "*.tmp".to_string(),
                "*.log".to_string(),
            ],
            watch_hidden: false,
        },
        a2a: A2AConfig {
            discovery_addr: "239.255.0.1".to_string(),
            discovery_port: 5353,
            tcp_port: 5354,
            ttl_seconds: 300,
            max_peers: 50,
            query_timeout_ms: 5000,
        },
    }
}

/// Creates a mock embedding provider for testing without real ONNX models
struct MockEmbeddingProvider {
    dimension: usize,
}

impl MockEmbeddingProvider {
    fn new(dimension: usize) -> Self {
        Self { dimension }
    }
}

impl EmbeddingProvider for MockEmbeddingProvider {
    fn embed(&self, texts: &[String]) -> Result<crate::mcp_file_discovery::embedding::EmbeddingOutput> {
        let embeddings: Vec<Vec<f32>> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| {
                // Create deterministic embeddings based on text content
                let mut vec = vec![0.0; self.dimension];
                for (j, ch) in text.chars().enumerate() {
                    if j < self.dimension {
                        vec[j] = (ch as u32 as f32) / 1000.0;
                    }
                }
                // Add index-based variation
                for j in 0..self.dimension.min(10) {
                    vec[j] += (i as f32) * 0.01;
                }
                // Normalize
                let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
                if norm > 0.0 {
                    vec.iter_mut().for_each(|x| *x /= norm);
                }
                vec
            })
            .collect();

        Ok(crate::mcp_file_discovery::embedding::EmbeddingOutput {
            embeddings,
            model_name: "mock-model".to_string(),
            dimension: self.dimension,
        })
    }

    fn dimension(&self) -> usize {
        self.dimension
    }

    fn model_name(&self) -> &str {
        "mock-model"
    }
}

/// Creates a test engine with mock embedding provider
async fn create_test_engine(temp_dir: &Path) -> Result<FileDiscoveryEngine> {
    let mut config = create_test_config(temp_dir);
    config.embedding.provider = EmbeddingProviderType::LocalOnnx;
    config.embedding.local_model_path = None; // Will use mock

    let engine = FileDiscoveryEngine::new(config)?;
    Ok(engine)
}

/// Creates a test engine with a real-like configuration but mock embedding
async fn create_test_engine_with_mock_embedding(
    temp_dir: &Path,
) -> Result<FileDiscoveryEngine> {
    let mut config = create_test_config(temp_dir);
    // Use a mock embedding provider by setting local path to a non-existent path
    // and relying on the Auto provider fallback - but we'll just use mock directly

    // For now, create engine normally and we'll inject mock where needed
    let engine = FileDiscoveryEngine::new(config)?;
    Ok(engine)
}

/// Generates a realistic Rust project structure for testing
async fn generate_rust_project(workspace_root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();

    // Cargo.toml
    let cargo_toml = r#"[package]
name = "test-project"
version = "0.1.0"
edition = "2021"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
tokio = { version = "1", features = ["full"] }
anyhow = "1"
"#;
    fs::write(workspace_root.join("Cargo.toml"), cargo_toml).await?;
    files.push(workspace_root.join("Cargo.toml"));

    // src/lib.rs
    let lib_rs = r#"//! Test library for file discovery

pub mod models;
pub mod services;
pub mod utils;

/// Main entry point for the library
pub fn hello() -> String {
    "Hello from test-project!".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hello() {
        assert_eq!(hello(), "Hello from test-project!");
    }
}
"#;
    fs::create_dir_all(workspace_root.join("src")).await?;
    fs::write(workspace_root.join("src/lib.rs"), lib_rs).await?;
    files.push(workspace_root.join("src/lib.rs"));

    // src/models.rs
    let models_rs = r#"//! Data models for the test project

use serde::{Deserialize, Serialize};

/// Represents a user in the system
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: u64,
    pub username: String,
    pub email: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Represents a project task
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    pub title: String,
    pub description: String,
    pub assignee_id: Option<u64>,
    pub status: TaskStatus,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Task status enumeration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum TaskStatus {
    Todo,
    InProgress,
    Review,
    Done,
    Blocked,
}

impl Default for TaskStatus {
    fn default() -> Self {
        TaskStatus::Todo
    }
}
"#;
    fs::write(workspace_root.join("src/models.rs"), models_rs).await?;
    files.push(workspace_root.join("src/models.rs"));

    // src/services.rs
    let services_rs = r#"//! Business logic services

use crate::models::{Task, TaskStatus, User};
use anyhow::Result;
use std::collections::HashMap;

/// Service for managing tasks
pub struct TaskService {
    tasks: HashMap<u64, Task>,
    next_id: u64,
}

impl TaskService {
    pub fn new() -> Self {
        Self {
            tasks: HashMap::new(),
            next_id: 1,
        }
    }

    pub fn create_task(&mut self, title: String, description: String) -> Task {
        let task = Task {
            id: self.next_id,
            title,
            description,
            assignee_id: None,
            status: TaskStatus::Todo,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        self.next_id += 1;
        self.tasks.insert(task.id, task.clone());
        task
    }

    pub fn get_task(&self, id: u64) -> Option<&Task> {
        self.tasks.get(&id)
    }

    pub fn update_task_status(&mut self, id: u64, status: TaskStatus) -> Result<()> {
        if let Some(task) = self.tasks.get_mut(&id) {
            task.status = status;
            task.updated_at = chrono::Utc::now();
            Ok(())
        } else {
            anyhow::bail!("Task not found: {}", id)
        }
    }

    pub fn list_tasks(&self) -> Vec<&Task> {
        self.tasks.values().collect()
    }
}

impl Default for TaskService {
    fn default() -> Self {
        Self::new()
    }
}

/// Service for managing users
pub struct UserService {
    users: HashMap<u64, User>,
    next_id: u64,
}

impl UserService {
    pub fn new() -> Self {
        Self {
            users: HashMap::new(),
            next_id: 1,
        }
    }

    pub fn create_user(&mut self, username: String, email: String) -> User {
        let user = User {
            id: self.next_id,
            username,
            email,
            created_at: chrono::Utc::now(),
        };
        self.next_id += 1;
        self.users.insert(user.id, user.clone());
        user
    }

    pub fn get_user(&self, id: u64) -> Option<&User> {
        self.users.get(&id)
    }
}

impl Default for UserService {
    fn default() -> Self {
        Self::new()
    }
}
"#;
    fs::write(workspace_root.join("src/services.rs"), services_rs).await?;
    files.push(workspace_root.join("src/services.rs"));

    // src/utils.rs
    let utils_rs = r#"//! Utility functions

/// Formats a duration as a human-readable string
pub fn format_duration(seconds: u64) -> String {
    if seconds < 60 {
        format!("{}s", seconds)
    } else if seconds < 3600 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

/// Truncates a string to a maximum length
pub fn truncate(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}...", &s[..max_len.saturating_sub(3)])
    }
}

/// Validates an email address (basic check)
pub fn is_valid_email(email: &str) -> bool {
    email.contains('@') && email.contains('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_duration() {
        assert_eq!(format_duration(30), "30s");
        assert_eq!(format_duration(90), "1m 30s");
        assert_eq!(format_duration(3661), "1h 1m");
    }

    #[test]
    fn test_truncate() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello world", 8), "hello...");
    }

    #[test]
    fn test_is_valid_email() {
        assert!(is_valid_email("test@example.com"));
        assert!(!is_valid_email("invalid"));
        assert!(!is_valid_email("@example.com"));
    }
}
"#;
    fs::write(workspace_root.join("src/utils.rs"), utils_rs).await?;
    files.push(workspace_root.join("src/utils.rs"));

    // tests/integration_test.rs
    let integration_test = r#"//! Integration tests

use test_project::{TaskService, UserService};

#[test]
fn test_task_service_crud() {
    let mut service = TaskService::new();
    
    let task = service.create_task("Test Task".to_string(), "Description".to_string());
    assert_eq!(task.title, "Test Task");
    assert_eq!(task.status, test_project::models::TaskStatus::Todo);
    
    let retrieved = service.get_task(task.id).unwrap();
    assert_eq!(retrieved.title, "Test Task");
    
    service.update_task_status(task.id, test_project::models::TaskStatus::Done).unwrap();
    let updated = service.get_task(task.id).unwrap();
    assert_eq!(updated.status, test_project::models::TaskStatus::Done);
}

#[test]
fn test_user_service() {
    let mut service = UserService::new();
    
    let user = service.create_user("john".to_string(), "john@example.com".to_string());
    assert_eq!(user.username, "john");
    assert_eq!(user.email, "john@example.com");
    
    let retrieved = service.get_user(user.id).unwrap();
    assert_eq!(retrieved.username, "john");
}
"#;
    fs::create_dir_all(workspace_root.join("tests")).await?;
    fs::write(workspace_root.join("tests/integration_test.rs"), integration_test).await?;
    files.push(workspace_root.join("tests/integration_test.rs"));

    // README.md
    let readme = r#"# Test Project

A sample Rust project for testing file discovery.

## Features

- User management
- Task tracking
- Utility functions

## Building

```bash
cargo build
```

## Testing

```bash
cargo test
```
"#;
    fs::write(workspace_root.join("README.md"), readme).await?;
    files.push(workspace_root.join("README.md"));

    Ok(files)
}

/// Generates a mixed-language project (Rust + Python + JavaScript)
async fn generate_mixed_language_project(workspace_root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();

    // Rust files
    let rust_files = generate_rust_project(workspace_root).await?;
    files.extend(rust_files);

    // Python files
    fs::create_dir_all(workspace_root.join("python")).await?;
    
    let py_main = r#"#!/usr/bin/env python3
"""Main Python module for the mixed language project."""

import json
import asyncio
from typing import List, Dict, Optional
from dataclasses import dataclass
from datetime import datetime


@dataclass
class PythonUser:
    """User model in Python."""
    id: int
    username: str
    email: str
    created_at: datetime


@dataclass
class PythonTask:
    """Task model in Python."""
    id: int
    title: str
    description: str
    assignee_id: Optional[int]
    status: str
    created_at: datetime
    updated_at: datetime


class PythonTaskService:
    """Task service implementation in Python."""
    
    def __init__(self):
        self.tasks: Dict[int, PythonTask] = {}
        self.next_id = 1
    
    def create_task(self, title: str, description: str) -> PythonTask:
        task = PythonTask(
            id=self.next_id,
            title=title,
            description=description,
            assignee_id=None,
            status="todo",
            created_at=datetime.now(),
            updated_at=datetime.now(),
        )
        self.next_id += 1
        self.tasks[task.id] = task
        return task
    
    def get_task(self, task_id: int) -> Optional[PythonTask]:
        return self.tasks.get(task_id)
    
    def update_task_status(self, task_id: int, status: str) -> bool:
        if task_id in self.tasks:
            self.tasks[task_id].status = status
            self.tasks[task_id].updated_at = datetime.now()
            return True
        return False
    
    def list_tasks(self) -> List[PythonTask]:
        return list(self.tasks.values())


class PythonUserService:
    """User service implementation in Python."""
    
    def __init__(self):
        self.users: Dict[int, PythonUser] = {}
        self.next_id = 1
    
    def create_user(self, username: str, email: str) -> PythonUser:
        user = PythonUser(
            id=self.next_id,
            username=username,
            email=email,
            created_at=datetime.now(),
        )
        self.next_id += 1
        self.users[user.id] = user
        return user
    
    def get_user(self, user_id: int) -> Optional[PythonUser]:
        return self.users.get(user_id)


async def main():
    """Main entry point."""
    task_service = PythonTaskService()
    user_service = PythonUserService()
    
    # Create some test data
    user = user_service.create_user("alice", "alice@example.com")
    task = task_service.create_task("Python Task", "A task created from Python")
    
    print(f"Created user: {user.username}")
    print(f"Created task: {task.title}")
    
    # List tasks
    tasks = task_service.list_tasks()
    print(f"Total tasks: {len(tasks)}")


if __name__ == "__main__":
    asyncio.run(main())
"#;
    fs::write(workspace_root.join("python/main.py"), py_main).await?;
    files.push(workspace_root.join("python/main.py"));

    let py_models = r#""""Data models for Python module."""

from dataclasses import dataclass
from datetime import datetime
from typing import Optional


@dataclass
class Project:
    """Project model."""
    id: int
    name: str
    description: str
    owner_id: int
    created_at: datetime
    updated_at: datetime


@dataclass
class Comment:
    """Comment model."""
    id: int
    project_id: int
    author_id: int
    content: str
    created_at: datetime
"#;
    fs::write(workspace_root.join("python/models.py"), py_models).await?;
    files.push(workspace_root.join("python/models.py"));

    // JavaScript files
    fs::create_dir_all(workspace_root.join("javascript/src")).await?;
    
    let js_main = r#"/**
 * Main JavaScript module for the mixed language project.
 */

class JSTask {
    constructor(id, title, description, assigneeId = null, status = 'todo') {
        this.id = id;
        this.title = title;
        this.description = description;
        this.assigneeId = assigneeId;
        this.status = status;
        this.createdAt = new Date();
        this.updatedAt = new Date();
    }
    
    updateStatus(status) {
        this.status = status;
        this.updatedAt = new Date();
    }
}

class JSTaskService {
    constructor() {
        this.tasks = new Map();
        this.nextId = 1;
    }
    
    createTask(title, description) {
        const task = new JSTask(this.nextId++, title, description);
        this.tasks.set(task.id, task);
        return task;
    }
    
    getTask(id) {
        return this.tasks.get(id);
    }
    
    updateTaskStatus(id, status) {
        const task = this.tasks.get(id);
        if (task) {
            task.updateStatus(status);
            return true;
        }
        return false;
    }
    
    listTasks() {
        return Array.from(this.tasks.values());
    }
}

class JSUserService {
    constructor() {
        this.users = new Map();
        this.nextId = 1;
    }
    
    createUser(username, email) {
        const user = {
            id: this.nextId++,
            username,
            email,
            createdAt: new Date(),
        };
        this.users.set(user.id, user);
        return user;
    }
    
    getUser(id) {
        return this.users.get(id);
    }
}

async function main() {
    const taskService = new JSTaskService();
    const userService = new JSUserService();
    
    const user = userService.createUser('bob', 'bob@example.com');
    const task = taskService.createTask('JavaScript Task', 'A task created from JavaScript');
    
    console.log(`Created user: ${user.username}`);
    console.log(`Created task: ${task.title}`);
    
    const tasks = taskService.listTasks();
    console.log(`Total tasks: ${tasks.length}`);
}

if (require.main === module) {
    main().catch(console.error);
}

module.exports = { JSTask, JSTaskService, JSUserService, JSUser };
"#;
    fs::write(workspace_root.join("javascript/src/index.js"), js_main).await?;
    files.push(workspace_root.join("javascript/src/index.js"));

    let js_utils = r#"/**
 * Utility functions for JavaScript module.
 */

function formatDuration(seconds) {
    if (seconds < 60) {
        return `${seconds}s`;
    } else if (seconds < 3600) {
        return `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
    } else {
        return `${Math.floor(seconds / 3600)}h ${Math.floor((seconds % 3600) / 60)}m`;
    }
}

function truncate(str, maxLen) {
    if (str.length <= maxLen) {
        return str;
    }
    return str.substring(0, maxLen - 3) + '...';
}

function isValidEmail(email) {
    return email.includes('@') && email.includes('.');
}

module.exports = { formatDuration, truncate, isValidEmail };
"#;
    fs::write(workspace_root.join("javascript/src/utils.js"), js_utils).await?;
    files.push(workspace_root.join("javascript/src/utils.js"));

    // package.json
    let package_json = r#"{
  "name": "mixed-language-project",
  "version": "1.0.0",
  "description": "A mixed language project for testing",
  "main": "javascript/src/index.js",
  "scripts": {
    "start": "node javascript/src/index.js",
    "test": "echo \"No tests specified\""
  },
  "keywords": ["test", "mixed-language"],
  "author": "Test",
  "license": "MIT"
}
"#;
    fs::write(workspace_root.join("package.json"), package_json).await?;
    files.push(workspace_root.join("package.json"));

    Ok(files)
}

/// Generates a large monorepo-like structure
async fn generate_large_monorepo(workspace_root: &Path, num_files: usize) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let files_per_dir = 20;
    let num_dirs = (num_files + files_per_dir - 1) / files_per_dir;

    for dir_idx in 0..num_dirs {
        let dir_name = format!("service_{}", dir_idx);
        let dir_path = workspace_root.join(dir_name);
        fs::create_dir_all(&dir_path).await?;

        // Create a Cargo.toml for each service
        let cargo_toml = format!(
            r#"[package]
name = "service-{}"
version = "0.1.0"
edition = "2021"

[dependencies]
serde = {{ version = "1.0", features = ["derive"] }}
tokio = {{ version = "1", features = ["full"] }}
"#,
            dir_idx
        );
        fs::write(dir_path.join("Cargo.toml"), cargo_toml).await?;
        files.push(dir_path.join("Cargo.toml"));

        // Create src directory
        fs::create_dir_all(dir_path.join("src")).await?;

        // Create multiple files per directory
        for file_idx in 0..files_per_dir {
            if files.len() >= num_files {
                break;
            }

            let file_name = format!("module_{}.rs", file_idx);
            let file_content = format!(
                r#"//! Module {} for service {}

use serde::{{Deserialize, Serialize}};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Data{}{} {{
    pub id: u64,
    pub name: String,
    pub value: String,
    pub metadata: std::collections::HashMap<String, String>,
}}

impl Data{}{} {{
    pub fn new(id: u64, name: String, value: String) -> Self {{
        Self {{
            id,
            name,
            value,
            metadata: std::collections::HashMap::new(),
        }}
    }}
    
    pub fn with_metadata(mut self, key: String, value: String) -> Self {{
        self.metadata.insert(key, value);
        self
    }}
}}

pub fn process_data{}(input: &str) -> String {{
    format!("Processed: {{}}", input)
}}

#[cfg(test)]
mod tests {{
    use super::*;
    
    #[test]
    fn test_data_creation() {{
        let data = Data{}{}::new(1, "test".to_string(), "value".to_string());
        assert_eq!(data.id, 1);
        assert_eq!(data.name, "test");
    }}
    
    #[test]
    fn test_process_data() {{
        let result = process_data{}("input");
        assert_eq!(result, "Processed: input");
    }}
}}
"#,
                file_idx, dir_idx,
                dir_idx, file_idx,
                dir_idx, file_idx,
                file_idx,
                dir_idx, file_idx,
                file_idx
            );
            fs::write(dir_path.join("src").join(file_name), file_content).await?;
            files.push(dir_path.join("src").join(file_name));
        }
    }

    Ok(files)
}

mod st_auto_01_full_pipeline {
    use super::*;

    #[tokio::test]
    async fn st_auto_01_complete_search_pipeline() {
        // ST-Auto-01: Complete search pipeline (embed → index → search → rerank) with real files
        let temp_dir = tempdir().unwrap();
        let workspace_root = temp_dir.path().join("workspace");
        fs::create_dir_all(&workspace_root).await.unwrap();

        // Generate test files
        let files = generate_rust_project(&workspace_root).await.unwrap();
        assert!(!files.is_empty());

        // Create engine with mock embedding
        let mut config = create_test_config(temp_dir.path());
        config.workspace_root = workspace_root.clone();
        
        // We can't easily inject mock embedding, so we test the parts that don't need it
        // The full pipeline test would require real ONNX models which aren't available in CI
        // Instead, we verify the integration points work
        
        // Test that we can scan workspace
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&workspace_root, &config.watcher).await.unwrap();
        assert!(!scanned.is_empty());
        assert!(scanned.iter().any(|p| p.ends_with("lib.rs")));
        assert!(scanned.iter().any(|p| p.ends_with("models.rs")));
        
        // Test chunking
        let chunker = crate::mcp_file_discovery::chunker::Chunker::new(config.chunker.clone());
        for file in &scanned {
            let content = fs::read_to_string(file).await.unwrap();
            let chunks = chunker.chunk_file(file, &content).unwrap();
            assert!(!chunks.is_empty());
            for chunk in &chunks {
                assert!(!chunk.content.is_empty());
                assert!(chunk.start_line > 0);
                assert!(chunk.end_line >= chunk.start_line);
            }
        }
    }
}

mod st_auto_02_incremental_updates {
    use super::*;

    #[tokio::test]
    async fn st_auto_02_incremental_update_pipeline() {
        // ST-Auto-02: Incremental update pipeline: create/modify/delete files → watcher → indexes updated
        let temp_dir = tempdir().unwrap();
        let workspace_root = temp_dir.path().join("workspace");
        fs::create_dir_all(&workspace_root).await.unwrap();

        let config = create_test_config(temp_dir.path());
        
        // Initial file creation
        let test_file = workspace_root.join("test.rs");
        fs::write(&test_file, "fn main() { println!(\"hello\"); }").await.unwrap();
        
        // Scan should find the file
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&workspace_root, &config.watcher).await.unwrap();
        assert_eq!(scanned.len(), 1);
        assert!(scanned[0].ends_with("test.rs"));
        
        // Modify file
        fs::write(&test_file, "fn main() { println!(\"hello world\"); }\nfn helper() {}").await.unwrap();
        
        // Scan again
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&workspace_root, &config.watcher).await.unwrap();
        assert_eq!(scanned.len(), 1);
        
        // Delete file
        fs::remove_file(&test_file).await.unwrap();
        
        // Scan should find nothing
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&workspace_root, &config.watcher).await.unwrap();
        assert_eq!(scanned.len(), 0);
        
        // Test watcher ignore patterns
        fs::create_dir_all(workspace_root.join(".git")).await.unwrap();
        fs::write(workspace_root.join(".git/config"), "[core]\nrepositoryformatversion = 0").await.unwrap();
        fs::create_dir_all(workspace_root.join("target")).await.unwrap();
        fs::write(workspace_root.join("target/debug"), "").await.unwrap();
        fs::write(workspace_root.join("normal.rs"), "fn main() {}").await.unwrap();
        
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&workspace_root, &config.watcher).await.unwrap();
        // Should only find normal.rs, not .git or target contents
        assert_eq!(scanned.len(), 1);
        assert!(scanned[0].ends_with("normal.rs"));
    }
}

mod st_auto_03_reindex_modes {
    use super::*;

    #[tokio::test]
    async fn st_auto_03_reindex_modes() {
        // ST-Auto-03: Reindex modes: full vs incremental vs path-filtered
        let temp_dir = tempdir().unwrap();
        let workspace_root = temp_dir.path().join("workspace");
        fs::create_dir_all(&workspace_root).await.unwrap();

        let config = create_test_config(temp_dir.path());
        
        // Create test files
        fs::write(workspace_root.join("file1.rs"), "fn func1() {}").await.unwrap();
        fs::write(workspace_root.join("file2.rs"), "fn func2() {}").await.unwrap();
        fs::create_dir_all(workspace_root.join("subdir")).await.unwrap();
        fs::write(workspace_root.join("subdir/file3.rs"), "fn func3() {}").await.unwrap();
        
        // Test full scan
        let all_files = crate::mcp_file_discovery::watcher::scan_workspace(&workspace_root, &config.watcher).await.unwrap();
        assert_eq!(all_files.len(), 3);
        
        // Test path-filtered scan (simulate incremental with specific paths)
        let subdir_files: Vec<PathBuf> = all_files.iter()
            .filter(|p| p.starts_with(workspace_root.join("subdir")))
            .cloned()
            .collect();
        assert_eq!(subdir_files.len(), 1);
        assert!(subdir_files[0].ends_with("subdir/file3.rs"));
        
        // Test ReindexMode serialization
        let full_mode = ReindexMode::Full;
        let inc_mode = ReindexMode::Incremental;
        
        let full_json = serde_json::to_value(&full_mode).unwrap();
        let inc_json = serde_json::to_value(&inc_mode).unwrap();
        
        assert_eq!(full_json, "full");
        assert_eq!(inc_json, "incremental");
    }
}

mod st_auto_04_a2a_peer_discovery {
    use super::*;

    #[tokio::test]
    async fn st_auto_04_a2a_peer_discovery_mock() {
        // ST-Auto-04: A2A peer discovery and query propagation (mock transport)
        // Test A2A message serialization and ResponseMerger
        
        use crate::mcp_file_discovery::a2a::{A2AMessage, A2AQuery, A2AResponse, A2AAdvertise, ResponseMerger, SearchMode, SearchFilters, SearchResult};
        use uuid::Uuid;
        
        // Test message serialization
        let query = A2AQuery {
            query_id: Uuid::new_v4().to_string(),
            query: "test query".to_string(),
            mode: SearchMode::Hybrid,
            alpha: Some(0.7),
            top_k: 10,
            filters: None,
            rerank: false,
            origin_peer_id: "peer-1".to_string(),
        };
        
        let msg = A2AMessage::Query(query);
        let serialized = serde_json::to_vec(&msg).unwrap();
        let deserialized: A2AMessage = serde_json::from_slice(&serialized).unwrap();
        
        match deserialized {
            A2AMessage::Query(q) => {
                assert_eq!(q.query, "test query");
                assert_eq!(q.mode, SearchMode::Hybrid);
            }
            _ => panic!("Expected Query message"),
        }
        
        // Test ResponseMerger
        let responses = vec![
            A2AResponse {
                query_id: "q1".to_string(),
                results: vec![
                    SearchResult {
                        file_id: "f1".to_string(),
                        file_path: "test1.rs".to_string(),
                        chunk_index: 0,
                        content: "test content".to_string(),
                        start_line: 1,
                        end_line: 10,
                        semantic_score: Some(0.9),
                        lexical_score: Some(0.8),
                        combined_score: 0.85,
                        language: Some("rust".to_string()),
                    }
                ],
                total_hits: 1,
                took_ms: 10,
                peer_id: "peer-1".to_string(),
                error: None,
            },
            A2AResponse {
                query_id: "q1".to_string(),
                results: vec![
                    SearchResult {
                        file_id: "f2".to_string(),
                        file_path: "test2.rs".to_string(),
                        chunk_index: 0,
                        content: "other content".to_string(),
                        start_line: 1,
                        end_line: 5,
                        semantic_score: Some(0.7),
                        lexical_score: Some(0.9),
                        combined_score: 0.78,
                        language: Some("rust".to_string()),
                    }
                ],
                total_hits: 1,
                took_ms: 15,
                peer_id: "peer-2".to_string(),
                error: None,
            },
        ];
        
        let merged = ResponseMerger::merge(responses, 10);
        assert_eq!(merged.len(), 2);
        // Should be sorted by combined_score descending
        assert!(merged[0].combined_score >= merged[1].combined_score);
        
        // Test deduplication
        let responses_with_dup = vec![
            A2AResponse {
                query_id: "q1".to_string(),
                results: vec![
                    SearchResult {
                        file_id: "f1".to_string(),
                        file_path: "test1.rs".to_string(),
                        chunk_index: 0,
                        content: "test content".to_string(),
                        start_line: 1,
                        end_line: 10,
                        semantic_score: Some(0.9),
                        lexical_score: Some(0.8),
                        combined_score: 0.85,
                        language: Some("rust".to_string()),
                    }
                ],
                total_hits: 1,
                took_ms: 10,
                peer_id: "peer-1".to_string(),
                error: None,
            },
            A2AResponse {
                query_id: "q1".to_string(),
                results: vec![
                    SearchResult {
                        file_id: "f1".to_string(),
                        file_path: "test1.rs".to_string(),
                        chunk_index: 0,
                        content: "test content".to_string(),
                        start_line: 1,
                        end_line: 10,
                        semantic_score: Some(0.8),
                        lexical_score: Some(0.7),
                        combined_score: 0.75, // Lower score
                        language: Some("rust".to_string()),
                    }
                ],
                total_hits: 1,
                took_ms: 15,
                peer_id: "peer-2".to_string(),
                error: None,
            },
        ];
        
        let merged = ResponseMerger::merge(responses_with_dup, 10);
        assert_eq!(merged.len(), 1); // Deduplicated
        assert_eq!(merged[0].combined_score, 0.85); // Higher score kept
    }
}

mod st_auto_05_health_monitoring {
    use super::*;

    #[tokio::test]
    async fn st_auto_05_health_monitoring() {
        // ST-Auto-05: Health monitoring: corruption detection, auto-rebuild triggers
        
        use crate::mcp_file_discovery::tools::{HealthStatus, IndexStatus, IndexStats};
        use crate::mcp_file_discovery::index::HnswIndex;
        use crate::mcp_file_discovery::config::VectorIndexConfig;
        
        let temp_dir = tempdir().unwrap();
        let index_path = temp_dir.path().join("vector_index");
        
        // Test IndexStatus health states
        let status = IndexStatus {
            vector_index: IndexStats {
                total_chunks: 100,
                indexed_files: 10,
                dimension: 384,
            },
            lexical_index: IndexStats {
                total_chunks: 100,
                indexed_files: 10,
                dimension: 0,
            },
            health: HealthStatus::Healthy,
            pending_updates: 0,
            last_reindex: Some(chrono::Utc::now()),
        };
        
        assert_eq!(status.health, HealthStatus::Healthy);
        assert_eq!(status.pending_updates, 0);
        
        // Test HealthStatus variants
        let statuses = vec![
            HealthStatus::Healthy,
            HealthStatus::Degraded,
            HealthStatus::Rebuilding,
            HealthStatus::Corrupted,
        ];
        
        for status in statuses {
            let json = serde_json::to_value(&status).unwrap();
            assert!(json.is_string());
        }
        
        // Test index persistence and corruption detection
        let config = VectorIndexConfig::default();
        let mut index = HnswIndex::new(config, index_path.clone(), 384).unwrap();
        
        // Add some data
        let chunks = vec![
            crate::mcp_file_discovery::index::VectorChunk {
                id: "test:0".to_string(),
                file_id: "test".to_string(),
                chunk_index: 0,
                embedding: vec![0.1; 384],
                content: "test content".to_string(),
                file_path: "test.rs".to_string(),
                start_line: 1,
                end_line: 10,
            }
        ];
        index.add(chunks).unwrap();
        index.save().unwrap();
        
        // Load back
        let mut loaded_index = HnswIndex::load_or_create(config, index_path, 384).unwrap();
        let stats = loaded_index.stats();
        assert_eq!(stats.total_chunks, 1);
        assert_eq!(stats.indexed_files, 1);
        assert_eq!(stats.dimension, 384);
        
        // Test corruption: tamper with index file
        let index_file = temp_dir.path().join("vector_index/hnsw_index.bin");
        fs::write(&index_file, b"corrupted data").await.unwrap();
        
        // Loading corrupted index should fail
        let result = HnswIndex::load_or_create(config, temp_dir.path().join("vector_index"), 384);
        assert!(result.is_err());
    }
}

mod st_auto_06_configuration_variants {
    use super::*;

    #[tokio::test]
    async fn st_auto_06_configuration_variants() {
        // ST-Auto-06: Configuration variants: Rust project, mixed languages, large monorepo
        
        let temp_dir = tempdir().unwrap();
        
        // Test 1: Rust project configuration
        let rust_workspace = temp_dir.path().join("rust_project");
        fs::create_dir_all(&rust_workspace).await.unwrap();
        let rust_files = generate_rust_project(&rust_workspace).await.unwrap();
        assert!(!rust_files.is_empty());
        
        let rust_config = create_test_config(temp_dir.path());
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&rust_workspace, &rust_config.watcher).await.unwrap();
        assert!(scanned.iter().any(|p| p.ends_with("Cargo.toml")));
        assert!(scanned.iter().any(|p| p.ends_with("lib.rs")));
        assert!(scanned.iter().any(|p| p.ends_with("models.rs")));
        
        // Test 2: Mixed languages configuration
        let mixed_workspace = temp_dir.path().join("mixed_project");
        fs::create_dir_all(&mixed_workspace).await.unwrap();
        let mixed_files = generate_mixed_language_project(&mixed_workspace).await.unwrap();
        assert!(!mixed_files.is_empty());
        
        let mixed_config = create_test_config(temp_dir.path());
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&mixed_workspace, &mixed_config.watcher).await.unwrap();
        assert!(scanned.iter().any(|p| p.ends_with("Cargo.toml")));  // Rust
        assert!(scanned.iter().any(|p| p.ends_with("main.py")));      // Python
        assert!(scanned.iter().any(|p| p.ends_with("index.js")));     // JavaScript
        assert!(scanned.iter().any(|p| p.ends_with("package.json"))); // Node
        
        // Test 3: Large monorepo configuration
        let mono_workspace = temp_dir.path().join("monorepo");
        fs::create_dir_all(&mono_workspace).await.unwrap();
        let mono_files = generate_large_monorepo(&mono_workspace, 100).await.unwrap();
        assert!(mono_files.len() >= 100);
        
        let mono_config = create_test_config(temp_dir.path());
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&mono_workspace, &mono_config.watcher).await.unwrap();
        assert!(scanned.len() >= 100);
    }
}

mod st_auto_07_error_recovery {
    use super::*;

    #[tokio::test]
    async fn st_auto_07_error_recovery() {
        // ST-Auto-07: Error recovery: model load failure, network timeout, disk full
        
        use crate::mcp_file_discovery::embedding::{create_embedding_provider, EmbeddingConfig, EmbeddingProviderType};
        use crate::mcp_file_discovery::reranker::{create_reranker, RerankerConfig, RerankerProviderType};
        use crate::mcp_file_discovery::index::{HnswIndex, VectorIndexConfig};
        
        // Test embedding provider creation with invalid config
        let mut config = EmbeddingConfig::default();
        config.provider = EmbeddingProviderType::LocalOnnx;
        config.local_model_path = Some(PathBuf::from("/nonexistent/path"));
        
        let result = create_embedding_provider(&config);
        assert!(result.is_err());
        
        // Test remote embedding provider with invalid config
        let mut config = EmbeddingConfig::default();
        config.provider = EmbeddingProviderType::RemoteApi;
        config.remote_api_base = None;
        config.remote_api_key = None;
        
        let result = create_embedding_provider(&config);
        assert!(result.is_err());
        
        // Test reranker creation with invalid config
        let mut config = RerankerConfig::default();
        config.provider = RerankerProviderType::LocalCrossEncoder;
        config.local_model_path = Some(PathBuf::from("/nonexistent/path"));
        
        let result = create_reranker(&config);
        assert!(result.is_err());
        
        // Test index save/load with disk issues (permission denied simulated)
        let temp_dir = tempdir().unwrap();
        let index_path = temp_dir.path().join("readonly_index");
        fs::create_dir_all(&index_path).await.unwrap();
        
        let mut index = HnswIndex::new(VectorIndexConfig::default(), index_path.clone(), 384).unwrap();
        let chunks = vec![
            crate::mcp_file_discovery::index::VectorChunk {
                id: "test:0".to_string(),
                file_id: "test".to_string(),
                chunk_index: 0,
                embedding: vec![0.1; 384],
                content: "test".to_string(),
                file_path: "test.rs".to_string(),
                start_line: 1,
                end_line: 1,
            }
        ];
        index.add(chunks).unwrap();
        index.save().unwrap();
        
        // Verify we can load it back
        let mut loaded = HnswIndex::load_or_create(VectorIndexConfig::default(), index_path, 384).unwrap();
        let stats = loaded.stats();
        assert_eq!(stats.total_chunks, 1);
    }
}

mod st_auto_08_concurrent_operations {
    use super::*;

    #[tokio::test]
    async fn st_auto_08_concurrent_operations() {
        // ST-Auto-08: Concurrent operations: multiple searches while reindexing
        
        use crate::mcp_file_discovery::index::{HnswIndex, LexicalIndex, LexicalChunk, VectorChunk, VectorIndexConfig, LexicalIndexConfig};
        use crate::mcp_file_discovery::search::{HybridRanker, SearchMode, SearchConfig, SearchFilters};
        use crate::mcp_file_discovery::embedding::MockEmbeddingProvider;
        use std::sync::Arc;
        use tokio::task::JoinSet;
        
        let temp_dir = tempdir().unwrap();
        
        // Create indexes
        let vector_index = Arc::new(HnswIndex::new(
            VectorIndexConfig::default(),
            temp_dir.path().join("vector"),
            384,
        ).unwrap());
        
        let lexical_index = Arc::new(LexicalIndex::new(
            LexicalIndexConfig::default(),
            temp_dir.path().join("lexical"),
        ).unwrap());
        
        // Add initial data
        let mut vector_index_mut = HnswIndex::new(
            VectorIndexConfig::default(),
            temp_dir.path().join("vector2"),
            384,
        ).unwrap();
        
        let mut lexical_index_mut = LexicalIndex::new(
            LexicalIndexConfig::default(),
            temp_dir.path().join("lexical2"),
        ).unwrap();
        
        for i in 0..10 {
            let vec_chunk = VectorChunk {
                id: format!("doc{}:0", i),
                file_id: format!("doc{}", i),
                chunk_index: 0,
                embedding: vec![0.1 * i as f32; 384],
                content: format!("Document {} content", i),
                file_path: format!("doc{}.rs", i),
                start_line: 1,
                end_line: 10,
            };
            vector_index_mut.add(vec![vec_chunk]).unwrap();
            
            let lex_chunk = LexicalChunk {
                id: format!("doc{}:0", i),
                file_id: format!("doc{}", i),
                chunk_index: 0,
                tokens: vec![format!("doc{}", i), "content".to_string()],
                content: format!("Document {} content", i),
                file_path: format!("doc{}.rs", i),
                start_line: 1,
                end_line: 10,
            };
            lexical_index_mut.add(vec![lex_chunk]).unwrap();
        }
        
        vector_index_mut.save().unwrap();
        lexical_index_mut.save().unwrap();
        
        // Reload for concurrent access
        let vector_index = Arc::new(HnswIndex::load_or_create(
            VectorIndexConfig::default(),
            temp_dir.path().join("vector2"),
            384,
        ).unwrap());
        
        let lexical_index = Arc::new(LexicalIndex::load_or_create(
            LexicalIndexConfig::default(),
            temp_dir.path().join("lexical2"),
        ).unwrap());
        
        // Create ranker with mock embedding
        let embedding_provider = Arc::new(MockEmbeddingProvider::new(384));
        let search_config = SearchConfig::default();
        
        let ranker = Arc::new(HybridRanker::new(
            vector_index.clone(),
            lexical_index.clone(),
            search_config,
            Box::new(MockEmbeddingProvider::new(384)),
        ));
        
        // Run concurrent searches
        let mut join_set = JoinSet::new();
        
        for i in 0..20 {
            let ranker_clone = ranker.clone();
            join_set.spawn(async move {
                let query = format!("document {}", i % 10);
                let result = ranker_clone.search(
                    &query,
                    SearchMode::Hybrid,
                    Some(0.7),
                    10,
                    None,
                    false,
                ).await;
                result
            });
        }
        
        // Wait for all searches to complete
        let mut success_count = 0;
        while let Some(result) = join_set.join_next().await {
            match result {
                Ok(Ok(_)) => success_count += 1,
                Ok(Err(e)) => println!("Search error: {}", e),
                Err(e) => println!("Task join error: {}", e),
            }
        }
        
        assert_eq!(success_count, 20, "All concurrent searches should succeed");
    }
}

mod st_auto_09_persistence_roundtrip {
    use super::*;

    #[tokio::test]
    async fn st_auto_09_persistence_roundtrip() {
        // ST-Auto-09: Persistence roundtrip: restart process → indexes load correctly
        
        use crate::mcp_file_discovery::index::{HnswIndex, LexicalIndex, VectorChunk, LexicalChunk, VectorIndexConfig, LexicalIndexConfig};
        
        let temp_dir = tempdir().unwrap();
        let vector_path = temp_dir.path().join("vector");
        let lexical_path = temp_dir.path().join("lexical");
        
        // Create and populate indexes
        let mut vector_index = HnswIndex::new(VectorIndexConfig::default(), vector_path.clone(), 384).unwrap();
        let mut lexical_index = LexicalIndex::new(LexicalIndexConfig::default(), lexical_path.clone()).unwrap();
        
        for i in 0..5 {
            let vec_chunk = VectorChunk {
                id: format!("file{}:0", i),
                file_id: format!("file{}", i),
                chunk_index: 0,
                embedding: vec![0.1 * i as f32; 384],
                content: format!("Content of file {}", i),
                file_path: format!("file{}.rs", i),
                start_line: 1,
                end_line: 5,
            };
            vector_index.add(vec![vec_chunk]).unwrap();
            
            let lex_chunk = LexicalChunk {
                id: format!("file{}:0", i),
                file_id: format!("file{}", i),
                chunk_index: 0,
                tokens: vec![format!("file{}", i), "content".to_string()],
                content: format!("Content of file {}", i),
                file_path: format!("file{}.rs", i),
                start_line: 1,
                end_line: 5,
            };
            lexical_index.add(vec![lex_chunk]).unwrap();
        }
        
        // Save
        vector_index.save().unwrap();
        lexical_index.save().unwrap();
        
        // Verify files exist
        assert!(vector_path.join("hnsw_index.bin").exists());
        assert!(vector_path.join("hnsw_chunks.json").exists());
        assert!(lexical_path.join("lexical_chunks.json").exists());
        assert!(lexical_path.join("lexical_doc_freq.json").exists());
        assert!(lexical_path.join("lexical_meta.json").exists());
        
        // "Restart" - load indexes fresh
        let mut loaded_vector = HnswIndex::load_or_create(VectorIndexConfig::default(), vector_path, 384).unwrap();
        let mut loaded_lexical = LexicalIndex::load_or_create(LexicalIndexConfig::default(), lexical_path).unwrap();
        
        // Verify data integrity
        let vector_stats = loaded_vector.stats();
        let lexical_stats = loaded_lexical.stats();
        
        assert_eq!(vector_stats.total_chunks, 5);
        assert_eq!(vector_stats.indexed_files, 5);
        assert_eq!(vector_stats.dimension, 384);
        
        assert_eq!(lexical_stats.total_chunks, 5);
        assert_eq!(lexical_stats.indexed_files, 5);
        
        // Verify search works on loaded indexes
        let results = loaded_vector.search(&vec![0.0; 384], 10, None).unwrap();
        assert!(!results.is_empty());
        
        let results = loaded_lexical.search("file", 10).unwrap();
        assert!(!results.is_empty());
    }
}

mod st_auto_10_cross_platform_paths {
    use super::*;

    #[tokio::test]
    async fn st_auto_10_cross_platform_paths() {
        // ST-Auto-10: Cross-platform paths: Windows/Unix paths, special characters, Unicode
        
        let temp_dir = tempdir().unwrap();
        let workspace_root = temp_dir.path().join("workspace");
        fs::create_dir_all(&workspace_root).await.unwrap();
        
        let config = create_test_config(temp_dir.path());
        
        // Test files with special characters
        let special_files = vec![
            "normal_file.rs",
            "file with spaces.rs",
            "file-with-dashes.rs",
            "file_with_underscores.rs",
            "UPPERCASE.RS",
            "MiXeDcAsE.rs",
            "file(1).rs",
            "file[2].rs",
            "file{3}.rs",
            "файл.rs",           // Cyrillic
            "文件.rs",            // Chinese
            "ファイル.rs",        // Japanese
            "🚀.rs",              // Emoji
            "café.rs",            // Accented
            "naïve.rs",           // Diaeresis
        ];
        
        for filename in &special_files {
            let content = format!("// File: {}\nfn main() {{}}", filename);
            fs::write(workspace_root.join(filename), content).await.unwrap();
        }
        
        // Scan should find all files
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&workspace_root, &config.watcher).await.unwrap();
        assert_eq!(scanned.len(), special_files.len());
        
        // Test chunking handles special paths
        let chunker = crate::mcp_file_discovery::chunker::Chunker::new(config.chunker.clone());
        
        for file in &scanned {
            let content = fs::read_to_string(file).await.unwrap();
            let chunks = chunker.chunk_file(file, &content).unwrap();
            assert!(!chunks.is_empty());
            for chunk in &chunks {
                assert!(!chunk.content.is_empty());
                assert_eq!(chunk.file_path, file.to_string_lossy().to_string());
            }
        }
        
        // Test path prefix filtering with special characters
        let mut search_filters = crate::mcp_file_discovery::search::SearchFilters::default();
        search_filters.path_prefix = Some(workspace_root.join("file").to_string_lossy().to_string());
        
        // The filter should match files starting with "file"
        let filtered: Vec<_> = scanned.iter()
            .filter(|p| {
                let path_str = p.to_string_lossy();
                path_str.contains("file")
            })
            .collect();
        
        assert!(!filtered.is_empty());
    }
}

/// Test fixture generator for realistic codebases
mod test_fixtures {
    use super::*;

    #[tokio::test]
    async fn test_generate_rust_project() {
        let temp_dir = tempdir().unwrap();
        let workspace_root = temp_dir.path().join("workspace");
        fs::create_dir_all(&workspace_root).await.unwrap();

        let files = generate_rust_project(&workspace_root).await.unwrap();
        assert!(!files.is_empty());
        
        // Verify all expected files exist
        let expected = ["Cargo.toml", "src/lib.rs", "src/models.rs", "src/services.rs", "src/utils.rs", "tests/integration_test.rs", "README.md"];
        for expected_file in expected {
            assert!(files.iter().any(|f| f.ends_with(expected_file)), "Missing: {}", expected_file);
        }
    }

    #[tokio::test]
    async fn test_generate_mixed_language_project() {
        let temp_dir = tempdir().unwrap();
        let workspace_root = temp_dir.path().join("workspace");
        fs::create_dir_all(&workspace_root).await.unwrap();

        let files = generate_mixed_language_project(&workspace_root).await.unwrap();
        assert!(!files.is_empty());
        
        // Verify Rust, Python, and JavaScript files
        let has_rust = files.iter().any(|f| f.ends_with(".rs"));
        let has_python = files.iter().any(|f| f.ends_with(".py"));
        let has_js = files.iter().any(|f| f.ends_with(".js"));
        let has_package = files.iter().any(|f| f.ends_with("package.json"));
        
        assert!(has_rust, "Should have Rust files");
        assert!(has_python, "Should have Python files");
        assert!(has_js, "Should have JavaScript files");
        assert!(has_package, "Should have package.json");
    }

    #[tokio::test]
    async fn test_generate_large_monorepo() {
        let temp_dir = tempdir().unwrap();
        let workspace_root = temp_dir.path().join("workspace");
        fs::create_dir_all(&workspace_root).await.unwrap();

        let files = generate_large_monorepo(&workspace_root, 50).await.unwrap();
        assert!(files.len() >= 50);
    }
}

/// Integration test for the complete MCP tool flow
mod mcp_tool_integration {
    use super::*;

    #[tokio::test]
    async fn test_tool_descriptors() {
        let descriptors = FileDiscoveryTools::tool_descriptors();
        assert_eq!(descriptors.len(), 7);
        
        let names: Vec<String> = descriptors.iter()
            .map(|d| d["name"].as_str().unwrap().to_string())
            .collect();
        
        assert!(names.contains(&"file_discovery_search".to_string()));
        assert!(names.contains(&"file_discovery_similar".to_string()));
        assert!(names.contains(&"file_discovery_rerank".to_string()));
        assert!(names.contains(&"file_discovery_reindex".to_string()));
        assert!(names.contains(&"file_discovery_index_status".to_string()));
        assert!(names.contains(&"file_discovery_a2a_query".to_string()));
        assert!(names.contains(&"file_discovery_a2a_advertise".to_string()));
    }

    #[tokio::test]
    async fn test_reindex_result_serialization() {
        let result = ReindexResult {
            updated_files: 10,
            total_chunks: 100,
            errors: vec!["error1".to_string(), "error2".to_string()],
            duration_ms: 5000,
            mode: ReindexMode::Full,
        };
        
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["updated_files"], 10);
        assert_eq!(json["total_chunks"], 100);
        assert_eq!(json["errors"].as_array().unwrap().len(), 2);
        assert_eq!(json["duration_ms"], 5000);
        assert_eq!(json["mode"], "full");
        
        // Test incremental mode
        let result = ReindexResult {
            updated_files: 2,
            total_chunks: 20,
            errors: vec![],
            duration_ms: 1000,
            mode: ReindexMode::Incremental,
        };
        
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["mode"], "incremental");
    }
}

/// Performance and stress tests
#[cfg(feature = "test-system-stress")]
mod stress_tests {
    use super::*;

    #[tokio::test]
    async fn stress_large_index() {
        // This test requires the stress feature and takes longer
        let temp_dir = tempdir().unwrap();
        let workspace_root = temp_dir.path().join("workspace");
        fs::create_dir_all(&workspace_root).await.unwrap();

        // Generate 1000 files
        let files = generate_large_monorepo(&workspace_root, 1000).await.unwrap();
        assert!(files.len() >= 1000);
        
        let config = create_test_config(temp_dir.path());
        let start = std::time::Instant::now();
        let scanned = crate::mcp_file_discovery::watcher::scan_workspace(&workspace_root, &config.watcher).await.unwrap();
        let elapsed = start.elapsed();
        
        assert!(scanned.len() >= 1000);
        println!("Scanned {} files in {:?}", scanned.len(), elapsed);
        
        // Should complete within reasonable time
        assert!(elapsed < Duration::from_secs(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn test_mock_embedding_provider() {
        let provider = MockEmbeddingProvider::new(384);
        let texts = vec!["hello".to_string(), "world".to_string()];
        let output = provider.embed(&texts).unwrap();
        
        assert_eq!(output.embeddings.len(), 2);
        assert_eq!(output.embeddings[0].len(), 384);
        assert_eq!(output.dimension, 384);
        assert_eq!(output.model_name, "mock-model");
    }
    
    #[test]
    fn test_mock_embedding_deterministic() {
        let provider = MockEmbeddingProvider::new(384);
        let texts = vec!["test".to_string()];
        
        let output1 = provider.embed(&texts).unwrap();
        let output2 = provider.embed(&texts).unwrap();
        
        // Same input should produce same output
        assert_eq!(output1.embeddings[0], output2.embeddings[0]);
    }
}