//! {cite}`habeas:coverage`
//!
//! Cargo executes this file before launching the test processes whose profiles
//! Habeas collects. Its build-time counters are therefore absent from test
//! measurements. Compilation and linking are exercised by every SDK test build;
//! the plain-text grammar boundary tests and incompatible-ABI tests exercise
//! both generated artifacts through the public API.

/// {cite}`habeas:coverage`
///
/// This Cargo build entry point runs before test-process profile collection.
/// A successful SDK test build checks C compilation and linking, and the
/// plain-text and incompatible-ABI tests check the resulting grammar artifacts.
// {impl}`requirements.sdk.sources.plain-text.grammar`
fn main() {
    let grammar = "grammar/plain-text/src";
    cc::Build::new()
        .include(grammar)
        .file(format!("{grammar}/parser.c"))
        .file(format!("{grammar}/scanner.c"))
        .warnings(false)
        .compile("tbv_plain_text");
    // A generated grammar with an unsupported ABI exercises rejection before
    // any parser tables are read. The linker discards this test symbol from
    // consumers that do not reference it.
    let fixture =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("incompatible.c");
    let parser = std::fs::read_to_string(format!("{grammar}/parser.c")).unwrap();
    let parser = parser
        .replace("#define LANGUAGE_VERSION 14", "#define LANGUAGE_VERSION 0")
        .replace(
            "tree_sitter_tbv_plain_text(void)",
            "tree_sitter_tbv_incompatible(void)",
        );
    std::fs::write(&fixture, parser).unwrap();
    cc::Build::new()
        .include(grammar)
        .file(fixture)
        .warnings(false)
        .compile("tbv_incompatible");
    println!("cargo:rerun-if-changed={grammar}");
}
