## E2E Tests with Playwright for mcp_file_discovery - Completed

### Deliverables Created

#### 1. Playwright Test Infrastructure (`tests/e2e/`)
- **`playwright.config.ts`** - Multi-browser configuration (Chromium, Firefox, WebKit, Edge) with 10-min timeout, trace/screenshot/video on failure
- **`global-setup.ts`** - Auto-starts MCP server, builds ladon binary, creates temp workspace with fixtures
- **`global-teardown.ts`** - Stops MCP server, cleans up temp workspace
- **`package.json`** / **`tsconfig.json`** - Node.js/TypeScript project config
- **`README.md`** - Complete documentation for running tests locally and in CI

#### 2. E2E Test Suite (`tests/e2e/file_discovery.spec.ts`)
**14+ test cases covering:**

**MCP Server Tests (E2E-MCP-01 to E2E-MCP-08):**
- ✅ E2E-MCP-01: List tools - verify all 7 tools registered
- ✅ E2E-MCP-02: `file_discovery_search` - query returns results with scores
- ✅ E2E-MCP-03: `file_discovery_similar` - by file_id and by content
- ✅ E2E-MCP-04: `file_discovery_rerank` - rerank search results
- ✅ E2E-MCP-05: `file_discovery_reindex` - full and incremental modes
- ✅ E2E-MCP-06: `file_discovery_index_status` - health, stats, pending
- ✅ E2E-MCP-07: `file_discovery_a2a_query` - mock peer responses
- ✅ E2E-MCP-08: `file_discovery_a2a_advertise` - capability announcement

**CLI Tests (E2E-CLI-01 to E2E-CLI-06):**
- ✅ E2E-CLI-01: `ladon file-discovery search "query" --mode hybrid --top-k 10`
- ✅ E2E-CLI-02: `ladon file-discovery similar --file-id path/to/file.rs`
- ✅ E2E-CLI-03: `ladon file-discovery reindex --mode full --json`
- ✅ E2E-CLI-04: `ladon file-discovery reindex --mode incremental --paths src/`
- ✅ E2E-CLI-05: `ladon file-discovery status --json`
- ✅ E2E-CLI-06: `ladon mcp-file-discovery-serve` starts and accepts connections

**Additional Test Suites:**
- Search mode variations (semantic, lexical, hybrid)
- Filter functionality (path_prefix, file_types, size ranges)
- Error handling (invalid tools, missing args, CLI errors)
- Performance/stress (concurrent searches, large result sets)
- Fixture validation

#### 3. Test Fixtures (`tests/e2e/fixtures/`)
- **`rust-project/`** - Cargo workspace with models, services, utils, tests
- **`python-project/`** - PyPI package with FastAPI, Pydantic, services, tests
- **`mixed-project/`** - Polyglot project (Rust core/cli, Python API, TypeScript/Vue frontend)

#### 4. CI Integration (`.github/workflows/e2e-tests.yml`)
- Matrix: Ubuntu (Chromium/Firefox), Windows (Chromium/Edge), macOS (Chromium/WebKit)
- Caches cargo dependencies and npm packages
- 15-min timeout per job, artifacts on failure (traces, reports, JUnit XML)
- Runs on push/PR to main

### Running Tests Locally
```bash
cd tests/e2e
npm ci && npx playwright install --with-deps
cd ../..
cargo build --release --bin ladon
cd tests/e2e
npm test              # All browsers
npx playwright test --project=chromium  # Single browser
```

### Dependencies
- Requires: ULYS-316 (CLI & MCP server), ULYS-319 (system tests) ✓
- Blocks: Release readiness

All deliverables from the issue specification have been implemented.