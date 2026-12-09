//! Performance benchmarks for mcp_file_discovery module.
//! Run with: cargo bench --bench file_discovery_benchmarks

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use ladon_explorer::mcp_file_discovery::{
    config::{Config, EmbeddingConfig, IndexConfig, WatcherConfig, RerankerConfig},
    embedding::create_embedding_provider,
    index::{HnswIndex, LexicalIndex, Indexer, FileChunk, IndexFilter},
    search::SearchEngine,
    chunker::{Chunker, ChunkerConfig},
    reranker::create_reranker,
};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::runtime::Runtime;

fn test_config(temp_dir: &TempDir) -> Config {
    Config {
        embedding: EmbeddingConfig {
            model: "local:bge-small-en-v1.5".to_string(),
            dimensions: 384,
            chunk_size: 512,
            chunk_overlap: 50,
            batch_size: 32,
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
            ignored_patterns: vec![],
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

fn generate_test_files(count: usize) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for i in 0..count {
        let content = format!(
            r#"// File {}
fn function_{}() {{
    let x = {};
    let y = {};
    println!("Result: {{}}", x + y);
}}

pub fn public_function_{}(a: i32, b: i32) -> i32 {{
    a * b + {}
}}

mod internal {{
    fn helper_{}() -> String {{
        "helper".to_string()
    }}
}}"#,
            i, i, i * 10, i * 20, i, i, i
        );
        files.push((format!("src/file_{}.rs", i), content));
    }
    files
}

async fn setup_indexer_with_files(file_count: usize) -> (TempDir, Arc<Config>, Indexer) {
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));
    let indexer = Indexer::new(&config).await.unwrap();

    let files = generate_test_files(file_count);
    for (path, content) in &files {
        let full_path = temp_dir.path().join(path);
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full_path, content).unwrap();
    }

    // Index all files
    indexer.reindex("full", vec![]).await.unwrap();

    (temp_dir, config, indexer)
}

fn bench_index_build(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    
    let mut group = c.benchmark_group("index_build");
    
    for file_count in [100, 1000, 5000].iter() {
        group.throughput(Throughput::Elements(*file_count as u64));
        group.bench_with_input(BenchmarkId::from_parameter(file_count), file_count, |b, &file_count| {
            b.to_async(&rt).iter(|| async {
                let (temp_dir, config, indexer) = setup_indexer_with_files(file_count).await;
                
                // Re-index to measure build time
                let result = indexer.reindex("full", vec![]).await.unwrap();
                
                black_box(result.duration_ms);
                black_box(result.total_chunks);
                
                drop(temp_dir);
                drop(config);
                drop(indexer);
            });
        });
    }
    
    group.finish();
}

fn bench_search_latency(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    
    let mut group = c.benchmark_group("search_latency");
    
    for file_count in [100, 1000, 5000].iter() {
        group.throughput(Throughput::Elements(*file_count as u64));
        group.bench_with_input(BenchmarkId::from_parameter(file_count), file_count, |b, &file_count| {
            b.to_async(&rt).iter(|| async {
                let (temp_dir, config, indexer) = setup_indexer_with_files(file_count).await;
                
                let search_engine = SearchEngine::new(&config).await.unwrap();
                search_engine.set_chunk_store(indexer.chunk_store());
                
                let queries = [
                    "function",
                    "public_function",
                    "helper",
                    "println",
                    "Result",
                ];
                
                for query in &queries {
                    let results = search_engine
                        .search(query, "hybrid", 0.7, 10, false, false, serde_json::json!({}))
                        .await
                        .unwrap();
                    black_box(results);
                }
                
                drop(temp_dir);
                drop(config);
                drop(indexer);
                drop(search_engine);
            });
        });
    }
    
    group.finish();
}

