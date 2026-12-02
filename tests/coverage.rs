//! Annotation checks retain tests and examples without indexing ordinary items.
mod common;

use std::{fs, process::Command};
use tempfile::TempDir;

fn project() -> TempDir {
    let temp = TempDir::new().unwrap();
    for directory in ["md", "src", "evidence"] {
        fs::create_dir_all(temp.path().join(directory)).unwrap();
    }
    fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = 'fixture'\n",
    )
    .unwrap();
    fs::write(temp.path().join("book.toml"), "[book]\nsrc = 'md'\n").unwrap();
    fs::write(
        temp.path().join("md/rules.md"),
        ":::{req} ready\nReady holds.\n:::\n",
    )
    .unwrap();
    common::coverage_setup(temp.path());
    temp
}

// {test}`requirements.references.rust_item_coverage`
// {test}`requirements.cli.status`
// {test}`requirements.references.coverage.tests`
// {test}`requirements.references.procedure`
#[test]
fn ordinary_functions_types_and_test_helpers_require_no_book_connection() {
    let temp = project();
    fs::write(
        temp.path().join("src/lib.rs"),
        concat!(
            "struct Thing; enum Choice { One } union Bits { value: u32 }\n",
            "trait Interface { fn call(&self); } impl Thing { fn helper(&self) {} }\n",
            "fn ordinary() {} mod tests { fn fixture() {} }\n",
            "// {test}`rules.ready`\n#[test]\nfn test_ready() {}\n",
        ),
    )
    .unwrap();
    let errors = habeas::validate_repository(temp.path()).unwrap().errors;
    assert!(
        !errors
            .iter()
            .any(|error| error.contains("coverage") || error.contains("no {test}")),
        "{errors:?}"
    );
    for all in [false, true] {
        let status = habeas::status_markdown_with_options(temp.path(), all, None, true).unwrap();
        assert!(!status.contains("Coverage warnings"), "{status}");
        assert!(!status.contains("has no recent coverage"), "{status}");
        assert!(!status.contains("nodes have coverage warnings"), "{status}");
    }
}

// {test}`requirements.references.coverage.tests`
// {test}`requirements.references.rust_item_coverage.parsing`
#[test]
fn unmarked_tests_and_parse_failures_remain_validation_errors() {
    let temp = project();
    fs::write(
        temp.path().join("src/lib.rs"),
        "mod tests { #[test] fn bare() {} fn helper() {} }\n",
    )
    .unwrap();
    fs::write(temp.path().join("src/broken.rs"), "fn unfinished( {\n").unwrap();
    let errors = habeas::validate_repository(temp.path()).unwrap().errors;
    assert!(
        errors
            .iter()
            .any(|error| error.contains("test function bare has no {test}")),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("src/broken.rs:1: cannot parse Rust source")),
        "{errors:?}"
    );
    assert!(
        !errors.iter().any(|error| error.contains("function helper")),
        "{errors:?}"
    );
}

// {test}`requirements.references.coverage.tests`
#[test]
fn a_test_annotation_counts_even_when_its_target_has_a_finding() {
    let project = project();
    fs::write(
        project.path().join("md/example.md"),
        ":::{example} empty\nAn empty list has zero items.\n:::\n",
    )
    .unwrap();
    fs::write(
        project.path().join("src/lib.rs"),
        concat!(
            "// {test}`example.empty`\n#[test]\nfn empty_list() {}\n",
            "// {test}`example.missing`\n#[test]\nfn missing_target() {}\n",
        ),
    )
    .unwrap();
    let errors = habeas::validate_repository(project.path())
        .unwrap()
        .errors
        .join("\n");
    assert!(
        errors.contains("example example.empty must reference at least one requirement"),
        "{errors}"
    );
    assert!(errors.contains("example.missing"), "{errors}");
    assert!(!errors.contains("has no {test}"), "{errors}");
}

