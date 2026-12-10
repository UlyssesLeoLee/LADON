# mcp_file_discovery: Automated System Tests (ST) - Execution Guide

## Overview

This document describes how to run the automated system tests (ST-Auto-01 through ST-Auto-10) for the `mcp_file_discovery` module.

## Prerequisites

- Rust 1.85+ (as specified in `Cargo.toml`)
- ONNX Runtime shared library (for embedding tests with real models)
- Sufficient disk space for test workspaces (~100MB)

## Running System Tests

### Quick Start

```bash
# Run all system tests
cargo test --test st_file_discovery --features test-system

# Run with more verbose output
cargo test --test st_file_discovery --features test-system -- --nocapture

# Run a specific test
cargo test --test st_file_discovery --features test-system st_auto_01_complete_search_pipeline

# Run with multiple threads (default: 4)
cargo test --test st_file_discovery --features test-system -- --test-threads=8
```

### Test Categories

| Test Module | Description | Test Cases |
|-------------|-------------|------------|
| `st_auto_01_full_pipeline` | Complete search pipeline (embed → index → search → rerank) | 1 |
| `st_auto_02_incremental_updates` | Incremental update pipeline: create/modify/delete files | 1 |
| `st_auto_03_reindex_modes` | Reindex modes: full vs incremental vs path-filtered | 1 |
| `st_auto_04_a2a_peer_discovery` | A2A peer discovery and query propagation (mock) | 1 |
| `st_auto_05_health_monitoring` | Health monitoring: corruption detection, auto-rebuild | 1 |
| `st_auto_06_configuration_variants` | Configuration variants: Rust, mixed languages, monorepo | 1 |
| `st_auto_07_error_recovery` | Error recovery: model load failure, network timeout, disk full | 1 |
| `st_auto_08_concurrent_operations` | Concurrent operations: multiple searches while reindexing | 1 |
| `st_auto_09_persistence_roundtrip` | Persistence roundtrip: restart process → indexes load | 1 |
| `st_auto_10_cross_platform_paths` | Cross-platform paths: Windows/Unix, special chars, Unicode | 1 |
| `test_fixtures` | Test fixture generators validation | 3 |
| `mcp_tool_integration` | MCP tool descriptor and result serialization | 2 |
| `stress_tests` | Performance/stress tests (requires `test-system-stress` feature) | 1 |

Total: **15+ test cases**

### Feature Flags

| Feature | Description |
|---------|-------------|
| `test-system` | Enables all ST-Auto tests (default for system tests) |
| `test-system-stress` | Enables additional stress tests with larger datasets |

```bash
# Run with stress tests
cargo test --test st_file_discovery --features test-system,test-system-stress
```

## Test Architecture

### Test Isolation

Each test runs in an isolated temporary directory created with `tempfile::tempdir()`. This ensures:
- No interference between tests
- Clean state for each test
- Automatic cleanup after test completion

### Mock Embedding Provider

The tests use a `MockEmbeddingProvider` that generates deterministic embeddings without requiring ONNX models. This allows tests to run in CI environments without downloading large model files.

```rust
struct MockEmbeddingProvider {
    dimension: usize,
}

impl EmbeddingProvider for MockEmbeddingProvider {
    fn embed(&self, texts: &[String]) -> Result<EmbeddingOutput> {
        // Generates deterministic embeddings based on text content
    }
}
```

### Test Fixtures

The test suite includes generators for realistic codebases:

1. **Rust Project** (`generate_rust_project`): Cargo.toml, lib.rs, models.rs, services.rs, utils.rs, tests/, README.md
2. **Mixed Language** (`generate_mixed_language_project`): Rust + Python + JavaScript files
3. **Large Monorepo** (`generate_large_monorepo`): Configurable number of services with multiple modules each

## CI Integration

The system tests are integrated into CI via `.github/workflows/system-tests.yml`:

- Runs on `push` and `pull_request` to `main` and `dev` branches
- Executes on both Ubuntu and Windows runners
- 5-minute timeout per test case (30-minute job timeout)
- Caches cargo registry and build artifacts
- Uploads test artifacts on failure

### CI Configuration

```yaml
# Key settings
timeout-minutes: 30  # Per job
timeout-minutes: 20  # Per test run
--test-threads=4     # Parallel test execution
```

## Troubleshooting

### Common Issues

| Issue | Solution |
|-------|----------|
| `ort` crate compilation errors | Ensure ONNX Runtime is installed; check `ort` version compatibility |
| `notify` watcher errors | Platform-specific file watching; tests use polling fallback |
| Tests timeout | Increase timeout or reduce test data size |
| Permission errors on Windows | Run with appropriate permissions; avoid protected directories |

### Debugging Tests

```bash
# Run single test with full output
cargo test --test st_file_discovery --features test-system st_auto_01_complete_search_pipeline -- --nocapture

# Run with debug logging
RUST_LOG=debug cargo test --test st_file_discovery --features test-system

# List all available tests
cargo test --test st_file_discovery --features test-system -- --list
```

## Test Data Locations

- Temporary workspaces: Created in system temp directory (auto-cleaned)
- Index files: `{temp_dir}/file_discovery_index/vector/`, `{temp_dir}/file_discovery_index/lexical/`
- Test fixtures: Generated in-memory, written to temp workspace

## Extending Tests

To add a new system test:

1. Create a new module in `tests/st_file_discovery.rs`:
   ```rust
   mod st_auto_XX_new_test {
       use super::*;
       
       #[tokio::test]
       async fn st_auto_XX_test_name() {
           // Test implementation
       }
   }
   ```

2. Follow the naming convention: `ST-Auto-XX` where XX is the next number
3. Use `tempfile::tempdir()` for isolation
4. Use the `MockEmbeddingProvider` for embedding-independent tests
5. Add test to the appropriate category

## Reporting

Test results are reported via standard cargo test output. For CI, results appear in the GitHub Actions workflow logs.

### Key Metrics to Monitor

- Test execution time (should be < 5 minutes per test case)
- Memory usage (should be reasonable for test data sizes)
- Flakiness rate (should be 0% for deterministic tests)

## Related Issues

- ULYS-317: Unit/Integration tests (prerequisite)
- ULYS-306: Manual ST tests (complementary)
- ULYS-320: E2E tests with Playwright (next phase)

## Support

For issues with system tests, check:
1. Cargo and Rust version compatibility
2. ONNX Runtime installation
3. Platform-specific file system behavior
4. Test isolation and cleanup