fn bench_hnsw_index_operations(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    
    let mut group = c.benchmark_group("hnsw_index_ops");
    
    for chunk_count in [100, 1000, 10000].iter() {
        group.throughput(Throughput::Elements(*chunk_count as u64));
        group.bench_with_input(BenchmarkId::new("add", chunk_count), chunk_count, |b, &chunk_count| {
            b.to_async(&rt).iter(|| async {
                let temp_dir = TempDir::new().unwrap();
                let config = IndexConfig {
                    path: temp_dir.path().to_string_lossy().to_string(),
                    index_type: "hnsw".to_string(),
                    hnsw_m: 16,
                    hnsw_ef_construction: 200,
                    hnsw_ef_search: 50,
                };
                
                let index = HnswIndex::new(&config).await.unwrap();
                
                // Generate chunks
                let chunks: Vec<FileChunk> = (0..chunk_count)
                    .map(|i| FileChunk {
                        chunk_id: format!("file{}#chunk0", i),
                        file_id: format!("file{}", i),
                        content: format!("fn function_{}() {{ let x = {}; }}", i, i),
                        start_line: 1,
                        end_line: 1,
                        start_byte: 0,
                        end_byte: 30,
                        metadata: serde_json::json!({}),
                    })
                    .collect();
                
                index.add(&chunks).await.unwrap();
                
                drop(temp_dir);
                drop(config);
                drop(index);
            });
        });
        
        group.bench_with_input(BenchmarkId::new("search", chunk_count), chunk_count, |b, &chunk_count| {
            b.to_async(&rt).iter(|| async {
                let temp_dir = TempDir::new().unwrap();
                let config = IndexConfig {
                    path: temp_dir.path().to_string_lossy().to_string(),
                    index_type: "hnsw".to_string(),
                    hnsw_m: 16,
                    hnsw_ef_construction: 200,
                    hnsw_ef_search: 50,
                };
                
                let index = HnswIndex::new(&config).await.unwrap();
                
                // Add chunks first
                let chunks: Vec<FileChunk> = (0..chunk_count)
                    .map(|i| FileChunk {
                        chunk_id: format!("file{}#chunk0", i),
                        file_id: format!("file{}", i),
                        content: format!("fn function_{}() {{ let x = {}; }}", i, i),
                        start_line: 1,
                        end_line: 1,
                        start_byte: 0,
                        end_byte: 30,
                        metadata: serde_json::json!({}),
                    })
                    .collect();
                
                index.add(&chunks).await.unwrap();
                
                // Search
                let query_embedding = vec![0.1f32; 384];
                for _ in 0..10 {
                    let results = index.search(&query_embedding, 10, None).await.unwrap();
                    black_box(results);
                }
                
                drop(temp_dir);
                drop(config);
                drop(index);
            });
        });
    }
    
    group.finish();
}

fn bench_lexical_index_operations(c: &mut Criterion) {
    let mut group = c.benchmark_group("lexical_index_ops");
    
    for doc_count in [100, 1000, 10000].iter() {
        group.throughput(Throughput::Elements(*doc_count as u64));
        group.bench_with_input(BenchmarkId::new("add", doc_count), doc_count, |b, &doc_count| {
            b.iter(|| {
                let index = LexicalIndex::new();
                
                for i in 0..doc_count {
                    let content = format!("fn function_{}() {{ let x = {}; let y = {}; }}", i, i * 10, i * 20);
                    index.add(&format!("file{}", i), &content).await.unwrap();
                }
                
                black_box(index);
            });
        });
        
        group.bench_with_input(BenchmarkId::new("search", doc_count), doc_count, |b, &doc_count| {
            b.iter(|| {
                let index = LexicalIndex::new();
                
                for i in 0..doc_count {
                    let content = format!("fn function_{}() {{ let x = {}; let y = {}; }}", i, i * 10, i * 20);
                    index.add(&format!("file{}", i), &content).await.unwrap();
                }
                
                for _ in 0..10 {
                    let results = index.search("function", 10).await.unwrap();
                    black_box(results);
                }
                
                black_box(index);
            });
        });
    }
    
    group.finish();
}

