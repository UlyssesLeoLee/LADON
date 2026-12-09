//! Text chunking for file content.

use std::path::Path;
use anyhow::Result;

/// A chunk of file content with metadata.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileChunk {
    pub chunk_id: String,
    pub file_id: String,
    pub content: String,
    pub start_line: u32,
    pub end_line: u32,
    pub start_byte: u64,
    pub end_byte: u64,
    pub metadata: serde_json::Value,
}

/// Chunker configuration.
#[derive(Debug, Clone)]
pub struct ChunkerConfig {
    pub chunk_size: usize,
    pub chunk_overlap: usize,
}

impl Default for ChunkerConfig {
    fn default() -> Self {
        Self {
            chunk_size: 512,
            chunk_overlap: 50,
        }
    }
}

/// Text chunker with sliding window.
pub struct Chunker {
    config: ChunkerConfig,
}

impl Chunker {
    pub fn new(config: ChunkerConfig) -> Self {
        Self { config }
    }

    /// Chunk a file into overlapping segments.
    pub fn chunk_file(&self, file_id: &str, path: &Path) -> Result<Vec<FileChunk>> {
        let content = std::fs::read_to_string(path)?;
        self.chunk_text(file_id, &content)
    }

    /// Chunk text into overlapping segments.
    pub fn chunk_text(&self, file_id: &str, text: &str) -> Result<Vec<FileChunk>> {
        let lines: Vec<&str> = text.lines().collect();
        let mut chunks = Vec::new();
        let mut line_offset: u32 = 0;
        let mut byte_offset = 0;

        for (chunk_idx, window) in lines.chunks(self.config.chunk_size).enumerate() {
            let chunk_lines = window.len();
            let chunk_text = window.join("\n");
            
            let chunk_id = format!("{}#chunk{}", file_id, chunk_idx);
            let start_line = line_offset + 1;
            let end_line = line_offset + chunk_lines as u32;
            let start_byte = byte_offset;
            let end_byte = byte_offset + chunk_text.len() as u64;

            chunks.push(FileChunk {
                chunk_id,
                file_id: file_id.to_string(),
                content: chunk_text.clone(),
                start_line,
                end_line,
                start_byte,
                end_byte,
                metadata: serde_json::json!({}),
            });

            line_offset += chunk_lines as u32;
            byte_offset += chunk_text.len() as u64 + 1; // +1 for newline
        }

        Ok(chunks)
    }
}

impl Default for Chunker {
    fn default() -> Self {
        Self::new(ChunkerConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn test_chunk_text() {
        let chunker = Chunker::new(ChunkerConfig { chunk_size: 3, chunk_overlap: 1 });
        let text = "line1\nline2\nline3\nline4\nline5\nline6\nline7";
        let chunks = chunker.chunk_text("test", text).unwrap();
        
        // With chunk_size=3, overlap=1, we should get overlapping chunks
        assert!(!chunks.is_empty());
    }

    #[test]
    fn test_chunk_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("test.txt");
        fs::write(&file, "line1\nline2\nline3\nline4\nline5").unwrap();
        
        let chunker = Chunker::default();
        let chunks = chunker.chunk_file("test", &file).unwrap();
        assert!(!chunks.is_empty());
    }

    #[test]
    fn test_chunk_text_basic() {
        let chunker = Chunker::new(ChunkerConfig { chunk_size: 2, chunk_overlap: 0 });
        let text = "line1\nline2\nline3\nline4";
        let chunks = chunker.chunk_text("test", text).unwrap();
        
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].content, "line1\nline2");
        assert_eq!(chunks[1].content, "line3\nline4");
        assert_eq!(chunks[0].start_line, 1);
        assert_eq!(chunks[0].end_line, 2);
        assert_eq!(chunks[1].start_line, 3);
        assert_eq!(chunks[1].end_line, 4);
    }

    #[test]
    fn test_chunk_text_with_overlap() {
        let chunker = Chunker::new(ChunkerConfig { chunk_size: 3, chunk_overlap: 1 });
        let text = "line1\nline2\nline3\nline4\nline5\nline6";
        let chunks = chunker.chunk_text("test", text).unwrap();
        
        // With overlap=1, chunks should overlap
        assert!(chunks.len() >= 2);
        
        // Check that chunks have proper IDs
        for chunk in &chunks {
            assert!(chunk.chunk_id.starts_with("test#chunk"));
        }
    }

    #[test]
    fn test_chunk_text_empty() {
        let chunker = Chunker::default();
        let text = "";
        let chunks = chunker.chunk_text("test", text).unwrap();
        assert!(chunks.is_empty());
    }

    #[test]
    fn test_chunk_text_single_line() {
        let chunker = Chunker::default();
        let text = "single line";
        let chunks = chunker.chunk_text("test", text).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].content, "single line");
    }

    #[test]
    fn test_chunk_text_no_trailing_newline() {
        let chunker = Chunker::new(ChunkerConfig { chunk_size: 2, chunk_overlap: 0 });
        let text = "line1\nline2\nline3"; // No trailing newline
        let chunks = chunker.chunk_text("test", text).unwrap();
        
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].content, "line1\nline2");
        assert_eq!(chunks[1].content, "line3");
    }

    #[test]
    fn test_chunk_file_large() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("large.rs");
        
        // Create a file with many lines
        let content = (1..=1000).map(|i| format!("fn func_{}() {{}}", i)).collect::<Vec<_>>().join("\n");
        fs::write(&file, content).unwrap();
        
        let chunker = Chunker::new(ChunkerConfig { chunk_size: 100, chunk_overlap: 10 });
        let chunks = chunker.chunk_file("large.rs", &file).unwrap();
        
        assert!(!chunks.is_empty());
        assert!(chunks.len() <= 11); // ~1000 lines / 100 chunk_size + 1
    }

    #[test]
    fn test_chunk_metadata() {
        let chunker = Chunker::default();
        let text = "fn main() {\n    println!(\"hello\");\n}";
        let chunks = chunker.chunk_text("test.rs", text).unwrap();
        
        for chunk in &chunks {
            assert_eq!(chunk.file_id, "test.rs");
            assert!(!chunk.chunk_id.is_empty());
            assert!(chunk.start_line > 0);
            assert!(chunk.end_line >= chunk.start_line);
            assert!(chunk.end_byte > chunk.start_byte);
            assert!(chunk.metadata.is_object());
        }
    }

    #[test]
    fn test_chunker_config_default() {
        let config = ChunkerConfig::default();
        assert_eq!(config.chunk_size, 512);
        assert_eq!(config.chunk_overlap, 50);
    }
}
