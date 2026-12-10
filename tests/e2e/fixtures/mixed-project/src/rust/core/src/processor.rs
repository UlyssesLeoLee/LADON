//! Data processing logic for the mixed-language project.

use crate::types::{DataRecord, ProcessingConfig, ProcessingResult};
use anyhow::Result;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// High-performance data processor with configurable parallelism.
pub struct DataProcessor {
    config: ProcessingConfig,
    semaphore: Arc<Semaphore>,
}

impl DataProcessor {
    /// Create a new data processor with the given configuration.
    pub fn new(config: ProcessingConfig) -> Self {
        let workers = config.parallel_workers.max(1);
        Self {
            config,
            semaphore: Arc::new(Semaphore::new(workers)),
        }
    }

    /// Process a batch of records asynchronously.
    pub async fn process_batch(&self, records: Vec<DataRecord>) -> Result<ProcessingResult> {
        let start = std::time::Instant::now();
        let mut results = Vec::new();
        let mut errors = Vec::new();
        let mut processed = 0;
        let mut failed = 0;

        // Process in chunks based on batch_size
        for chunk in records.chunks(self.config.batch_size) {
            let permits = self.semaphore.acquire_many(chunk.len() as u32).await?;

            let mut chunk_results = Vec::new();
            for record in chunk {
                match self.process_record(record).await {
                    Ok(processed_record) => {
                        chunk_results.push(processed_record);
                        processed += 1;
                    }
                    Err(e) => {
                        errors.push(format!("Record {}: {}", record.id, e));
                        failed += 1;
                    }
                }
            }
            results.extend(chunk_results);
            drop(permits);
        }

        Ok(ProcessingResult {
            processed_count: processed,
            failed_count: failed,
            duration_ms: start.elapsed().as_millis() as u64,
            errors,
            output_records: results,
        })
    }

    /// Process a single record.
    async fn process_record(&self, record: &DataRecord) -> Result<DataRecord> {
        // Simulate processing work
        tokio::time::sleep(tokio::time::Duration::from_millis(1)).await;

        let mut processed = record.clone();
        processed.metadata.insert("processed".to_string(), "true".to_string());
        processed.metadata.insert(
            "processor_version".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
        );

        // Transform payload based on source
        if let serde_json::Value::Object(ref mut map) = processed.payload {
            map.insert(
                "enriched".to_string(),
                serde_json::Value::Bool(true),
            );
        }

        Ok(processed)
    }

    /// Get the current configuration.
    pub fn config(&self) -> &ProcessingConfig {
        &self.config
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DataRecord, ProcessingConfig};
    use std::collections::HashMap;

    fn sample_record(id: &str) -> DataRecord {
        DataRecord {
            id: id.to_string(),
            source: "test".to_string(),
            payload: serde_json::json!({"value": 42}),
            metadata: HashMap::new(),
            timestamp: 1234567890,
        }
    }

    #[tokio::test]
    async fn test_process_single_record() {
        let processor = DataProcessor::new(ProcessingConfig::default());
        let record = sample_record("test-1");

        let result = processor.process_batch(vec![record]).await.unwrap();

        assert_eq!(result.processed_count, 1);
        assert_eq!(result.failed_count, 0);
        assert_eq!(result.output_records.len(), 1);
        assert!(result.output_records[0].metadata.contains_key("processed"));
    }

    #[tokio::test]
    async fn test_process_multiple_records() {
        let processor = DataProcessor::new(ProcessingConfig {
            batch_size: 2,
            parallel_workers: 2,
            ..Default::default()
        });

        let records = vec![
            sample_record("test-1"),
            sample_record("test-2"),
            sample_record("test-3"),
        ];

        let result = processor.process_batch(records).await.unwrap();

        assert_eq!(result.processed_count, 3);
        assert_eq!(result.failed_count, 0);
        assert_eq!(result.output_records.len(), 3);
    }

    #[tokio::test]
    async fn test_success_rate() {
        let mut result = ProcessingResult {
            processed_count: 8,
            failed_count: 2,
            duration_ms: 100,
            errors: vec![],
            output_records: vec![],
        };

        assert!((result.success_rate() - 0.8).abs() < f64::EPSILON);

        result.processed_count = 0;
        result.failed_count = 0;
        assert!((result.success_rate() - 1.0).abs() < f64::EPSILON);
    }
}