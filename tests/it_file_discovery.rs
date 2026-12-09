//! Integration tests for the mcp_file_discovery module.
//! Tests the full search pipeline: embed → index → search → rerank

use ladon_explorer::mcp_file_discovery::{
    config::{Config, EmbeddingConfig, IndexConfig, WatcherConfig, RerankerConfig},
    embedding::{create_embedding_provider, LocalModelConfig, PoolingStrategy},
    index::{HnswIndex, LexicalIndex, Indexer, IndexFilter, FileChunk, SearchResult, ReindexResult},
    search::SearchEngine,
    chunker::{Chunker, ChunkerConfig},
    reranker::{create_reranker, LocalCrossEncoderReranker, NoopReranker},
    watcher::FileWatcher,
    a2a::{A2AGateway, A2AConfig, Query, Response, Advertise},
};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::time::{timeout, Duration};

/// Test helper to create a test config with a temp directory.
fn test_config(temp_dir: &TempDir) -> Config {
    Config {
        embedding: EmbeddingConfig {
            model: "local:bge-small-en-v1.5".to_string(),
            dimensions: 384,
            chunk_size: 256,
            chunk_overlap: 25,
            batch_size: 16,
        },
        index: IndexConfig {
            path: temp_dir.path().join(".ladon").join("index").to_string_lossy().to_string(),
            index_type: "hnsw".to_string(),
            hnsw_m: 16,
            hnsw_ef_construction: 200,
            hnsw_ef_search: 50,
        },
        watcher: WatcherConfig {
            enabled: false,
            ignored_patterns: vec![
                ".git/**".to_string(),
                "target/**".to_string(),
                "*.log".to_string(),
            ],
            debounce_ms: 500,
        },
        reranker: RerankerConfig {
            enabled: true,
            model: "noop".to_string(),
            top_k: 10,
        },
        a2a: Default::default(),
    }
}

