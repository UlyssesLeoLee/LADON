use serde::{Deserialize, Serialize};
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