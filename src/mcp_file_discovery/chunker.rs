use super::config::ChunkerConfig;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chunk {
    pub content: String,
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub chunk_index: usize,
    pub language: Option<String>,
}

pub struct Chunker {
    config: ChunkerConfig,
}

impl Chunker {
    pub fn new(config: ChunkerConfig) -> Self {
        Self { config }
    }

    pub fn chunk_file(&self, file_path: &Path, content: &str) -> Result<Vec<Chunk>> {
        let language = self.detect_language(file_path);
        
        if self.config.use_code_structure && self.is_code_file(&language) {
            self.chunk_by_structure(file_path, content, &language)
        } else {
            self.chunk_sliding_window(file_path, content, &language)
        }
    }

    fn detect_language(&self, file_path: &Path) -> Option<String> {
        file_path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| match ext {
                "rs" => "rust",
                "py" => "python",
                "js" | "ts" | "jsx" | "tsx" => "javascript",
                "java" => "java",
                "cpp" | "cc" | "cxx" | "hpp" | "h" => "cpp",
                "go" => "go",
                "cs" => "csharp",
                "rb" => "ruby",
                "php" => "php",
                "swift" => "swift",
                "kt" => "kotlin",
                "scala" => "scala",
                "md" => "markdown",
                "txt" => "text",
                "json" => "json",
                "yaml" | "yml" => "yaml",
                "toml" => "toml",
                "xml" => "xml",
                "html" => "html",
                "css" => "css",
                "sh" | "bash" => "bash",
                "ps1" => "powershell",
                "sql" => "sql",
                _ => "text",
            })
            .map(String::from)
    }

    fn is_code_file(&self, language: &Option<String>) -> bool {
        matches!(
            language.as_deref(),
            Some("rust" | "python" | "javascript" | "java" | "cpp" | "go" | "csharp" | "ruby" | "php" | "swift" | "kotlin" | "scala")
        )
    }

    fn chunk_by_structure(&self, file_path: &Path, content: &str, language: &Option<String>) -> Result<Vec<Chunk>> {
        let mut chunks = Vec::new();
        let lines: Vec<&str> = content.lines().collect();
        let mut current_chunk = String::new();
        let mut current_start_line = 1;
        let mut current_start_byte = 0;
        let mut chunk_index = 0;
        let mut byte_offset = 0;

        for (line_idx, line) in lines.iter().enumerate() {
            let line_num = line_idx + 1;
            let line_with_newline = format!("{}\n", line);
            
            if current_chunk.len() + line_with_newline.len() > self.config.chunk_size && !current_chunk.is_empty() {
                let chunk = Chunk {
                    content: current_chunk.clone(),
                    file_path: file_path.to_string_lossy().to_string(),
                    start_line: current_start_line,
                    end_line: line_num - 1,
                    start_byte: current_start_byte,
                    end_byte: byte_offset,
                    chunk_index,
                    language: language.clone(),
                };
                chunks.push(chunk);
                
                let overlap_lines = self.get_overlap_lines(&current_chunk);
                let overlap_line_count = overlap_lines.lines().count();
                let overlap_byte_count = overlap_lines.len();
                current_chunk = overlap_lines;
                current_start_line = line_num.saturating_sub(overlap_line_count);
                current_start_byte = byte_offset.saturating_sub(overlap_byte_count);
                chunk_index += 1;
            }
            
            current_chunk.push_str(&line_with_newline);
            byte_offset += line_with_newline.len();
        }

        if !current_chunk.is_empty() {
            let chunk = Chunk {
                content: current_chunk,
                file_path: file_path.to_string_lossy().to_string(),
                start_line: current_start_line,
                end_line: lines.len(),
                start_byte: current_start_byte,
                end_byte: byte_offset,
                chunk_index,
                language: language.clone(),
            };
            chunks.push(chunk);
        }

        Ok(chunks)
    }

    fn get_overlap_lines(&self, chunk: &str) -> String {
        let lines: Vec<&str> = chunk.lines().collect();
        let overlap_count = (self.config.chunk_overlap / 80).max(1).min(lines.len());
        lines[lines.len().saturating_sub(overlap_count)..]
            .join("\n")
            + "\n"
    }

    fn chunk_sliding_window(&self, file_path: &Path, content: &str, language: &Option<String>) -> Result<Vec<Chunk>> {
        let mut chunks = Vec::new();
        let content_bytes = content.as_bytes();
        let mut start = 0;
        let mut chunk_index = 0;
        let lines: Vec<&str> = content.lines().collect();
        let mut line_starts = Vec::new();
        let mut byte_pos = 0;
        
        for line in &lines {
            line_starts.push((byte_pos, line.len()));
            byte_pos += line.len() + 1;
        }

        while start < content_bytes.len() {
            let end = (start + self.config.chunk_size).min(content_bytes.len());
            let chunk_content = String::from_utf8_lossy(&content_bytes[start..end]).to_string();
            
            let start_line = line_starts
                .iter()
                .position(|(pos, _)| *pos >= start)
                .map(|i| i + 1)
                .unwrap_or(1);
            let end_line = line_starts
                .iter()
                .position(|(pos, _)| *pos >= end)
                .map(|i| i + 1)
                .unwrap_or(lines.len());

            let chunk = Chunk {
                content: chunk_content,
                file_path: file_path.to_string_lossy().to_string(),
                start_line,
                end_line,
                start_byte: start,
                end_byte: end,
                chunk_index,
                language: language.clone(),
            };
            chunks.push(chunk);

            if end >= content_bytes.len() {
                break;
            }
            
            start = end.saturating_sub(self.config.chunk_overlap);
            chunk_index += 1;
        }

        Ok(chunks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use std::fs;

    #[test]
    fn test_chunk_sliding_window() {
        let config = ChunkerConfig {
            chunk_size: 100,
            chunk_overlap: 20,
            min_chunk_size: 10,
            use_code_structure: false,
        };
        let chunker = Chunker::new(config);
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        let content = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6\nLine 7\nLine 8\nLine 9\nLine 10\n";
        fs::write(&file_path, content).unwrap();

        let chunks = chunker.chunk_file(&file_path, content).unwrap();
        assert!(!chunks.is_empty());
        assert!(chunks[0].content.contains("Line 1"));
    }

    #[test]
    fn test_detect_language() {
        let config = ChunkerConfig::default();
        let chunker = Chunker::new(config);
        
        assert_eq!(chunker.detect_language(Path::new("test.rs")), Some("rust".to_string()));
        assert_eq!(chunker.detect_language(Path::new("test.py")), Some("python".to_string()));
        assert_eq!(chunker.detect_language(Path::new("test.js")), Some("javascript".to_string()));
        assert_eq!(chunker.detect_language(Path::new("test.md")), Some("markdown".to_string()));
        assert_eq!(chunker.detect_language(Path::new("test.unknown")), Some("text".to_string()));
    }
}