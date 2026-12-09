mod indexer;

use indexer::{Indexer, IndexerConfig, SearchQuery, SearchMode, SearchFilters};
use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    let config = IndexerConfig::default();
    let mut indexer = Indexer::new(config);
    
    // Index some sample files
    indexer.index_file("src/main.rs", "fn main() { println!(\"hello world\"); }").await?;
    indexer.index_file("src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }").await?;
    indexer.index_file("src/utils.rs", "pub fn helper() -> String { \"utility function\".to_string() }").await?;
    
    // Search
    let query = SearchQuery {
        query: "main".to_string(),
        mode: SearchMode::Hybrid,
        top_k: 5,
        filters: SearchFilters::default(),
    };
    
    let results = indexer.search(&query).await?;
    
    for result in results {
        println!("Found: {} (score: {})", result.path, result.score);
    }
    
    Ok(())
}
