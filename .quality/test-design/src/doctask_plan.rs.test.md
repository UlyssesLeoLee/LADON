# Test Design: `src/doctask_plan.rs`

Source: `src/doctask_plan.rs`

Source-SHA256: `ea14bbd5553492f450edf50f80ce49738b951cf0d69025dd4e1f72a92df891f0`

## Test Strategy

Unit tests in `src/doctask_plan.rs` test pure splicing, unified diff generation and round-trip patch application (LF, CRLF, mixed newlines, UTF-8 BOM, missing trailing newline, `insert_after_section` newline insertion), path validation (`.ladon`, `.git`), and reason truncation.

Integration tests in `tests/it_doctask_plan.rs` test end-to-end plan preparation, CLI `plan new` edit options, `plan show --diff`, `approve`, `apply`, `recover`, `trace`, and exports (`IT-058`, `IT-059`, `TC-960`–`TC-969`).

## Test Cases

| Case ID | Input / Setup | Expected Outcome | Test Location |
|---|---|---|---|
| TC-960 | `replace_section` & `insert_after_section` across LF, CRLF, mixed LF/CRLF, UTF-8 BOM, missing trailing LF; `apply_unified_patch` applied to `expected_version_id` bytes (including file edited between baseline and plan) | Bytes outside edited clause stay byte-identical; `apply_unified_patch` equals spliced result and disk bytes written by `commit_text` byte-for-byte | `src/doctask_plan.rs::tests`, `tests/it_doctask_plan.rs::tc960_splice_and_patch_roundtrip` |
| TC-961 | Edit plan where `new_text` produces identical bytes (`result_hash == expected_hash`), non-UTF-8/NUL/UTF-16 target, `.ladon`/`.git` path, `--text-file` pointing to directory or `CON`/`NUL`/`\\.\` | Refused (`E_INVALID_ARG` / `E_UNSUPPORTED_FILE`); no plan or task transition written | `tests/it_doctask_plan.rs::tc961_rejected_edit_targets` |
| TC-962 | Agent `doc_plan_submit` + human `approve` + `doc apply`: verify ledger `modified` event reason prefix `[T-n] 方案1 批准人 ...`, `commit` + `agent_change` evidence, `trace`, and `export` commits/plan_stats/rollback command | Chain verifies; rollback command `ladon restore <prev> --approve` shown in trace & report; `doc_evidence` links new version and ledger event | `tests/it_doctask_plan.rs::tc962_agent_edit_plan_apply_and_rollback_chain` |
| TC-963 | External edit on disk between `approve` and `doc apply` | `doc apply` refuses with `E_CONFLICT`, writes `dt.commit.conflicted`, moves plan to `conflicted`, leaves task `working`, does not overwrite disk | `tests/it_doctask_plan.rs::tc963_external_edit_conflicts` |
| TC-964 | Agent calls apply; unapproved plan; non-working task; stale plan (ledger advanced before apply or approve) | Refused with `E_HUMAN_ONLY` / `E_TRANSITION_DENIED` / `E_STALE_PLAN`; disk untouched | `tests/it_doctask_plan.rs::tc964_apply_guards_and_stale_plan` |
| TC-965 | Two tasks target same file; both submitted/approved on `v1`, T-1 applies (`v2`), T-2 applies | T-2 fails with `E_STALE_PLAN`, file keeps T-1 bytes | `tests/it_doctask_plan.rs::tc965_second_plan_same_file_is_stale` |
| TC-966 | `capture` returns `unchanged` inside `commit_text` because concurrent `watch` already captured the placed bytes after `place`; and same condition recovered via `doc recover` | A4 resolves latest version matching `result_hash` & records concurrent capture's `actor`/`reason` in `dt.commit.applied`; chain verifies | `tests/it_doctask_plan.rs::tc966_concurrent_capture_unchanged` |
| TC-967 | Windows directory junction component on target path (`cfg(windows)`) | `commit_text` and `doc apply` refuse before moving or modifying any file; `.ladon/stage` clean | `tests/it_doctask_plan.rs::tc967_windows_junction_rejected` |
| TC-968 | `IT-059` crash injection points between every pair of A1, A2, A3 (before backup, before place with concurrent `mark_deleted`, before capture, after capture before A4) + `doc recover` | All 5 recovery branches converge cleanly: old content, restored backup (with `doctask-recover` capture), completed A4 with or without capture, or `conflicted` preserving third content; chain verifies (`verify().ok`) | `tests/it_doctask_plan.rs::tc968_recover_all_branches_and_interruption_points` |
| TC-969 | `doc close --comment` & `doc evidence add --ref` & `plan show --diff` end-to-end | Stored approval comment and evidence `ref` persisted; `plan show --diff` prints unified patch | `tests/it_doctask_plan.rs::tc969_cli_plan_diff_close_comment_and_evidence_ref` |
| UT (apply check) | `applicable_plan` on: plans 1 (rejected) and 2 (approved) of `t1` plus an approved plan 3 of `t2`; no plans; an approved analysis-only plan; an `applying` plan; an approved plan 1 followed by a submitted plan 2 | Plan 2 of `t1` is picked; then `E_NOT_FOUND`; `E_INVALID_ARG` with `只分析方案无需应用到文件`; `E_TRANSITION_DENIED` naming `applying`; `E_TRANSITION_DENIED` naming `approved` (the latest plan decides) | `src/doctask_plan.rs::tests::applicable_plan_is_the_single_apply_check` |

## Acceptance Traceability

| Acceptance item (design 57 §8, §9.2, WBS WP14) | Test cases |
|---|---|
| Controlled apply writes exact spliced bytes with `[T-n]` reason prefix & evidence | TC-962, IT-058 |
| Approval diff applied to expected bytes equals result and disk bytes | TC-960 |
| No-op edit (`result_hash == expected_hash`), non-UTF-8, `.ladon`/`.git`, device `--text-file` rejected | TC-961 |
| External conflict (`E_CONFLICT`) keeps task working & disk intact | TC-963 |
| Two plans writing same file -> second returns `E_STALE_PLAN` | TC-965 |
| Concurrent `watch` `unchanged` capture links right version in A4 & `recover` | TC-966, TC-968 |
| `cfg(windows)` junction component rejected without moving files | TC-967 |
| Interruption injection across A1–A4 + `doc recover` 5 branches | TC-968 (IT-059) |
| `trace` and exports contain commits, stats, and `ladon restore ... --approve` | TC-962, TC-969 |
| 14th MCP tool `doc_plan_submit` | UT-157 (`tc950`), TC-962 |
