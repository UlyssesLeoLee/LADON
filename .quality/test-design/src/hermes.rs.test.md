# Test Design: `src/hermes.rs`

Source: `src/hermes.rs`

Source-SHA256: `ffd43f56cde17f1f0e05a205ff4fab77da0a530d55c7d43261b7a80fea47f71a`

## Test Strategy

Unit tests inside `src/hermes.rs` (`UT-159`, `UT-160`) verify overlay JSON snapshots (with and without `--global-ignore`), argv assembly across routes and `resume`, case-insensitive env whitelist/denylist filtering (including `Path`, `SystemRoot`, `ProgramFiles(x86)` preservation and `Ladon_Archive_Key_Hex` / pre-set `HERMES_MANAGED_DIR` rejection), `.cmd` character safety, verbatim prefix stripping, and `instruction_prompt` regex scanning against Hermes `threat_patterns` (`<= 4000` chars).

Integration tests in `tests/it_hermes_launch.rs` (`IT-065`, `IT-071`, `TC-975`–`TC-984`) use a two-layer `.cmd` -> `powershell -File` fake launcher on Windows and a recording `ProcessRunner` + real `mcp-serve` self-check to test `doctor`, `print-config`, `status`, session registration, directory cleanup, and all 4 `hermes resume` disclosure-check failure causes vs clean resume.

## Test Cases

| Case ID | Input / Setup | Expected Outcome | Test Location |
|---|---|---|---|
| TC-975 (UT-159) | `overlay_config_json` with/without `--global-ignore`; read-back mismatch failure | Exact JSON keys (`protocol: "legacy"`, `tool_search: off`, timeouts 120/60/20/30, caps false); read-back mismatch aborts | `src/hermes.rs::tests::tc975_overlay_json_snapshot_and_readback` |
| TC-976 (UT-159) | Mixed-case process env (`Path`, `SystemRoot`, `ProgramFiles(x86)`, `Ladon_Archive_Key_Hex`, `LIMBO_X`, `HERMES_YOLO_MODE`, `HERMES_MANAGED_DIR`) | Allowed keys retain original casing; `LADON_*`/`LIMBO_*` and forbidden `HERMES_*` rejected even when in passthrough; pre-set `HERMES_MANAGED_DIR` rejected | `src/hermes.rs::tests::tc976_env_whitelist_and_denylist_casing` |
| TC-977 (UT-159) | `build_hermes_argv` for `Overlay`/`Profile`, new vs `resume`, focus task, `--no-seed`; `.cmd` metacharacters (`% ^ & \| < > "` & non-ASCII); `strip_verbatim_prefix` | Argv discrete and omits forbidden flags; `.cmd` metacharacters rejected; verbatim `\\?\` / `\\?\UNC\` stripped cleanly | `src/hermes.rs::tests::tc977_argv_cmd_safety_and_prefix_strip` |
| TC-978 (UT-160) | `instruction_prompt()` character count & regex matchers covering Hermes `threat_patterns` | Length `<= 4000` chars; zero threat-pattern hits; zero ZWNJ/ZWSP/bidi chars; stable SHA-256 | `src/hermes.rs::tests::tc978_instruction_prompt_threat_scan` |
| TC-979 (IT-065) | Two-layer `.cmd` + `powershell -File` fake launcher on Windows | Env vars (`HERMES_MANAGED_DIR`, `HERMES_EPHEMERAL_SYSTEM_PROMPT`), argv, and exit code survive cmd -> pwsh; `LADON_*` absent | `tests/it_hermes_launch.rs::tc979_two_layer_cmd_launcher` |
| TC-980 (IT-065) | Full launch flow with recording `ProcessRunner` + real `ladon.exe mcp-serve` self-check + launch dir cleanup | Preflight 1–9 pass; self-check succeeds `< 2s`; session start/end & counts recorded; launch dir removed after exit | `tests/it_hermes_launch.rs::tc980_launch_preflight_selfcheck_and_cleanup` |
| TC-981 (IT-065) | `doctor` (pass & fail), `print-config` (no disk write), `status` (unended session detection + counts) | `doctor` exits 0/4; `print-config` writes 0 files; `status` reports counts & unended session | `tests/it_hermes_launch.rs::tc981_doctor_print_config_and_status` |
| TC-982 (IT-071) | `hermes resume` when root `.LADONignore` changed, sensitive flag changed, copy placed in nested excluded folder, or previous session has no `ended_at` | All 4 cases refuse resume, start new session slug, and explain why | `tests/it_hermes_launch.rs::tc982_resume_disclosure_refusal_cases` |
| TC-983 (IT-071) | `hermes resume` when disclosures, policy, sensitivity, and end record are all unchanged | Resumes previous `hermes_slug` cleanly | `tests/it_hermes_launch.rs::tc983_resume_clean_when_unchanged` |
| TC-984 (UT-159) | PATH x PATHEXT multi-candidate discovery vs single candidate vs explicit `LADON_HERMES_EXE` | Single returns Unique; multiple returns Ambiguous without guessing | `tests/it_hermes_launch.rs::tc984_launcher_resolution` |
| UT (self-check) | `evaluate_self_check` on synthetic reply lines: 14 tools with an `ok` read; 0 and 13 tools; a refusal envelope `E_POLICY_DENIED`; `E_INTERNAL` with `isError`; an `ok` envelope with `isError`; a JSON-RPC error; only two lines | The first returns 14; every other case fails, a short list with `工具数不足`, the refusal and internal cases naming their code | `src/hermes.rs::tests::self_check_rejects_failed_results_and_short_tool_lists` |
| IT (spawn failure) | `launch_hermes` with `yes`, the real `mcp-serve` self-check and a `ProcessRunner` whose `run_interactive` fails | The start error is returned; the single session row has `ended_at` set and `exit_code` NULL; one `dt.session.ended` event for the launch with `outcome` `spawn_error` and a null `exit_code` | `tests/it_hermes_launch.rs::launch_spawn_failure_still_ends_the_session` |
