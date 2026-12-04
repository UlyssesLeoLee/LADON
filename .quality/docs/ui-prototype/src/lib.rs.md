# Technical Design: `ui-prototype/src/lib.rs`

Source: `ui-prototype/src/lib.rs`

Source-SHA256: `ccab72bebd4845fd25fe595adeb8cb0f7e8809d89bf87e6ac22db2dce018c367`

## Responsibility

`lib.rs` is the library root of the `ladon-ui-prototype` package. It declares the public modules and contains no logic. The `model` module is compiled in every feature set. The `app` module is compiled only with the `kernel` feature, because it depends on the LADON kernel crate and on Tokio. The window binary `ladon-gui` and the integration test `tests/it_slice_a.rs` reach the library through these modules.

## Dependencies

- Upstream: none. The file declares modules and uses no items from them.
- Downstream: `model` depends on `chrono`, `similar` and `std`. `app` depends on `model`, on the kernel crate `ladon-explorer` and on `tokio`; the `kernel` feature enables the last two. The window binary (`src/main.rs`, features `kernel` and `gui`) and the integration test (`tests/it_slice_a.rs`, feature `kernel`) consume these modules.
- Features in `ui-prototype/Cargo.toml`: `default = ["kernel", "gui"]`, `kernel = ["dep:ladon-explorer", "dep:tokio"]`, `gui = ["dep:slint"]`. The library code does not reference the `gui` feature.
- The library target is `path = "src/lib.rs"` in `ui-prototype/Cargo.toml`.

## Public Contract

The crate root declares exactly these modules:

- `pub mod fileicon;` in every feature set (pure std + Windows Shell FFI helper without Slint dependencies);
- `pub mod model;` in every feature set;
- `pub mod app;` only when the `kernel` feature is enabled.

No other item is declared in `lib.rs`. The contract of each module is in its own design document.

The root builds in two library build lanes:

- `cargo build --lib --no-default-features`: `fileicon` and `model`;
- `cargo build --no-default-features --features kernel --lib`: `fileicon`, `model`, and `app`.

## Change Notes

`app` sits behind `kernel`, so the model lane builds without the kernel crate and without Tokio. A consumer that uses `app` must enable `kernel`; the default feature set enables it.
