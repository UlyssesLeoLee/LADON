/**
 * Configuration for the file indexer.
 */
class IndexerConfig {
    constructor() {
        this.indexPath = ".ladon/index";
        this.chunkSize = 512;
        this.chunkOverlap = 50;
        this.ignoredPatterns = [
            ".git/**",
            "node_modules/**",
            "dist/**",
            "*.log",
        ];
    }
}

/**
 * A file entry in the index.
 */
class FileEntry {
    constructor(id, path, contentHash, chunkCount, lastModified) {
        this.id = id;
        this.path = path;
        this.contentHash = contentHash;
        this.chunkCount = chunkCount;
        this.lastModified = lastModified;
    }
}

/**
 * Search query parameters.
 */
class SearchQuery {
    constructor(query, mode, topK, filters = {}) {
        this.query = query;
        this.mode = mode; // "semantic", "lexical", "hybrid"
        this.topK = topK;
        this.filters = filters;
    }
}

/**
 * Search result with relevance scores.
 */
class SearchResult {
    constructor(fileId, path, score, semanticScore, lexicalScore, matchedChunks = []) {
        this.fileId = fileId;
        this.path = path;
        this.score = score;
        this.semanticScore = semanticScore;
        this.lexicalScore = lexicalScore;
        this.matchedChunks = matchedChunks;
    }
}

/**
 * Main indexer for file discovery.
 */
class Indexer {
    constructor(config = new IndexerConfig()) {
        this.config = config;
        this.files = new Map();
    }

    _computeFileId(path) {
        return `file-${this._computeHash(path)}`;
    }

    _computeHash(content) {
        let hash = 0;
        for (let i = 0; i < content.length; i++) {
            const char = content.charCodeAt(i);
            hash = ((hash << 5) - hash) + char;
            hash = hash & hash; // Convert to 32bit integer
        }
        return Math.abs(hash).toString(16);
    }

    _chunkContent(content) {
        const lines = content.split('\n');
        const chunks = [];
        for (let i = 0; i < lines.length; i += this.config.chunkSize) {
            chunks.push(lines.slice(i, i + this.config.chunkSize).join('\n'));
        }
        return chunks;
    }

    _computeRelevance(query, entry) {
        const queryLower = query.toLowerCase();
        const pathLower = entry.path.toLowerCase();

        if (pathLower.includes(queryLower)) {
            return 0.9;
        } else if (entry.path.includes(query)) {
            return 0.7;
        }
        return 0.0;
    }

    async indexFile(path, content) {
        const fileId = this._computeFileId(path);
        const contentHash = this._computeHash(content);
        const chunks = this._chunkContent(content);

        const entry = new FileEntry(
            fileId,
            path,
            contentHash,
            chunks.length,
            new Date()
        );

        this.files.set(fileId, entry);
    }

    async search(query) {
        const results = [];

        for (const entry of this.files.values()) {
            if (query.filters.pathPrefix && !entry.path.startsWith(query.filters.pathPrefix)) {
                continue;
            }

            const score = this._computeRelevance(query.query, entry);
            if (score > 0.0) {
                results.push(new SearchResult(
                    entry.id,
                    entry.path,
                    score,
                    score * 0.7,
                    score * 0.3,
                    []
                ));
            }
        }

        results.sort((a, b) => b.score - a.score);
        return results.slice(0, query.topK);
    }
}

// Example usage
async function main() {
    const config = new IndexerConfig();
    const indexer = new Indexer(config);

    // Index some sample files
    await indexer.indexFile("src/main.js", "function main() { console.log('hello world'); }");
    await indexer.indexFile("src/utils.js", "function helper() { return 'utility function'; }");
    await indexer.indexFile("tests/test-main.js", "function testMain() { console.assert(true); }");

    // Search
    const query = new SearchQuery("main", "hybrid", 5, {});
    const results = await indexer.search(query);

    for (const result of results) {
        console.log(`Found: ${result.path} (score: ${result.score})`);
    }
}

if (typeof module !== 'undefined' && module.exports) {
    module.exports = { Indexer, IndexerConfig, SearchQuery, SearchResult, FileEntry };
}

if (typeof require !== 'undefined' && require.main === module) {
    main().catch(console.error);
}
