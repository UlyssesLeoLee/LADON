//! Shared types for the mixed-language project.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Configuration for data processing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessingConfig {
    pub batch_size: usize,
    pub parallel_workers: usize,
    pub enable_compression: bool,
    pub custom_options: HashMap<String, String>,
}

impl Default for ProcessingConfig {
    fn default() -> Self {
        Self {
            batch_size: 1000,
            parallel_workers: 4,
            enable_compression: true,
            custom_options: HashMap::new(),
        }
    }
}

/// A single data record for processing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataRecord {
    pub id: String,
    pub source: String,
    pub payload: serde_json::Value,
    pub metadata: HashMap<String, String>,
    pub timestamp: i64,
}

/// Result of a processing operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessingResult {
    pub processed_count: usize,
    pub failed_count: usize,
    pub duration_ms: u64,
    pub errors: Vec<String>,
    pub output_records: Vec<DataRecord>,
}

impl ProcessingResult {
    pub fn success_rate(&self) -> f64 {
        if self.processed_count + self.failed_count == 0 {
            1.0
        } else {
            self.processed_count as f64 / (self.processed_count + self.failed_count) as f64
        }
    }
}