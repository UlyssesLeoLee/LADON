//! Build script for `ladon-gui`, embedding `logo/platform/windows/LADON_Explorer.ico` (`WP20`).

#[path = "../build/rc_tool.rs"]
mod rc_tool;

fn main() {
    rc_tool::compile_icon_if_windows();
}
