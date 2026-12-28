//! Build script: embeds the application icon into the compiled Windows
//! executable (see `app.rc`).
//!
//! `embed-resource` drives the Windows resource compiler (`rc.exe` from the
//! Windows SDK). It links the compiled resource *only to the binary targets*
//! (`cargo:rustc-link-arg-bins`), so the `cargo test` harness executables
//! stay resource-free. (`winres` links via `rustc-link-lib`, which hits *all*
//! artifacts including the test harnesses — that is why it is not used here.)
//!
//! There is deliberately no UAC manifest in `app.rc`: the program elevates
//! itself at runtime (`is_elevated` / `elevate_and_restart` in `src/main.rs`),
//! and a `requireAdministrator` manifest would break the `--protect` /
//! `--harvest` helper processes, which run as the `b_<login>` user with a
//! split (non-elevated) token and would fail to start with error 740.
//!
//! The same `app_icon.ico` is also the source for the window/taskbar icon,
//! which `src/main.rs` decodes at runtime.

fn main() {
    // Re-run the script when the resources change.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app_icon.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Fail the build if the resources cannot be embedded — the shipped exe
    // must always carry the icon.
    embed_resource::compile("app.rc", embed_resource::NONE)
        .manifest_required()
        .expect("failed to embed the Windows resources (icon)");
}
