//! LADON Explorer core. Real local history/archiving services, future UI adapters.
pub mod archive;
pub mod crypto;
pub mod diff;
pub mod engine;
pub mod entry;
pub mod model;
pub mod nema;
pub mod policy;
pub mod provider;
pub mod google_oauth;
pub mod google_agent;
pub mod search;
pub mod store;
pub mod tagging;
pub mod workspace;
pub mod queue;

pub mod shell;
pub mod auth;
pub mod agent_api;

// V1.3 additions: verified archival journal, deterministic policies, adaptive layout, grounded suggestions.
pub mod storage_rules;
pub mod app_settings;
pub mod folder_policy;
pub mod cloud_view;
pub mod updater;
pub mod cloud_journal;
pub mod ui_layout;
pub mod emergence;

// Document-task pure model: states, transitions, errors, hashes, limits, scheduling.
pub mod doctask_model;

// Document-task pure clause layer: outline, clause numbers, anchor classification, byte-level splice.
pub mod doctask_outline;

// Document-task persistence: immediate transactions, counters, governance chain, legacy backfill.
pub mod doctask_store;

// Document-task service core: caller, transfer gate, agent view, baselines, annotations, tasks.
pub mod doctask_service;

// Document-task workflow: transitions, approvals, proposals, dependencies, links, evidence,
// quotas, inbox, schedule and verification.
pub mod doctask_flow;

// Document-task reconciliation: anchor review against the latest version, owner decisions on
// moved anchors, and file-move lineage.
pub mod doctask_reconcile;

// Document-task rendering: message catalogues, display width, tables, screens and error text.
pub mod doctask_render;

// Document-task export: audit report in Markdown and JSON, and the .NEMA traceability graph.
pub mod doctask_report;

// Document-task one-shot command layer: the `ladon doc` tree, confirmations, output and exit codes.
pub mod doctask_cli;

// MCP protocol layer: JSON-RPC line handling, lifecycle methods, version negotiation, the
// ToolHost seam and bounded line reading. It performs no I/O of its own.
pub mod mcp;

// Document-task MCP tools: the fourteen tools of `ladon mcp-serve`, argument rules, disclosure
// records, the panic guard and the stdio serve loop.
pub mod doctask_mcp;

// Edit plans: target verification, byte-level section splicing, diff preview, safe apply (A1-A4),
// and crash recovery (`doc recover`).
pub mod doctask_plan;

// Windows console FFI: console mode save/restore, VT/UTF-8 setup, Ctrl+C gate, kill-on-close job,
// and real-console detection (`GetConsoleMode`). Non-Windows compiles as no-op stubs.
pub mod winconsole;

// Hermes CLI launcher, preflight checks, managed overlay generation, and session tracking.
pub mod hermes;

// File discovery: hybrid semantic+lexical search, HNSW vector index, BM25 lexical index,
// ONNX embeddings, cross-encoder reranking, A2A protocol, and MCP tools.
#[cfg(feature = "onnx")]
pub mod mcp_file_discovery;

// File discovery MCP server: JSON-RPC 2.0 over stdio with the 7 file discovery tools.
#[cfg(feature = "onnx")]
pub mod mcp_file_discovery_mcp;

// Interactive and scripted `ladon console`: shared command registry, aliases, inbox, Hermes
// handoff, and startup reconciliation; holds no database handle across prompt waits.
pub mod console;