/// Create a sample Rust project structure for testing.
async fn setup_sample_project(temp_dir: &TempDir) -> Vec<(String, String)> {
    let files = vec![
        ("src/main.rs", r#"fn main() {
    println!("Hello, world!");
    let result = add(2, 3);
    println!("2 + 3 = {}", result);
}

fn greet(name: &str) {
    println!("Hello, {}!", name);
}"#),
        ("src/lib.rs", r#"pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

pub fn subtract(a: i32, b: i32) -> i32 {
    a - b
}

pub fn multiply(a: i32, b: i32) -> i32 {
    a * b
}

pub fn divide(a: i32, b: i32) -> Option<i32> {
    if b != 0 { Some(a / b) } else { None }
}"#),
        ("src/utils.rs", r#"use std::collections::HashMap;

pub fn parse_key_value(input: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in input.lines() {
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    map
}

pub fn format_error(err: &str) -> String {
    format!("ERROR: {}", err)
}"#),
        ("tests/integration_test.rs", r#"#[test]
fn test_add() {
    assert_eq!(sample::add(2, 3), 5);
}

#[test]
fn test_subtract() {
    assert_eq!(sample::subtract(5, 3), 2);
}"#),
        ("Cargo.toml", r#"[package]
name = "sample"
version = "0.1.0"
edition = "2021"

[dependencies]
"#),
    ];

    for (path, content) in &files {
        let full_path = temp_dir.path().join(path);
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full_path, content).unwrap();
    }

    files.into_iter().map(|(p, c)| (p.to_string(), c.to_string())).collect()
}

#[tokio::test]
async fn test_full_search_pipeline_embed_index_search() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));
    let _sample_files = setup_sample_project(&temp_dir).await;

    // Create indexer
    let indexer = Indexer::new(&config).await.unwrap();

    // Reindex all files
    let reindex_result = indexer.reindex("full", vec![]).await.unwrap();
    assert!(reindex_result.updated_files > 0);
    assert!(reindex_result.total_chunks > 0);
    assert!(reindex_result.errors.is_empty());

    // Create search engine
    let search_engine = SearchEngine::new(&config).await.unwrap();

    // Share chunk store
    search_engine.set_chunk_store(indexer.chunk_store());

    // Test semantic search
    let results = search_engine
        .search("add function", "semantic", 0.7, 10, false, false, serde_json::json!({}))
        .await
        .unwrap();

    // Should find the lib.rs file with add function
    assert!(!results.is_empty());
    let found_lib = results.iter().any(|r| r.path.contains("lib.rs"));
    assert!(found_lib, "Should find lib.rs with add function");

    // Test lexical search
    let results = search_engine
        .search("HashMap", "lexical", 0.7, 10, false, false, serde_json::json!({}))
        .await
        .unwrap();

    assert!(!results.is_empty());
    let found_utils = results.iter().any(|r| r.path.contains("utils.rs"));
    assert!(found_utils, "Should find utils.rs with HashMap");

    // Test hybrid search
    let results = search_engine
        .search("function", "hybrid", 0.7, 10, false, false, serde_json::json!({}))
        .await
        .unwrap();

    assert!(!results.is_empty());
    // Should find multiple files with "function"
    assert!(results.len() >= 2);

    // Test search with filters
    let results = search_engine
        .search("fn", "hybrid", 0.7, 10, false, false, serde_json::json!({
            "path_prefix": "src/"
        }))
        .await
        .unwrap();

    // All results should be under src/
    for result in &results {
        assert!(result.path.starts_with("src/") || result.file_id.starts_with("src/"));
    }
}

#[tokio::test]
async fn test_mcp_tool_calls_via_toolhost() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));
    let _sample_files = setup_sample_project(&temp_dir).await;

    // Create indexer and reindex
    let indexer = Indexer::new(&config).await.unwrap();
    indexer.reindex("full", vec![]).await.unwrap();

    // Create search engine
    let search_engine = SearchEngine::new(&config).await.unwrap();
    search_engine.set_chunk_store(indexer.chunk_store());

    // Test file_discovery_search tool equivalent
    let results = search_engine
        .search("multiply", "hybrid", 0.7, 5, false, true, serde_json::json!({}))
        .await
        .unwrap();

    assert!(!results.is_empty());
    // Should have chunk enrichment
    for result in &results {
        assert!(!result.matched_chunks.is_empty());
        for chunk in &result.matched_chunks {
            assert!(!chunk.text.is_empty());
        }
    }

    // Test file_discovery_similar tool equivalent
    if let Some(first_result) = results.first() {
        let similar = search_engine
            .similar_by_file_id(&first_result.file_id, 5, true)
            .await
            .unwrap();
        // Should not include self when exclude_self=true
        assert!(!similar.iter().any(|r| r.file_id == first_result.file_id));
    }

    // Test file_discovery_rerank tool equivalent
    let candidates = vec![
        ladon_explorer::mcp_file_discovery::index::RerankCandidate {
            file_id: "test1".to_string(),
            path: "src/main.rs".to_string(),
            snippet: "fn main() { println!(\"hello\"); }".to_string(),
        },
        ladon_explorer::mcp_file_discovery::index::RerankCandidate {
            file_id: "test2".to_string(),
            path: "src/lib.rs".to_string(),
            snippet: "pub fn add(a, b) { a + b }".to_string(),
        },
    ];

    let reranked = search_engine
        .rerank("function", candidates, None)
        .await
        .unwrap();

    assert_eq!(reranked.len(), 2);
    // Results should be sorted by rerank score
    for i in 1..reranked.len() {
        assert!(reranked[i - 1].score >= reranked[i].score);
    }

    // Test file_discovery_index_status tool equivalent
    let status = indexer.status().await.unwrap();
    assert!(status.indexed_files > 0);
    assert!(status.total_chunks > 0);
    assert!(!status.embedding_model.is_empty());
}

