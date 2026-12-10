//! Core library for mixed-language project.
//! Provides high-performance data processing and shared types.

pub mod processor;
pub mod types;

pub use processor::DataProcessor;
pub use types::{DataRecord, ProcessingConfig, ProcessingResult};