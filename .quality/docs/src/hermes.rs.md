# Technical Design: `src/hermes.rs`

Source: `src/hermes.rs`

Source-SHA256: `ffd43f56cde17f1f0e05a205ff4fab77da0a530d55c7d43261b7a80fea47f71a`

## Responsibility

`hermes` implements Hermes CLI discovery, settings persistence, atomic managed-overlay/seed/cwd creation with read-back verification, case-insensitive whitelisted/filtered environment assembly, 4000-char instruction text generation, preflight checks (`1`–`9`, `6a`, `a`, `b`), disclosure checks for `hermes resume`, `ProcessRunner` abstraction, and `ladon hermes doctor | print-config | status` per design section 12.

It contains zero SQL: all persistence reads and session/disclosure writes go through `DocStore`, `Engine`, and `Store`.

## Dependencies

- `crate::doctask_model`: `sha256_hex`, `DocError`, `ErrorCode`, `ActorKind`, `PlanStatus`.
- `crate::doctask_store`: `DocStore`, `AgentSessionRow`, `NewEvent`, `RowWrite`, `StepEvent`.
- `crate::engine::Engine`, `crate::google_oauth::settings_dir`, `crate::winconsole`.
- `serde`, `serde_json`, `chrono`, `rand`, `regex`, `async_trait`.

## Public Contract

- Settings & Paths: `HermesSettings`, `HermesRoute` (`Overlay | Profile | Print`), `HermesTrust` (`Untrusted | Full`), `load_settings`, `save_settings`, `strip_verbatim_prefix`, `workspace_ws8`.
- Launcher discovery & safety: `resolve_launcher`, `check_cmd_arg_safety`.
- Config & Env: `overlay_config_json`, `seed_text`, `instruction_prompt`, `build_hermes_env`, `build_mcp_baseline_env`, `build_hermes_argv`.
- Disclosure & Sessions: `compute_policy_fingerprint`, `check_resume_eligibility`, `ResumeDecision`, `LaunchSummary`.
- Runners & Subcommands: `ProcessRunner` trait, `SystemProcessRunner`, `Presence` trait, `run_doctor`, `run_print_config`, `run_status`, `launch_hermes`, `run_hermes_cmd`.

## Behaviour Notes

- MCP self-check (preflight 7, also used by `doctor`): `self_check_mcp_serve` runs `ladon mcp-serve` with the clean baseline environment, sends `initialize`, `tools/list` and a `doc_file_find` read call, and hands the reply lines to `evaluate_self_check`. The check fails (`E_INTERNAL`) when fewer than three replies arrive, when `tools/list` lists no tools or fewer than `doctask_mcp::TOOL_COUNT` (14), when the read call is a JSON-RPC `error`, and when the read call's tool result signals failure: `isError` true, or an envelope (`content[0].text`) whose `ok` is not `true` (a refusal such as `E_POLICY_DENIED`, or `E_INTERNAL`). The failure message names the envelope code.
- Session end: once `dt.session.started` is committed, the session is always ended. When `ProcessRunner::run_interactive` fails (Hermes could not be started), the console mode is restored, `end_session_after_spawn_error` updates `doc_agent_sessions` with `ended_at`, the end policy fingerprint and a NULL `exit_code`, and commits `dt.session.ended` with payload `{"launch_id","hermes_slug","exit_code":null,"outcome":"spawn_error","policy_fp"}`; the start error is then returned, also when this end write itself fails. The error text is not stored in the hash-chained event. A normal exit writes the exit code as before.
