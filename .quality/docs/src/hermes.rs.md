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
