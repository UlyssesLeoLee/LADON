// Sample Rust project for E2E testing
export const rustProject = {
  name: 'rust-project',
  files: {
    'Cargo.toml': `[package]
name = "sample-rust"
version = "0.1.0"
edition = "2021"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
tokio = { version = "1.0", features = ["full"] }
`,
    'src/main.rs': `use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Serialize, Deserialize)]
struct Config {
    server: ServerConfig,
    database: DatabaseConfig,
    features: HashMap<String, bool>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ServerConfig {
    host: String,
    port: u16,
    workers: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct DatabaseConfig {
    url: String,
    pool_size: u32,
    timeout_seconds: u64,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config {
        server: ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 8080,
            workers: 4,
        },
        database: DatabaseConfig {
            url: "postgresql://localhost/mydb".to_string(),
            pool_size: 10,
            timeout_seconds: 30,
        },
        features: HashMap::from([
            ("auth".to_string(), true),
            ("metrics".to_string(), true),
            ("tracing".to_string(), false),
        ]),
    };

    println!("Starting server on {}:{}", config.server.host, config.server.port);
    println!("Database pool size: {}", config.database.pool_size);

    // Simulate server startup
    for (feature, enabled) in &config.features {
        if *enabled {
            println!("Feature enabled: {}", feature);
        }
    }

    Ok(())
}
`,
    'src/lib.rs': `//! Sample library for testing file discovery

pub mod models;
pub mod services;
pub mod utils;

pub use models::*;
pub use services::*;
`,
    'src/models.rs': `use serde::{Deserialize, Serialize};
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: u64,
    pub username: String,
    pub email: String,
    pub created_at: SystemTime,
    pub roles: Vec<Role>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Role {
    Admin,
    User,
    Guest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Post {
    pub id: u64,
    pub author_id: u64,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub published: bool,
}

impl User {
    pub fn new(id: u64, username: String, email: String) -> Self {
        Self {
            id,
            username,
            email,
            created_at: SystemTime::now(),
            roles: vec![Role::User],
        }
    }

    pub fn is_admin(&self) -> bool {
        self.roles.contains(&Role::Admin)
    }
}

impl Post {
    pub fn new(id: u64, author_id: u64, title: String, content: String) -> Self {
        Self {
            id,
            author_id,
            title,
            content,
            tags: Vec::new(),
            published: false,
        }
    }

    pub fn add_tag(&mut self, tag: String) {
        if !self.tags.contains(&tag) {
            self.tags.push(tag);
        }
    }
}
`,
    'src/services.rs': `use crate::models::{User, Post, Role};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

pub struct UserService {
    users: Arc<RwLock<HashMap<u64, User>>>,
    next_id: Arc<RwLock<u64>>,
}

impl UserService {
    pub fn new() -> Self {
        Self {
            users: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(RwLock::new(1)),
        }
    }

    pub fn create_user(&self, username: String, email: String) -> User {
        let mut next_id = self.next_id.write().unwrap();
        let id = *next_id;
        *next_id += 1;

        let user = User::new(id, username, email);
        self.users.write().unwrap().insert(id, user.clone());
        user
    }

    pub fn get_user(&self, id: u64) -> Option<User> {
        self.users.read().unwrap().get(&id).cloned()
    }

    pub fn list_users(&self) -> Vec<User> {
        self.users.read().unwrap().values().cloned().collect()
    }

    pub fn promote_to_admin(&self, id: u64) -> bool {
        if let Some(user) = self.users.write().unwrap().get_mut(&id) {
            if !user.roles.contains(&Role::Admin) {
                user.roles.push(Role::Admin);
            }
            true
        } else {
            false
        }
    }
}

pub struct PostService {
    posts: Arc<RwLock<HashMap<u64, Post>>>,
    next_id: Arc<RwLock<u64>>,
}

impl PostService {
    pub fn new() -> Self {
        Self {
            posts: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(RwLock::new(1)),
        }
    }

    pub fn create_post(&self, author_id: u64, title: String, content: String) -> Post {
        let mut next_id = self.next_id.write().unwrap();
        let id = *next_id;
        *next_id += 1;

        let post = Post::new(id, author_id, title, content);
        self.posts.write().unwrap().insert(id, post.clone());
        post
    }

    pub fn get_post(&self, id: u64) -> Option<Post> {
        self.posts.read().unwrap().get(&id).cloned()
    }

    pub fn list_posts_by_author(&self, author_id: u64) -> Vec<Post> {
        self.posts
            .read()
            .unwrap()
            .values()
            .filter(|p| p.author_id == author_id)
            .cloned()
            .collect()
    }

    pub fn publish_post(&self, id: u64) -> bool {
        if let Some(post) = self.posts.write().unwrap().get_mut(&id) {
            post.published = true;
            true
        } else {
            false
        }
    }
}
`,
    'src/utils.rs': `/// Utility functions for the sample application

pub fn format_timestamp(ts: std::time::SystemTime) -> String {
    use std::time::UNIX_EPOCH;
    let duration = ts.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = duration.as_secs();
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let mins = (secs % 3600) / 60;
    format!("{:02}:{:02}:{:02} (day {})", hours, mins, days)
}

pub fn truncate_string(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}...", &s[..max_len.saturating_sub(3)])
    }
}

pub fn calculate_hash(input: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    input.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_truncate_string() {
        assert_eq!(truncate_string("hello", 10), "hello");
        assert_eq!(truncate_string("hello world", 8), "hello...");
    }

    #[test]
    fn test_calculate_hash() {
        assert_eq!(calculate_hash("test"), calculate_hash("test"));
        assert_ne!(calculate_hash("test"), calculate_hash("different"));
    }
}
`,
    'tests/integration_test.rs': `use sample_rust::{UserService, PostService};

#[test]
fn test_user_lifecycle() {
    let service = UserService::new();
    let user = service.create_user("alice".to_string(), "alice@example.com".to_string());
    
    assert_eq!(user.username, "alice");
    assert_eq!(service.get_user(user.id).unwrap().username, "alice");
    
    service.promote_to_admin(user.id);
    assert!(service.get_user(user.id).unwrap().is_admin());
}

#[test]
fn test_post_creation() {
    let user_service = UserService::new();
    let post_service = PostService::new();
    
    let user = user_service.create_user("bob".to_string(), "bob@example.com".to_string());
    let post = post_service.create_post(user.id, "Hello World".to_string(), "This is my first post".to_string());
    
    assert_eq!(post.title, "Hello World");
    assert_eq!(post.author_id, user.id);
    assert!(!post.published);
    
    post_service.publish_post(post.id);
    assert!(post_service.get_post(post.id).unwrap().published);
}
`,
    'README.md': `# Sample Rust Project

A simple Rust project for testing file discovery capabilities.

## Structure

- \`src/main.rs\` - Application entry point
- \`src/lib.rs\` - Library root
- \`src/models.rs\` - Data models (User, Post, Role)
- \`src/services.rs\` - Business logic services
- \`src/utils.rs\` - Utility functions

## Building

\`\`\`bash
cargo build --release
\`\`\`

## Running

\`\`\`bash
cargo run
\`\`\`
`,
  },
};