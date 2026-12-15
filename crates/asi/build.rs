// SPDX-License-Identifier: GPL-3.0-or-later
//! Link settings for the mod DLL.
//!
//! BenchFlight.asi is only ever loaded at run time (ASI loader, proxy shim
//! or `LoadLibraryW`); nothing links against it. MSVC's link.exe would still
//! write an import library and an export file for its exports
//! (`DllMain`, `InitializeASI`, `victory_on_title_mapped`,
//! `kelvaroq_on_title_mapped`) and announce both on stdout, which rustc
//! reports as a `linker_messages` warning (on a German Visual Studio the
//! announcement is localised, so rustc's own filter for the English text
//! does not catch it). `/NOIMPLIB` and `/NOEXP` skip both files: the
//! announcement never happens and the lint stays enabled for every real
//! linker diagnostic. Cargo treats both files as optional outputs.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo::rustc-cdylib-link-arg=/NOIMPLIB");
        println!("cargo::rustc-cdylib-link-arg=/NOEXP");
    }
}
