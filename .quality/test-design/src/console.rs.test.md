# Test Design: `src/console.rs`

Source: `src/console.rs`

Source-SHA256: `dfa894b5084559c52c6b2c32ebc18443ab3d7cde60263856ff5028a5dfa954cf`

## Test Strategy

Unit tests inside `src/console.rs` (`UT-158`) verify REPL tokenization (ASCII/Chinese quotes and escapes), Levenshtein unknown-command suggestions, command registry alignment with `DocCmd`, contextual `use`/`focus` rewriting, and strict Zh/En catalogue key parity. Integration tests in `tests/it_console.rs` (`IT-064`, `TC-985`–`TC-993`) exercise `Console` with scripted `Cursor` buffers, injected `ConsolePresence`/`ProcessRunner`, interactive inbox approval/rejection/adoption/agent-evidence guard, `E_STALE_SUBJECT` re-display on concurrent mutation, Ctrl+C recovery, `set` allowlist, and non-interactive script mode (`exit 5` on human-only and `hermes` launch). `tests/it_console_binary.rs` (`NFR-044`, `TC-994`) benchmarks real `ladon console` startup on a 200-file / 100-task / 1000-event / 30-anchor workspace under 10s.

| Case ID | Scope | Test Location |
| --- | --- | --- |
| UT-158 | Catalogue parity, tokenizer, suggestions, contextual rewriting | `src/console.rs::tests::*` |
| TC-985..993 | Full REPL lifecycle, inbox hash binding, Hermes handoff, script mode | `tests/it_console.rs` |
| TC-994 | NFR-044 warm startup benchmark (<10s CI gate) | `tests/it_console_binary.rs` |