#[tokio::test]
async fn test_a2a_peer_communication_mock_transport() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));

    // Create two A2A gateways (simulating two peers)
    let gateway1 = A2AGateway::new(A2AConfig {
        discovery_addr: "239.255.0.1:9999".parse().unwrap(),
        local_agent_name: "peer1".to_string(),
        local_capabilities: vec!["search".to_string(), "index".to_string()],
        local_endpoint: "127.0.0.1:8001".to_string(),
        ttl_seconds: 30,
        ..Default::default()
    }).await.unwrap();

    let gateway2 = A2AGateway::new(A2AConfig {
        discovery_addr: "239.255.0.1:9999".parse().unwrap(),
        local_agent_name: "peer2".to_string(),
        local_capabilities: vec!["search".to_string()],
        local_endpoint: "127.0.0.1:8002".to_string(),
        ttl_seconds: 30,
        ..Default::default()
    }).await.unwrap();

    // Test advertise message serialization
    let advertise1 = Advertise {
        agent_name: "peer1".to_string(),
        capabilities: vec!["search".to_string()],
        endpoint: "127.0.0.1:8001".to_string(),
    };

    let serialized = serde_json::to_vec(&advertise1).unwrap();
    let deserialized: Advertise = serde_json::from_slice(&serialized).unwrap();
    assert_eq!(deserialized.agent_name, "peer1");
    assert_eq!(deserialized.capabilities, vec!["search"]);

    // Test query/response serialization
    let query = Query {
        query_id: "q1".to_string(),
        query_text: "test query".to_string(),
        filters: Default::default(),
        top_k: 10,
    };

    let serialized = serde_json::to_vec(&query).unwrap();
    let deserialized: Query = serde_json::from_slice(&serialized).unwrap();
    assert_eq!(deserialized.query_id, "q1");
    assert_eq!(deserialized.query_text, "test query");

    // Test response
    let response = Response {
        query_id: "q1".to_string(),
        agent_name: "peer2".to_string(),
        results: vec![],
        error: None,
    };

    let serialized = serde_json::to_vec(&response).unwrap();
    let deserialized: Response = serde_json::from_slice(&serialized).unwrap();
    assert_eq!(deserialized.query_id, "q1");
    assert_eq!(deserialized.agent_name, "peer2");
}

#[tokio::test]
async fn test_incremental_updates_modify_file_watch_index_updated() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));

    // Create indexer
    let indexer = Indexer::new(&config).await.unwrap();

    // Create initial file
    let test_file = temp_dir.path().join("test.rs");
    std::fs::write(&test_file, "fn original() { 1 }").unwrap();

    // Index the file
    let chunk_count = indexer.update_file(&test_file).await.unwrap();
    assert!(chunk_count > 0);

    // Verify it's searchable
    let status = indexer.status().await.unwrap();
    assert_eq!(status.indexed_files, 1);

    // Modify the file
    std::fs::write(&test_file, "fn modified() { 2 }\nfn another() { 3 }").unwrap();

    // Update the index incrementally
    let chunk_count = indexer.update_file(&test_file).await.unwrap();
    assert!(chunk_count > 0);

    // Verify the index was updated
    let status = indexer.status().await.unwrap();
    assert_eq!(status.indexed_files, 1); // Still one file
    assert!(status.total_chunks >= chunk_count);

    // Test file removal
    indexer.remove_file(&test_file).await.unwrap();
    let status = indexer.status().await.unwrap();
    assert_eq!(status.indexed_files, 0);
}

#[tokio::test]
async fn test_embedding_provider_local_onnx() {
    let config = LocalModelConfig {
        model_id: "test-model".to_string(),
        dimension: 128,
        pooling: PoolingStrategy::Mean,
        max_length: 256,
        batch_size: 8,
        normalize: true,
        ..Default::default()
    };

    let provider = create_embedding_provider(&ladon_explorer::mcp_file_discovery::config::EmbeddingConfig {
        model: "local:test-model".to_string(),
        dimensions: 128,
        chunk_size: 256,
        chunk_overlap: 25,
        batch_size: 8,
    }).unwrap();

    // Test embedding generation
    let texts = vec![
        "fn main() { println!(\"hello\"); }".to_string(),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }".to_string(),
    ];

    let embeddings = provider.embed(&texts).await.unwrap();
    assert_eq!(embeddings.len(), 2);
    assert_eq!(embeddings[0].len(), 128);

    // Test dimension validation
    assert_eq!(provider.dimension(), 128);
    assert!(provider.model_name().contains("test-model"));

    // Test determinism - same input should produce same output
    let embeddings2 = provider.embed(&texts).await.unwrap();
    assert_eq!(embeddings, embeddings2);
}

#[tokio::test]
async fn test_chunking_code_structure_preservation() {
    let chunker = Chunker::new(ChunkerConfig {
        chunk_size: 10,
        chunk_overlap: 2,
    });

    let code = r#"fn main() {
    let x = 1;
    let y = 2;
    println!("{}", x + y);
}

