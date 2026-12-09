"""Configuration for the file indexer."""
from dataclasses import dataclass, field
from typing import List, Optional
from datetime import datetime
import hashlib


@dataclass
class IndexerConfig:
    index_path: str = ".ladon/index"
    chunk_size: int = 512
    chunk_overlap: int = 50
    ignored_patterns: List[str] = field(default_factory=lambda: [
        ".git/**",
        "__pycache__/**",
        "*.pyc",
        "*.log",
    ])


@dataclass
class FileEntry:
    id: str
    path: str
    content_hash: str
    chunk_count: int
    last_modified: datetime


@dataclass
class SearchQuery:
    query: str
    mode: str  # "semantic", "lexical", "hybrid"
    top_k: int
    filters: "SearchFilters"


@dataclass
class SearchFilters:
    path_prefix: Optional[str] = None
    file_types: Optional[List[str]] = None
    modified_after: Optional[datetime] = None
    modified_before: Optional[datetime] = None


@dataclass
class SearchResult:
    file_id: str
    path: str
    score: float
    semantic_score: float
    lexical_score: float
    matched_chunks: List["MatchedChunk"]


@dataclass
class MatchedChunk:
    chunk_id: str
    text: str
    start_line: int
    end_line: int
    score: float


class Indexer:
    """Main indexer for file discovery."""
    
    def __init__(self, config: IndexerConfig):
        self.config = config
        self.files = {}
    
    def _compute_file_id(self, path: str) -> str:
        return f"file-{self._compute_hash(path)}"
    
    def _compute_hash(self, content: str) -> str:
        return hashlib.sha256(content.encode()).hexdigest()[:16]
    
    def _chunk_content(self, content: str) -> List[str]:
        lines = content.split('\n')
        chunks = []
        for i in range(0, len(lines), self.config.chunk_size):
            chunk = '\n'.join(lines[i:i + self.config.chunk_size])
            chunks.append(chunk)
        return chunks
    
    def _compute_relevance(self, query: str, entry: FileEntry) -> float:
        query_lower = query.lower()
        path_lower = entry.path.lower()
        
        if query_lower in path_lower:
            return 0.9
        elif query in entry.path:
            return 0.7
        return 0.0
    
    async def index_file(self, path: str, content: str):
        file_id = self._compute_file_id(path)
        content_hash = self._compute_hash(content)
        chunks = self._chunk_content(content)
        
        entry = FileEntry(
            id=file_id,
            path=path,
            content_hash=content_hash,
            chunk_count=len(chunks),
            last_modified=datetime.now(),
        )
        
        self.files[file_id] = entry
    
    async def search(self, query: SearchQuery) -> List[SearchResult]:
        results = []
        
        for entry in self.files.values():
            if query.filters.path_prefix and not entry.path.startswith(query.filters.path_prefix):
                continue
            
            score = self._compute_relevance(query.query, entry)
            if score > 0.0:
                results.append(SearchResult(
                    file_id=entry.id,
                    path=entry.path,
                    score=score,
                    semantic_score=score * 0.7,
                    lexical_score=score * 0.3,
                    matched_chunks=[],
                ))
        
        results.sort(key=lambda r: r.score, reverse=True)
        return results[:query.top_k]


# Example usage
async def main():
    config = IndexerConfig()
    indexer = Indexer(config)
    
    # Index some sample files
    await indexer.index_file("src/main.py", "def main():\n    print('hello world')")
    await indexer.index_file("src/utils.py", "def helper():\n    return 'utility function'")
    await indexer.index_file("tests/test_main.py", "def test_main():\n    assert True")
    
    # Search
    query = SearchQuery(
        query="main",
        mode="hybrid",
        top_k=5,
        filters=SearchFilters(),
    )
    
    results = await indexer.search(query)
    
    for result in results:
        print(f"Found: {result.path} (score: {result.score})")


if __name__ == "__main__":
    import asyncio
    asyncio.run(main())