fn bench_embedding_generation(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    
    let mut group = c.benchmark_group("embedding_generation");
    
    for batch_size in [1, 8, 32, 64].iter() {
        group.throughput(Throughput::Elements(*batch_size as u64));
        group.bench_with_input(BenchmarkId::from_parameter(batch_size), batch_size, |b, &batch_size| {
            b.to_async(&rt).iter(|| async {
                let provider = create_embedding_provider(&ladon_explorer::mcp_file_discovery::config::EmbeddingConfig {
                    model: "local:bge-small-en-v1.5".to_string(),
                    dimensions: 384,
                    chunk_size: 512,
                    chunk_overlap: 50,
                    batch_size,
                }).unwrap();
                
                let texts: Vec<String> = (0..batch_size)
                    .map(|i| format!("fn function_{}() {{ let x = {}; }}", i, i))
                    .collect();
                
                let embeddings = provider.embed(&texts).await.unwrap();
                black_box(embeddings);
            });
        });
    }
    
    group.finish();
}

fn bench_chunking(c: &mut Criterion) {
    let mut group = c.benchmark_group("chunking");
    
    for file_size_kb in [1, 10, 100].iter() {
        let content = "fn example() {\n    let x = 1;\n    let y = 2;\n    println!(\"{{}}\", x + y);\n}\n".repeat(file_size_kb * 10);
        
        group.throughput(Throughput::Bytes((content.len() * 100) as u64));
        group.bench_with_input(BenchmarkId::from_parameter(file_size_kb), file_size_kb, |b, _| {
            b.iter(|| {
                let chunker = Chunker::new(ChunkerConfig {
                    chunk_size: 512,
                    chunk_overlap: 50,
                });
                
                let chunks = chunker.chunk_text("test.rs", &content).unwrap();
                black_box(chunks);
            });
        });
    }
    
    group.finish();
}

fn bench_reranking(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    
    let temp_dir = TempDir::new().unwrap();
    let config = Arc::new(test_config(&temp_dir));
    let reranker = create_reranker(&config.reranker).unwrap();
    
    let mut group = c.benchmark_group("reranking");
    
    for candidate_count in [10, 50, 100].iter() {
        group.throughput(Throughput::Elements(*candidate_count as u64));
        group.bench_with_input(BenchmarkId::from_parameter(candidate_count), candidate_count, |b, &candidate_count| {
            b.to_async(&rt).iter(|| async {
                let candidates: Vec<_> = (0..candidate_count)
                    .map(|i| ladon_explorer::mcp_file_discovery::index::RerankCandidate {
                        file_id: format!("file{}", i),
                        path: format!("src/file{}.rs", i),
                        snippet: format!("fn function_{}() {{ let x = {}; }}", i, i),
                    })
                    .collect();
                
                let scores = reranker.rerank("function", &candidates).await.unwrap();
                black_box(scores);
            });
        });
    }
    
    group.finish();
}

fn bench_memory_usage(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    
    let mut group = c.benchmark_group("memory_usage");
    
    for file_count in [1000, 5000, 10000].iter() {
        group.bench_with_input(BenchmarkId::from_parameter(file_count), file_count, |b, &file_count| {
            b.to_async(&rt).iter(|| async {
                let (temp_dir, config, indexer) = setup_indexer_with_files(file_count).await;
                
                let status = indexer.status().await.unwrap();
                black_box(status.index_size_bytes);
                black_box(status.total_chunks);
                
                drop(temp_dir);
                drop(config);
                drop(indexer);
            });
        });
    }
    
    group.finish();
}

criterion_group!(
    benches,
    bench_index_build,
    bench_search_latency,
    bench_hnsw_index_operations,
    bench_lexical_index_operations,
    bench_embedding_generation,
    bench_chunking,
    bench_reranking,
    bench_memory_usage
);
criterion_main!(benches);
