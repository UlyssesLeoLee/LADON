//! Timing of the record path of the window, run against a real temporary workspace: one record of a
//! file, then the folder reload the window makes after it. Ignored by default because it prints timings
//! rather than asserting them. Run with:
//! `cargo test --test it_record_timing -- --ignored --nocapture`

use std::fs;
use std::path::Path;
use std::time::Instant;

use ladon_ui_prototype::app::{self, Command, Reply, State};

/// Path text passed to the handler: the drive form without the verbatim prefix.
fn arg(path: &Path) -> String {
    ladon_ui_prototype::model::strip_extended_prefix(&path.to_string_lossy()).to_string()
}

/// Times one command and returns the reply with the elapsed milliseconds.
async fn timed(state: &mut State, command: Command) -> (Reply, u128) {
    let start = Instant::now();
    let reply = app::handle(state, command).await;
    (reply, start.elapsed().as_millis())
}

#[tokio::test]
#[ignore = "prints timings; run with --ignored --nocapture"]
async fn timing_record_and_reload_on_a_large_folder() {
    let settings = tempfile::tempdir().unwrap();
    std::env::set_var("LADON_SETTINGS_DIR", settings.path());
    let root = tempfile::tempdir().unwrap();
    let mut state = State::new();
    let (init, _) = timed(&mut state, Command::Init { path: arg(root.path()), confirmed: true }).await;
    assert!(matches!(init, Reply::Opened { .. }), "init: {init:?}");

    // A folder with many small files, the way a working folder usually looks.
    for index in 0..3000 {
        fs::write(root.path().join(format!("note-{index:04}.txt")), format!("note {index}\n")).unwrap();
    }
    fs::write(root.path().join("big.txt"), "a line of ordinary text in a large document\n".repeat(60_000)).unwrap();
    fs::write(root.path().join("big.bin"), vec![0x5au8; 6 * 1024 * 1024]).unwrap();
    fs::write(root.path().join("mid.md"), "# Title\nbody\n".repeat(400_000)).unwrap();
    // Realistic heading-heavy files: a manual with 5000 sections, a NEMA file with 20000 domains.
    let manual: String = (0..5_000).map(|i| format!("# Section {i}\n{}", "ordinary body line\n".repeat(80))).collect();
    fs::write(root.path().join("manual.md"), manual).unwrap();
    let nema: String = (0..20_000).map(|i| format!(" \\>1 {i}\n{}", "A A1 data line\n".repeat(15))).collect();
    fs::write(root.path().join("model.nema"), nema).unwrap();

    let (listing, first_list) = timed(&mut state, Command::ListFolder { relative_dir: String::new() }).await;
    let rows = match listing {
        Reply::Folder { rows, .. } => rows.len(),
        other => panic!("listing: {other:?}"),
    };
    println!("ListFolder with {rows} rows (before any record): {first_list} ms");

    for relative in ["note-0001.txt", "big.txt", "big.bin", "manual.md", "model.nema", "mid.md"] {
        let (first, first_ms) = timed(&mut state, Command::Capture { relative_path: relative.to_string() }).await;
        assert!(matches!(first, Reply::Captured { .. }), "first capture {relative}: {first:?}");
        let (reload, reload_ms) = timed(&mut state, Command::ListFolder { relative_dir: String::new() }).await;
        assert!(matches!(reload, Reply::Folder { .. }), "reload: {reload:?}");
        println!("record {relative:<14} first version: {first_ms:>5} ms, folder reload after it: {reload_ms:>5} ms");
    }

    // Change one large file and record it again: the new version diffs against the stored one.
    let mut text = "a line of ordinary text in a large document\n".repeat(60_000);
    text.push_str("one more line\n");
    fs::write(root.path().join("big.txt"), text).unwrap();
    let (again, again_ms) = timed(&mut state, Command::Capture { relative_path: "big.txt".to_string() }).await;
    assert!(matches!(again, Reply::Captured { changed: true, .. }), "second version: {again:?}");
    println!("record big.txt again (changed): {again_ms:>5} ms");

    // Record a file that did not change: the kernel finds the same content and records nothing.
    let (same, same_ms) = timed(&mut state, Command::Capture { relative_path: "big.txt".to_string() }).await;
    assert!(matches!(same, Reply::Captured { changed: false, .. }), "unchanged: {same:?}");
    println!("record big.txt again (unchanged): {same_ms:>5} ms");
}

#[test]
#[ignore = "prints timings; run with --ignored --nocapture"]
fn timing_section_diff_of_a_markdown_with_many_headings() {
    let bytes = "# Title\nbody\n".repeat(400_000).into_bytes();
    let start = Instant::now();
    let sections = ladon_explorer::diff::changed_sections(&[], &bytes, "md");
    println!("changed_sections of 5 MB markdown with 400000 headings: {} sections in {} ms", sections.len(), start.elapsed().as_millis());
    let text_bytes: usize = sections.iter().map(|key| key.len() + 3).sum();
    println!("section keys as text: about {text_bytes} bytes before JSON escaping");
}