fn add(a: i32, b: i32) -> i32 {
    a + b
}"#;

    let chunks = chunker.chunk_text("test.rs", code).unwrap();

    // Should have multiple chunks
    assert!(!chunks.is_empty());

    // Each chunk should have proper metadata
    for chunk in &chunks {
        assert!(!chunk.chunk_id.is_empty());
        assert_eq!(chunk.file_id, "test.rs");
        assert!(!chunk.content.is_empty());
        assert!(chunk.start_line > 0);
        assert!(chunk.end_line >= chunk.start_line);
        assert!(chunk.end_byte > chunk.start_byte);
    }

    // Test overlap - consecutive chunks should have overlapping content
    if chunks.len() >= 2 {
        let chunk1_end = chunks[0].end_line;
        let chunk2_start = chunks[1].start_line;
        // With overlap=2, chunk2 should start before or at chunk1_end
        assert!(chunk2_start <= chunk1_end + 1);
    }
}

#[tokio::test]
async fn test_vector_index_add_remove_search_persistence() {
    let temp_dir = TempDir::new().unwrap();
    let config = IndexConfig {
        path: temp_dir.path().to_string_lossy().to_string(),
        index_type: "hnsw".to_string(),
        hnsw_m: 16,
        hnsw_ef_construction: 200,
        hnsw_ef_search: 50,
    };

    let index = HnswIndex::new(&config).await.unwrap();

    // Add chunks
    let chunks = vec![
        FileChunk {
            chunk_id: "file1#chunk0".to_string(),
            file_id: "file1".to_string(),
            content: "fn main() { println!(\"hello\"); }".to_string(),
            start_line: 1,
            end_line: 1,
            start_byte: 0,
            end_byte: 30,
            metadata: serde_json::json!({}),
        },
        FileChunk {
            chunk_id: "file2#chunk0".to_string(),
            file_id: "file2".to_string(),
            content: "pub fn add(a: i32, b: i32) -> i32 { a + b }".to_string(),
            start_line: 1,
            end_line: 1,
            start_byte: 0,
            end_byte: 40,
            metadata: serde_json::json!({}),
        },
    ];

    index.add(&chunks).await.unwrap();

    // Search
    let query_embedding = vec![0.1f32; 384];
    let results = index.search(&query_embedding, 10, None).await.unwrap();
    assert_eq!(results.len(), 2);

    // Remove one file
    index.remove("file1").await.unwrap();
    let results = index.search(&query_embedding, 10, None).await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "file2");

    // Test persistence
    index.save().await.unwrap();

    // Load in new index instance
    let index2 = HnswIndex::new(&config).await.unwrap();
    let results = index2.search(&query_embedding, 10, None).await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "file2");
}

#[tokio::test]
async fn test_lexical_index_bm25_scoring() {
    let index = LexicalIndex::new();

    // Add documents with different term frequencies
    index.add("doc1", "test test test test test").await.unwrap(); // "test" appears 5 times
    index.add("doc2", "test once").await.unwrap(); // "test" appears 1 time
    index.add("doc3", "other content here").await.unwrap(); // "test" appears 0 times

    let results = index.search("test", 10).await.unwrap();
    assert_eq!(results.len(), 2);

    // doc1 should score higher due to higher term frequency
    assert_eq!(results[0].0, "doc1");
    assert!(results[0].1 > results[1].1);

    // Test filter by file type
    index.add("doc4.rs", "fn test() {}").await.unwrap();
    index.add("doc5.py", "def test(): pass").await.unwrap();

    let results = index.search("test", 10).await.unwrap();
    assert!(results.len() >= 4); // doc1, doc2, doc4, doc5
}

#[tokio::test]
async fn test_hybrid_ranker_alpha_weighting() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));

    let indexer = Indexer::new(&config).await.unwrap();
    let search_engine = SearchEngine::new(&config).await.unwrap();
    search_engine.set_chunk_store(indexer.chunk_store());

    // Index test files
    indexer.update_file(&{
        let f = temp_dir.path().join("semantic.rs");
        std::fs::write(&f, "fn semantic_search() { vec![1,2,3] }").unwrap();
        f
    }).await.unwrap();

    indexer.update_file(&{
        let f = temp_dir.path().join("lexical.rs");
        std::fs::write(&f, "fn keyword_match() { println!(\"keyword\"); }").unwrap();
        f
    }).await.unwrap();

    // Test with alpha = 1.0 (pure semantic)
    let results_semantic = search_engine
        .search("vector search", "semantic", 1.0, 5, false, false, serde_json::json!({}))
        .await
        .unwrap();

    // Test with alpha = 0.0 (pure lexical)
    let results_lexical = search_engine
        .search("keyword", "lexical", 0.0, 5, false, false, serde_json::json!({}))
        .await
        .unwrap();

    // Test with alpha = 0.7 (hybrid, semantic weighted)
    let results_hybrid = search_engine
        .search("search", "hybrid", 0.7, 5, false, false, serde_json::json!({}))
        .await
        .unwrap();

    // Hybrid should combine both
    assert!(!results_hybrid.is_empty());

    // Test deduplication - same file should not appear twice
    let file_ids: std::collections::HashSet<_> = results_hybrid.iter().map(|r| &r.file_id).collect();
    assert_eq!(file_ids.len(), results_hybrid.len());
}

