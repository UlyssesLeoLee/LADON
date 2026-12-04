# Technical Design: `src/console.rs`

Source: `src/console.rs`

Source-SHA256: `dfa894b5084559c52c6b2c32ebc18443ab3d7cde60263856ff5028a5dfa954cf`

## Responsibility

`console.rs` implements the interactive and scripted `ladon console` REPL (`WP17`, `WP18`). It owns line tokenization (ASCII quotes, Chinese paired quotes `“…”` / `‘…’`, backslash escapes), Chinese/English command alias resolution anchored in `doctask_cli::DOC_COMMANDS`, contextual `use <file>` / `focus <T-n>` selectors, startup reconciliation & banner rendering (`--open <file>` focuses a file immediately and prints its outline), the interactive inbox review loop (`[a][r][s][m][p][e][w][q]` with shown-hash binding, exact handle confirmation, and agent-only evidence choice guard), `hermes` launch/resume/doctor/config/status delegation via `crate::hermes`, whitelisted console settings (`set`), Ctrl+C handling via `crate::winconsole`, and non-interactive script execution (worst exit code, rejecting human-only commands and interactive `hermes` launch with exit code `5`).

## Dependencies

- `crate::engine::Engine`
- `crate::doctask_service::{DocTaskService, Caller, Shown}`
- `crate::doctask_store::DocStore`
- `crate::doctask_flow::{DocFlow, TaskBrief, EditSubject}`
- `crate::doctask_reconcile::Reconciler`
- `crate::doctask_outline::outline`
- `crate::doctask_plan::DocEditSupport`
- `crate::doctask_model::{ErrorCode, Handle, TaskState, ProposalState, EvidenceSource, SourceKind, parse_task_handle}`
- `crate::doctask_render::{self, Lang, Mode, detect_mode, short_hash, cell}`
- `crate::doctask_cli::{self, DOC_COMMANDS, resolve_console_alias, is_human_only_argv, run_doc, DocIo}`
- `crate::hermes::{self, ConsentPrompt, ConsolePresence, ProcessRunner, LaunchOptions}`
- `crate::winconsole`

## Public Contract

- `ConsoleArgs`: `--lang`, `--hermes`, `--open <FILE>`, `--actor`.
- `Console<'a, R, W>`: constructed with `&'a Engine`, `BufRead` reader, `Write` writer, `&'a dyn ConsolePresence`, `&'a dyn ProcessRunner`, and `ConsoleConfig`; drops database handles between commands.
- `run_console_entry(engine, args) -> Result<i32>` instantiating real stdio (`BufReader<Stdin>`, `Stdout`), `SystemConsolePresence`, and `SystemProcessRunner`.
- `tokenize_line(&str) -> Result<Vec<String>, TokenizeError>`
- `catalog(Lang)` with verified identical Zh/En key sets (`UT-158`).