// {test}`requirements.references.coverage.tests`
// {test}`requirements.integration.validate.test_annotations`
#[test]
fn test_annotations_follow_the_attribute_path_and_the_comment_owner() {
    let project = project();
    fs::write(
        project.path().join("src/lib.rs"),
        concat!(
            "#[::essais::r#test]\nfn first() {}\n",
            "#[équipe /* namespaced macro */ :: test(options)]\nfn second() {}\n",
            "// {test}`rules.ready`\n#[::essais::test]\nfn marked() {}\n",
            "#[cfg_attr(test, ignore)]\nfn helper() {}\n",
        ),
    )
    .unwrap();
    let errors = habeas::validate_repository(project.path()).unwrap().errors;
    let findings: Vec<_> = errors
        .iter()
        .filter(|error| error.contains("has no {test}"))
        .map(String::as_str)
        .collect();
    assert_eq!(
        findings,
        [
            "src/lib.rs:2: test function first has no {test} annotation",
            "src/lib.rs:4: test function second has no {test} annotation"
        ]
    );
}

// {test}`requirements.cli.status`
// {test}`requirements.cli.status.test_annotations`
#[test]
fn status_reports_each_unmarked_test_and_exits_successfully() {
    let project = project();
    let file = project.path().join("src/lib.rs");
    let test = "#[tokio::test]\nasync fn ready() {}\n";
    let status = || {
        Command::new(env!("CARGO_BIN_EXE_habeas"))
            .current_dir(project.path())
            .args(["status", "--verbose"])
            .output()
            .unwrap()
    };
    fs::write(
        project.path().join("src/other.rs"),
        "#[test]\nfn another() {}\n// {test}`rules.ready`\n#[test]\nfn marked() {}\n",
    )
    .unwrap();
    fs::write(&file, test).unwrap();
    let output = status();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("src/lib.rs:2: test function ready has no {test}"),
        "{output:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("src/other.rs:2: test function another has no {test}"),
        "{stdout}"
    );
    assert!(!stdout.contains("test function marked"), "{stdout}");
    fs::write(file, format!("// {{test}}`rules.ready`\n{test}")).unwrap();
    let output = status();
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("test function ready"));
}

// {test}`requirements.cli.status`
// {test}`requirements.cli.clap`
#[test]
fn obsolete_status_coverage_flag_is_rejected_with_usage() {
    let temp = project();
    let output = Command::new(env!("CARGO_BIN_EXE_habeas"))
        .current_dir(temp.path())
        .args(["status", "--coverage"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("unexpected argument '--coverage'"),
        "{stderr}"
    );
    assert!(stderr.contains("Usage:"), "{stderr}");
}

// {test}`requirements.configuration.workspace_structure`
// {test}`requirements.configuration.loading`
#[test]
fn obsolete_coverage_history_table_is_rejected_by_all_workspace_loaders() {
    let temp = project();
    fs::write(
        temp.path().join("habeas.toml"),
        "version = 1\n[coverage]\nreauthorings = 3\n",
    )
    .unwrap();
    let path = temp.path().join("habeas.toml");
    for result in [
        habeas::config::load_workspace_config(temp.path()).map(|_| ()),
        habeas::config::load_workspace_evidence(temp.path()).map(|_| ()),
        habeas::config::WorkspaceConfig::parse(&fs::read_to_string(&path).unwrap(), &path)
            .map(|_| ()),
    ] {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("coverage: unknown workspace configuration field"),
            "{error}"
        );
    }
}

// {test}`requirements.references.rust_item_coverage`
// {test}`requirements.references.coverage.examples`
#[test]
fn untracked_examples_are_checked_as_cargo_targets() {
    let temp = project();
    fs::create_dir_all(temp.path().join("examples")).unwrap();
    fs::write(temp.path().join("examples/loose.rs"), "fn main() {}\n").unwrap();
    // This example is a Cargo target both before and after Git is initialized.
    let errors = habeas::validate_repository(temp.path()).unwrap().errors;
    assert!(
        errors
            .iter()
            .any(|error| error.contains("examples/loose.rs: Cargo example does not {cite}")),
        "{errors:?}"
    );
    for args in [
        vec!["init", "--quiet"],
        vec!["add", "Cargo.toml", "book.toml", "md", "src", ".config"],
    ] {
        let output = Command::new("git")
            .current_dir(temp.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let errors = habeas::validate_repository(temp.path()).unwrap().errors;
    assert!(
        errors
            .iter()
            .any(|error| error.contains("examples/loose.rs: Cargo example does not {cite}")),
        "{errors:?}"
    );
}
