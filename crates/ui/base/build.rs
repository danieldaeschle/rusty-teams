//! Decides where the texts in `locales/*.yml` come from.
//!
//! A debug build for this machine reads them when the app starts, so a changed text needs no
//! rebuild. Every other build may run without the checkout and embeds them with `rust_i18n::i18n!`.
//! Without `rerun-if-changed`, Cargo can then keep a stale catalog and the UI shows raw keys like
//! `auth.banner.connecting`.

fn main() {
    println!("cargo:rustc-check-cfg=cfg(locales_from_disk)");
    println!("cargo:rerun-if-changed=build.rs");
    let variable = |name| std::env::var(name).unwrap_or_default();
    if variable("PROFILE") == "debug" && variable("HOST") == variable("TARGET") {
        println!("cargo:rustc-cfg=locales_from_disk");
    } else {
        println!("cargo:rerun-if-changed=locales");
    }
}
