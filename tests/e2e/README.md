# E2E Tests for mcp_file_discovery

This directory contains end-to-end tests for the `mcp_file_discovery` system using Playwright.

## Test Structure

```
tests/e2e/
├── package.json              # Node.js dependencies
├── tsconfig.json             # TypeScript configuration
├── playwright.config.ts      # Playwright configuration
├── global-setup.ts           # Global test setup (starts MCP server, builds ladon)
├── global-teardown.ts        # Global test teardown (stops MCP server, cleans up)
├── file_discovery.spec.ts    # Main test file (14+ test cases)
├── fixtures/                 # Test fixtures (sample projects)
│   ├── rust-project/         # Sample Rust project
│   ├── python-project/       # Sample Python project
│   └── mixed-project/        # Mixed-language project (Rust + Python + JS)
└── playwright-report/        # HTML test reports (generated)
```

## Test Categories

### MCP Server Tests (E2E-MCP-01 to E2E-MCP-08)

| Test ID | Description |
|---------|-------------|
| E2E-MCP-01 | List tools - verify all 7 tools registered |
| E2E-MCP-02 | `file_discovery_search` - query returns results with scores |
| E2E-MCP-03 | `file_discovery_similar` - by file_id and by content |
| E2E-MCP-04 | `file_discovery_rerank` - rerank search results |
| E2E-MCP-05 | `file_discovery_reindex` - full and incremental modes |
| E2E-MCP-06 | `file_discovery_index_status` - health, stats, pending |
| E2E-MCP-07 | `file_discovery_a2a_query` - mock peer responses |
| E2E-MCP-08 | `file_discovery_a2a_advertise` - capability announcement |

### CLI Tests (E2E-CLI-01 to E2E-CLI-06)

| Test ID | Description |
|---------|-------------|
| E2E-CLI-01 | `ladon file-discovery search "query" --mode hybrid --top-k 10` |
| E2E-CLI-02 | `ladon file-discovery similar --file-id path/to/file.rs` |
| E2E-CLI-03 | `ladon file-discovery reindex --mode full --json` |
| E2E-CLI-04 | `ladon file-discovery reindex --mode incremental --paths src/` |
| E2E-CLI-05 | `ladon file-discovery status --json` |
| E2E-CLI-06 | `ladon mcp-file-discovery-serve` starts and accepts connections |

### Additional Test Suites

- **Search Mode Variations**: Tests semantic, lexical, and hybrid search modes
- **Filter Functionality**: Tests path_prefix, file_types, size filters
- **Error Handling**: Tests invalid tool names, missing arguments, CLI errors
- **Performance/Stress**: Concurrent searches, large result sets
- **Fixture Validation**: Verifies test fixtures exist

## Prerequisites

1. **Rust toolchain** (stable) - for building `ladon` binary
2. **Node.js 20+** - for Playwright
3. **Playwright browsers** - Chromium, Firefox, WebKit (installed via `npx playwright install`)

## Running Tests Locally

### Quick Start

```bash
# From repository root
cd tests/e2e

# Install dependencies (first time only)
npm ci
npx playwright install --with-deps

# Build ladon binary (from repo root)
cd ../..
cargo build --release --bin ladon

# Run all tests
cd tests/e2e
npm test

# Run with headed browser (visible)
npm run test:headed

# Run specific browser
npx playwright test --project=chromium

# Run specific test
npx playwright test -g "E2E-MCP-01"

# Debug mode
npm run test:debug
```

### Environment Variables

| Variable | Description | Default |
|----------|-------------|---------|
| `LADON_E2E_WORKSPACE` | Test workspace path | Auto-created temp dir |
| `LADON_E2E_LADON_BIN` | Path to ladon binary | Auto-detected |

### CI Configuration

The GitHub Actions workflow (`.github/workflows/e2e-tests.yml`) runs tests on:

| OS | Browsers |
|----|----------|
| Ubuntu | Chromium, Firefox |
| Windows | Chromium, Edge |
| macOS | Chromium, WebKit |

Each test has a **10-minute timeout**. Artifacts (traces, screenshots, reports) are uploaded on failure.

## Test Fixtures

Three sample projects provide realistic codebases for testing:

1. **rust-project** - Cargo workspace with models, services, utils
2. **python-project** - PyPI package with FastAPI, Pydantic models
3. **mixed-project** - Polyglot project (Rust + Python + TypeScript/Vue)

Fixtures are copied to a temporary workspace for each test run to ensure isolation.

## Writing New Tests

Add tests to `file_discovery.spec.ts` following the existing patterns:

```typescript
test('E2E-MCP-XX: descriptive name', async () => {
  const response = await sendMcpRequest({
    method: 'tools/call',
    params: {
      name: 'file_discovery_tool_name',
      arguments: { /* ... */ },
    },
  });

  const content = JSON.parse(response.result.content[0].text);
  expect(content.results).toBeDefined();
  // ... assertions
});
```

For CLI tests:

```typescript
test('E2E-CLI-XX: descriptive name', async () => {
  const result = await runLadonCommand([
    'file-discovery',
    'command',
    '--args', 'values',
    '--json',
  ]);

  expect(result.code).toBe(0);
  const output = JSON.parse(result.stdout);
  expect(output.field).toBeDefined();
});
```

## Troubleshooting

### MCP Server Not Starting

1. Ensure `ladon` binary is built: `cargo build --release --bin ladon`
2. Check `LADON_E2E_LADON_BIN` points to correct binary
3. Verify workspace path exists and has fixtures

### Playwright Browser Issues

```bash
# Reinstall browsers
npx playwright install --with-deps

# Check installed browsers
npx playwright install --dry-run
```

### Test Timeouts

- Increase timeout in `playwright.config.ts` if needed
- Check MCP server logs in test output
- Verify fixtures are copied correctly

### Windows-Specific Issues

- Use `cmd.exe` or PowerShell for commands
- Path separators handled automatically by Node.js
- Edge browser used instead of Firefox on Windows

## Test Reports

After running tests:

- **HTML Report**: `npx playwright show-report` (opens in browser)
- **JUnit XML**: `test-results.xml` (for CI integration)
- **JSON Results**: `test-results.json` (for programmatic analysis)
- **Traces**: `test-output/` (on failure, for debugging)

## Dependencies

See `package.json` for Node.js dependencies. Key packages:

- `@playwright/test` - Test runner and browser automation
- `typescript` - TypeScript compiler
- `@types/node` - Node.js type definitions