# Technical Design: `src/doctask_plan.rs`

Source: `src/doctask_plan.rs`

Source-SHA256: `ea14bbd5553492f450edf50f80ce49738b951cf0d69025dd4e1f72a92df891f0`

## Responsibility

`doctask_plan` implements controlled plan preparation, diff preview, safe apply (A1–A4), and crash recovery (`doc recover`) for document tasks per detailed design section 8 (8.1–8.5).

It owns no SQL; every metadata read/write goes through `DocStore` and `Engine`. All filesystem mutations during application delegate to `Engine::commit_text` / `Engine::commit_text_with_hook`, sharing private move/digest/rollback primitives with `Engine::restore`.

## Dependencies

- `crate::engine::{Engine, CommitHooks}`: `store`, `root`, `load_version`, `capture`, `commit_text_with_hook`, `place_from_stage`, `verify_commit_target`.
- `crate::doctask_flow::{EditPlanSupport, EditSubject}`: trait implementation attached to `DocFlow::with_edit_support` in CLI and MCP layers.
- `crate::doctask_store::{DocStore, PlanDetail, EvidenceDetail, ApprovalDetail, RowWrite, StepEvent}`: reading extended plan/approval/evidence metadata and committing atomic A1/A4/abort/conflict steps.
- `crate::doctask_reconcile::reconcile_decision`: decision-time anchor check in A1.
- `crate::doctask_outline::{outline, resolve, replace_clause, insert_after_clause}`: byte-exact clause splicing.
- `crate::doctask_model`: `ErrorCode`, `DocError`, `ActorKind`, `AnchorState`, `BaselineCheck` semantics, `EditKind`, `EvidenceKind`, `EvidenceResult`, `EvidenceSource`, `PlanStatus`, `Principal`, `Risk`, `TaskState`, `check_plan_target`, `normalize_new_text`, `parse_section_selector`, `sha256_hex`.
- `crate::doctask_render::{ApprovalScreen, BaselineCheck}`.
- `similar::TextDiff`: unified diff computation over `expected_version_id` bytes and spliced result bytes.

## Public Contract

### `DocEditSupport`

Implements `doctask_flow::EditPlanSupport`:

- Refuses `.ladon` or `.git` path components and `..` traversal with `E_INVALID_ARG`.
- Resolves `target` latest version (`E_NOT_FOUND` / `E_STALE_PLAN`), loads CAS bytes, verifies SHA-256 matches ledger `content_hash`, checks live disk file matches ledger hash (`E_FILE_MISSING` / `E_FILE_CHANGED`), runs `check_plan_target(ext, &bytes)`, resolves `section`, splices via `replace_clause` or `insert_after_clause`, and returns `EditSubject`.

### Preview & Approval Screen

- `splice_bytes(bytes, rel_path, section, kind, new_text) -> Result<Vec<u8>>`
- `preview_plan_diff(engine, plan, rel_path) -> Result<DiffPreview>`: loads `expected_version_id` from CAS, checks `sha256_hex == plan.expected_hash` (otherwise `E_STALE_PLAN`), re-splices, checks `result_hash`, computes `similar` unified diff lines and added/removed counts.
- `apply_unified_patch(base, patch) -> Result<Vec<u8>>`: applies a unified diff string back onto `base` bytes, preserving line endings and missing trailing newlines, used to verify visual diff faithfulness.
- `build_approval_screen(engine, ds, caller, task, plan) -> Result<ApprovalScreen>`: fills all `ApprovalScreen` fields, computes `BaselineCheck` between active baseline version clause `full_hash` and `expected_version_id` clause `full_hash`, lists other `approved`/`applying` plans on the same `target_file_id`.

### Controlled Apply (A1–A4)

- `applicable_plan(plan_details: Vec<PlanDetail>, task_id) -> Result<PlanDetail>`: the single source of the plan checks of applying. It selects the task's latest plan and refuses a missing one (`E_NOT_FOUND`), an analysis-only one (`E_INVALID_ARG`), an `applying` one (`E_TRANSITION_DENIED`, recover first) and any other non-`approved` one (`E_TRANSITION_DENIED`). `apply_plan_with_hook` (step 2) and the console preview of `doc apply` (`doctask_cli`) both call it.
- `apply_plan(engine, caller, handle, expected_plan_hash) -> Result<ApplyResult>`
- `apply_plan_with_hook(engine, caller, handle, expected_plan_hash, hooks: &dyn ApplyHooks) -> Result<ApplyResult>`
  1. Human-only check (`E_HUMAN_ONLY`); task exists (`E_NOT_FOUND`), adopted, status `working` (`E_TRANSITION_DENIED`).
  2. Decision-time anchor reconciliation (`reconcile_decision`); re-check anchor settled (`E_ANCHOR_BROKEN`), latest plan is approved edit plan via `applicable_plan` (`E_NOT_FOUND` / `E_INVALID_ARG` / `E_TRANSITION_DENIED`), plan hash matches `expected_plan_hash` when given (`E_STALE_SUBJECT`).
  3. Pre-check ledger `latest_version(&plan.target_file_id) == plan.expected_version_id` (else `E_STALE_PLAN`) and validate target path containment + Windows reparse-point absence BEFORE A1 so stale second writers or junctions leave state untouched.
  4. **A1**: CAS transition `approved -> applying` + `dt.commit.started` carrying deterministic `.ladon/stage/<plan_id>.stage` and `.ladon/stage/<plan_id>.backup`.
  5. **A2**: Reload CAS `expected_version_id`, re-compute spliced bytes & check `result_hash`, digest live disk file & check `expected_hash`. Any mismatch transitions plan `applying -> conflicted` (`dt.commit.conflicted`) and returns `E_CONFLICT`.
  6. **A3**: Format ledger reason `[<handle>] 方案<plan_no> 批准人 <approver>: <summary_120>` and call `Engine::commit_text_with_hook`.
  7. **A4**: Resolve `applied_version_id` & `ledger_event_id` (if `capture` returned `unchanged`, look up latest version of `target_file_id` with `content_hash == result_hash` and `number > expected_version_no`, recording its actual `actor`/`reason`, or `E_INTERNAL` leaving plan `applying`). Commit `applying -> applied`, `applied_version_id`, `commit` evidence (and `agent_change` evidence when plan was submitted by agent), and `dt.commit.applied`. Clean `.ladon/stage/<plan_id>.{stage,backup}`.

### Crash Recovery (`doc recover`)

- `inspect_applying(engine, ds) -> Result<Vec<RecoverItem>>`
- `recover_plans(engine, caller) -> Result<Vec<RecoverOutcome>>`
  Handles every `applying` plan according to design 8.4:
  1. Live hash == `expected_hash`: abort to `approved` (`dt.commit.aborted`), clean stage/backup.
  2. Live missing, backup hash == `expected_hash`: restore backup via `place_from_stage`, capture as `doctask-recover` if ledger `deleted`, abort to `approved` (`dt.commit.aborted`).
  3. Live hash == `result_hash`, ledger already holds matching new version: complete A4 without capture (`dt.commit.applied`).
  4. Live hash == `result_hash`, ledger lacks matching new version: run `Engine::capture` (`doctask-apply`), complete A4 (`dt.commit.applied`).
  5. Otherwise (third live content, missing live and missing/corrupt backup): mark `conflicted` (`dt.commit.conflicted`), preserve disk and backup untouched.