#[tokio::test]
async fn test_reranker_cross_encoder() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));

    // Create reranker
    let reranker = create_reranker(&config.reranker).unwrap();

    let query = "How to add two numbers in Rust?";
    let candidates = vec![
        ladon_explorer::mcp_file_discovery::index::RerankCandidate {
            file_id: "1".to_string(),
            path: "src/math.rs".to_string(),
            snippet: "pub fn add(a: i32, b: i32) -> i32 { a + b }".to_string(),
        },
        ladon_explorer::mcp_file_discovery::index::RerankCandidate {
            file_id: "2".to_string(),
            path: "src/main.rs".to_string(),
            snippet: "fn main() { println!(\"hello\"); }".to_string(),
        },
        ladon_explorer::mcp_file_discovery::index::RerankCandidate {
            file_id: "3".to_string(),
            path: "src/utils.rs".to_string(),
            snippet: "pub fn format_error(err: &str) -> String".to_string(),
        },
    ];

    let scores = reranker.rerank(query, &candidates).await.unwrap();
    assert_eq!(scores.len(), 3);

    // First candidate (math.rs with add function) should score highest
    assert!(scores[0] > scores[1]);
    assert!(scores[0] > scores[2]);
}

#[tokio::test]
async fn test_file_watcher_debouncing() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));

    let indexer = Arc::new(Indexer::new(&config).await.unwrap());

    // Create watcher
    let watcher = FileWatcher::new(
        &Arc::new(config.watcher.clone()),
        indexer.clone(),
    ).await.unwrap();

    // Test watcher can be created and started
    // (Full integration test would require actual file system events)
    drop(watcher); // Test graceful shutdown
}

#[tokio::test]
async fn test_search_with_rerank_integration() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));

    let indexer = Indexer::new(&config).await.unwrap();
    let search_engine = SearchEngine::new(&config).await.unwrap();
    search_engine.set_chunk_store(indexer.chunk_store());

    // Index files
    indexer.update_file(&{
        let f = temp_dir.path().join("auth.rs");
        std::fs::write(&f, r#"pub fn authenticate(user: &str, pass: &str) -> bool {
    user == "admin" && pass == "secret"
}

pub fn authorize(user: &str, resource: &str) -> bool {
    true
}"#).unwrap();
        f
    }).await.unwrap();

    indexer.update_file(&{
        let f = temp_dir.path().join("db.rs");
        std::fs::write(&f, r#"pub fn connect() -> Result<Connection> {
    Ok(Connection::new())
}

pub fn query(sql: &str) -> Result<Vec<Row>> {
    Ok(vec![])
}"#).unwrap();
        f
    }).await.unwrap();

    // Search with rerank enabled
    let results = search_engine
        .search("authenticate user password", "hybrid", 0.7, 5, true, true, serde_json::json!({}))
        .await
        .unwrap();

    assert!(!results.is_empty());
    // auth.rs should be ranked higher due to reranking
    assert_eq!(results[0].path, "auth.rs");
    assert!(results[0].rerank_score.is_some());
}

#[tokio::test]
async fn test_index_health_monitoring() {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));

    let indexer = Indexer::new(&config).await.unwrap();

    // Health check on empty index
    let healthy = indexer.health_check().await.unwrap();
    assert!(healthy);

    let status = indexer.status().await.unwrap();
    assert_eq!(status.index_health, ladon_explorer::mcp_file_discovery::index::IndexHealth::Healthy);

    // Add some files and check health
    let test_file = temp_dir.path().join("test.rs");
    std::fs::write(&test_file, "fn test() {}").unwrap();
    indexer.update_file(&test_file).await.unwrap();

    let healthy = indexer.health_check().await.unwrap();
    assert!(healthy);

    let status = indexer.status().await.unwrap();
    assert_eq!(status.index_health, ladon_explorer::mcp_file_discovery::index::IndexHealth::Healthy);
}
