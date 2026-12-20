#[path = "build/rc_tool.rs"]
mod rc_tool;

fn main() {
    // Declaring inputs replaces Cargo's default "rerun on any package change"; list every file this script reads.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/rc_tool.rs");
    println!("cargo:rerun-if-changed=native/shell_menu.cpp");
    rc_tool::compile_icon_if_windows();
    // A build script runs on the host, so `cfg!(target_os)` names the host; the target comes from Cargo.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        cc::Build::new()
            .cpp(true)
            .file("native/shell_menu.cpp")
            .define("UNICODE", None)
            .define("_UNICODE", None)
            .flag_if_supported("/std:c++17")
            .flag_if_supported("-std=c++17")
            .flag_if_supported("/utf-8")
            .compile("ladon_shell_bridge");
        println!("cargo:rustc-link-lib=shell32");
        println!("cargo:rustc-link-lib=ole32");
        println!("cargo:rustc-link-lib=user32");
        println!("cargo:rustc-link-lib=uuid");
    }
}
