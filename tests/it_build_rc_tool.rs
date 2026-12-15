//! Root-crate integration harness for `build/rc_tool.rs` (`WP20`, `TC-1000`–`TC-1003`) so
//! `cargo-llvm-cov` measures every unit test of `build/rc_tool.rs`.

#![allow(dead_code)]

#[path = "../build/rc_tool.rs"]
mod rc_tool;

#[test]
fn tc1003_ext_workspace_icon_asset_present_and_resolvable() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let icon = rc_tool::resolve_icon_path(manifest_dir)
        .expect("workspace must include logo/platform/windows/LADON_Explorer.ico");
    assert!(icon.is_file());
    let content = rc_tool::format_rc_content(&icon).unwrap();
    assert!(content.starts_with("1 ICON \""));
}
