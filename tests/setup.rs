use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

// {cite}`habeas:util`
fn fixture() -> TempDir {
    let temp = TempDir::new().unwrap();
    fs::create_dir_all(temp.path().join("src")).unwrap();
    fs::create_dir_all(temp.path().join("md")).unwrap();
    fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = \"sample-project\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    // Offline `cargo add` needs the dependency versions cached by the workspace build.
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock"),
        temp.path().join("Cargo.lock"),
    )
    .unwrap();
    fs::write(temp.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        temp.path().join("book.toml"),
        "[book]\nsrc = \"md\"\n\n[output.html]\nadditional-css = [\"md/custom.css\"]\n",
    )
    .unwrap();
    fs::write(temp.path().join("md/SUMMARY.md"), "# Summary\n").unwrap();
    temp
}

// {cite}`habeas:util`
fn run(project: &Path, args: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_habeas"))
        .args(args)
        .current_dir(project)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "habeas {:?} failed:\n{}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

// {cite}`habeas:util`
fn session_start(project: &Path, cwd: &Path) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_habeas"))
        .args(["hook", "session-start"])
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!({
        "SessionStart": {
            "session_id": "test-session",
            "cwd": cwd,
        }
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

const SKILL_SENTENCE: &str = "This project tracks requirements with Habeas; load the `habeas` skill before starting any work.";

// {test}`requirements.test-coverage.setup`
// {test}`requirements.test-coverage.setup.configuration`
// {test}`requirements.test-coverage.check.guidance`
// {test}`requirements.test-coverage.check.exceptions.setup`
// {test}`requirements.integration.symposium_setup_hook`
#[test]
fn coverage_setup_is_idempotent_and_hook_needs_no_coverage_chapter() {
    let temp = fixture();
    let root = temp.path();
    let local_crate = env!("CARGO_MANIFEST_DIR");
    let summary = fs::read_to_string(root.join("md/SUMMARY.md")).unwrap();
    run(root, &["setup", "--path", local_crate]);
    let config = fs::read_to_string(root.join(".config/nextest.toml")).unwrap();
    assert!(!root.join("md/test-coverage.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("md/SUMMARY.md")).unwrap(),
        summary
    );
    assert!(config.contains("coverage-process"));
    run(root, &["setup", "--path", local_crate]);
    assert_eq!(
        fs::read_to_string(root.join("md/SUMMARY.md")).unwrap(),
        summary
    );
    assert_eq!(
        fs::read_to_string(root.join(".config/nextest.toml")).unwrap(),
        config
    );
    assert!(!advises_setup(&session_start(root, root)));
    let conflicting = config.replace("all()", "test(one)");
    fs::write(root.join(".config/nextest.toml"), &conflicting).unwrap();
    assert!(advises_setup(&session_start(root, root)));
    assert_eq!(
        fs::read_to_string(root.join(".config/nextest.toml")).unwrap(),
        conflicting
    );
    fs::write(root.join(".config/nextest.toml"), config).unwrap();
    fs::write(root.join("md/SUMMARY.md"), "# Summary\n").unwrap();
    assert!(!advises_setup(&session_start(root, root)));
    assert_eq!(
        fs::read_to_string(root.join("md/SUMMARY.md")).unwrap(),
        "# Summary\n"
    );
    fs::write(root.join("md/test-coverage.md"), "User's coverage notes.\n").unwrap();
    run(root, &["setup", "--path", local_crate]);
    assert_eq!(
        fs::read_to_string(root.join("md/test-coverage.md")).unwrap(),
        "User's coverage notes.\n"
    );
    assert!(!advises_setup(&session_start(root, root)));
    fs::remove_file(root.join(".config/nextest.toml")).unwrap();
    assert!(advises_setup(&session_start(root, root)));
    assert!(
        !root.join(".config/nextest.toml").exists(),
        "hook must not repair configuration"
    );
}

// {test}`requirements.test-coverage.setup`
// {test}`requirements.test-coverage.setup.configuration`
// {test}`requirements.integration.symposium_setup_hook`
#[test]
fn coverage_setup_preserves_custom_index_and_preflights_conflicts() {
    let temp = fixture();
    let root = temp.path();
    fs::write(
        root.join("md/custom.md"),
        "A custom report.\n\n:::{coverage-index}\n:::\n",
    )
    .unwrap();
    fs::write(
        root.join("md/SUMMARY.md"),
        "# Summary\n\n- [Custom](custom.md)\n",
    )
    .unwrap();
    run(root, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
    assert!(!root.join("md/test-coverage.md").exists());
    assert!(
        !advises_setup(&session_start(root, root)),
        "setup requires no separate coverage chapter"
    );
    assert_eq!(
        fs::read_to_string(root.join("md/custom.md")).unwrap(),
        "A custom report.\n\n:::{coverage-index}\n:::\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("md/SUMMARY.md")).unwrap(),
        "# Summary\n\n- [Custom](custom.md)\n"
    );
    let temp = fixture();
    let root = temp.path();
    fs::write(root.join("md/test-coverage.md"), "User content\n").unwrap();
    let original_summary = fs::read_to_string(root.join("md/SUMMARY.md")).unwrap();
    run(root, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
    assert!(root.join(".config/nextest.toml").exists());
    assert_eq!(
        fs::read_to_string(root.join("md/test-coverage.md")).unwrap(),
        "User content\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("md/SUMMARY.md")).unwrap(),
        original_summary
    );

    let temp = fixture();
    let root = temp.path();
    fs::write(root.join("md/unlinked.md"), ":::{coverage-index}\n:::\n").unwrap();
    fs::write(
        root.join("md/rules.md"),
        "```text\n:::{coverage-index}\n:::\n```\n",
    )
    .unwrap();
    run(root, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
    assert!(!root.join("md/test-coverage.md").exists());
    assert!(
        !fs::read_to_string(root.join("md/SUMMARY.md"))
            .unwrap()
            .contains("test-coverage.md")
    );
}

// {test}`requirements.test-coverage.setup.configuration`
#[test]
fn setup_reports_a_conflicting_nextest_wrapper_without_writing_project_files() {
    let temp = fixture();
    let root = temp.path();
    let (path, native) = habeas::execution_coverage::configure(root).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conflict = native.replace("coverage-process", "custom-command");
    fs::write(&path, &conflict).unwrap();
    let book = fs::read(root.join("book.toml")).unwrap();
    let summary = fs::read(root.join("md/SUMMARY.md")).unwrap();
    let manifest = fs::read(root.join("Cargo.toml")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_habeas"))
        .arg("setup")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(".config/nextest.toml") && error.contains("scripts.wrapper.habeas-coverage"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), conflict);
    assert_eq!(fs::read(root.join("book.toml")).unwrap(), book);
    assert_eq!(fs::read(root.join("md/SUMMARY.md")).unwrap(), summary);
    assert_eq!(fs::read(root.join("Cargo.toml")).unwrap(), manifest);
    assert!(!root.join("md/test-coverage.md").exists());
    assert!(!root.join("tests/habeas.rs").exists());
}

// {cite}`habeas:util`
/// The response for an applicable project whose setup is complete.
fn skill_sentence_only() -> Value {
    json!({"SessionStart": {"additionalContext": SKILL_SENTENCE}})
}

// {cite}`habeas:util`
/// Whether a session-start response carries the setup advisory.
fn advises_setup(response: &Value) -> bool {
    response["SessionStart"]["additionalContext"]
        .as_str()
        .is_some_and(|context| context.contains("Habeas Codicem is not fully configured"))
}

// {cite}`habeas:util`
/// Every `habeas` entry in the manifest's dependency tables.
fn habeas_dependencies(project: &Path) -> Vec<(String, toml_edit::Item)> {
    let manifest: toml_edit::DocumentMut = fs::read_to_string(project.join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    ["dependencies", "dev-dependencies", "build-dependencies"]
        .into_iter()
        .filter_map(|table| {
            let item = manifest.get(table)?.get("habeas")?.clone();
            Some((table.to_owned(), item))
        })
        .collect()
}

// {test}`requirements.cli.setup_local_path`
#[test]
fn local_path_setup_adds_exactly_that_crate_once() {
    let local_crate = fs::canonicalize(env!("CARGO_MANIFEST_DIR")).unwrap();
    let temp = fixture();
    let project = temp.path();
    // A relative `--path` is resolved from the invocation directory.
    let relative: std::path::PathBuf = if cfg!(unix) {
        let up: std::path::PathBuf = project
            .canonicalize()
            .unwrap()
            .components()
            .skip(1)
            .map(|_| "..")
            .collect();
        up.join(local_crate.strip_prefix("/").unwrap())
    } else {
        local_crate.clone()
    };
    assert!(cfg!(not(unix)) || relative.is_relative());
    run(project, &["setup", "--path", relative.to_str().unwrap()]);
    let first = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    let dependencies = habeas_dependencies(project);
    assert_eq!(dependencies.len(), 1, "{first}");
    let (table, item) = &dependencies[0];
    assert_eq!(table, "dev-dependencies", "{first}");
    let path = item
        .get("path")
        .and_then(|path| path.as_str())
        .unwrap_or_else(|| panic!("habeas has a path: {first}"));
    assert_eq!(
        fs::canonicalize(project.join(path)).unwrap(),
        local_crate,
        "{first}"
    );

    // Repeating setup leaves the manifest exactly as it was.
    run(project, &["setup", "--path", local_crate.to_str().unwrap()]);
    assert_eq!(
        fs::read_to_string(project.join("Cargo.toml")).unwrap(),
        first
    );
}

// {test}`requirements.cli.setup_local_path`
#[test]
fn local_path_setup_keeps_an_existing_habeas_dev_dependency() {
    let temp = fixture();
    let project = temp.path();
    let mut manifest = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    manifest.push_str("\n[dev-dependencies]\nhabeas = \"0.1\"\n");
    fs::write(project.join("Cargo.toml"), &manifest).unwrap();
    run(project, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
    assert_eq!(
        fs::read_to_string(project.join("Cargo.toml")).unwrap(),
        manifest
    );
}

// {test}`requirements.cli.setup_local_path`
#[test]
fn local_path_setup_rejects_a_missing_crate_directory() {
    let temp = fixture();
    let project = temp.path();
    let manifest = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_habeas"))
        .args(["setup", "--path", "no-such-crate"])
        .current_dir(project)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(project.join("Cargo.toml")).unwrap(),
        manifest
    );
    assert!(habeas_dependencies(project).is_empty());
}

// {test}`requirements.cli.setup.validation_test`
// {test}`requirements.integration.validate.optimized`
// {test}`requirements.cli.setup`
// {test}`requirements.cli.setup_css`
// {test}`requirements.cli.setup_local_path`
// {test}`requirements.cli.mdbook`
// {test}`requirements.index.detail_pages`
#[test]
fn setup_is_repeatable() {
    let temp = fixture();
    let project = temp.path();
    let local_crate = env!("CARGO_MANIFEST_DIR");

    run(project, &["setup", "--path", local_crate]);
    assert!(!project.join(".agents/skills").exists());
    run(project, &["setup", "--path", local_crate]);

    let cargo = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("[dev-dependencies]"));
    assert!(cargo.contains("habeas"));
    assert!(cargo.contains("path = "));
    let book = fs::read_to_string(project.join("book.toml")).unwrap();
    assert!(book.contains("command = \"habeas mdbook\""));
    assert!(book.contains("md/habeas.css"));
    assert!(book.contains("md/custom.css"));
    assert_eq!(book.matches("md/habeas.css").count(), 1);
    assert_eq!(
        fs::read_to_string(project.join("tests/habeas.rs")).unwrap(),
        "// {test}`habeas:validate`\n#[test]\nfn habeas() {\n    habeas::validate();\n}\n"
    );
    run(project, &["validate"]);
    assert!(project.join("md/habeas.css").is_file());
    assert!(!project.join(".agents/skills").exists());
    let book: toml_edit::DocumentMut = book.parse().unwrap();
    assert_eq!(
        book["output"]["html"]["fold"]["enable"].as_bool(),
        Some(true)
    );
    assert_eq!(book.to_string().matches("enable").count(), 1, "{book}");
}

// {test}`requirements.cli.setup`
// {test}`requirements.index.detail_pages`
#[test]
fn setup_keeps_an_existing_fold_setting() {
    for (configuration, expected) in [
        (
            "[output.html.fold]\nenable = false\nlevel = 1\n",
            Some(false),
        ),
        ("[output.html.fold]\nlevel = 1\n", Some(true)),
        ("[output.html]\nfold = { enable = false }\n", Some(false)),
    ] {
        let temp = fixture();
        let project = temp.path();
        fs::write(
            project.join("book.toml"),
            format!("[book]\nsrc = \"md\"\n\n{configuration}"),
        )
        .unwrap();
        run(project, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
        let book: toml_edit::DocumentMut = fs::read_to_string(project.join("book.toml"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            book["output"]["html"]["fold"]["enable"].as_bool(),
            expected,
            "{configuration}"
        );
        if configuration.contains("level") {
            assert_eq!(
                book["output"]["html"]["fold"]["level"].as_integer(),
                Some(1)
            );
        }
    }
}

// {test}`requirements.cli.setup`
#[test]
fn setup_preserves_existing_agent_skills() {
    let temp = fixture();
    let project = temp.path();

    let skill = project.join(".agents/skills/habeas-requirements/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, "custom skill\n").unwrap();

    run(project, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
    assert_eq!(fs::read_to_string(skill).unwrap(), "custom skill\n");
}

// {test}`requirements.cli.setup_project`
// {test}`requirements.integration.symposium_setup_hook`
// {test}`requirements.cli.setup`
#[test]
fn setup_uses_src_when_book_table_or_source_setting_is_absent() {
    for configuration in ["", "[book]\ntitle = 'Example'\n"] {
        let temp = fixture();
        let project = temp.path();
        fs::write(project.join("book.toml"), configuration).unwrap();
        fs::write(project.join("src/SUMMARY.md"), "# Summary\n").unwrap();
        run(project, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
        assert!(project.join("src/habeas.css").is_file());
        assert_eq!(session_start(project, project), skill_sentence_only());
        let mut book: toml_edit::DocumentMut = fs::read_to_string(project.join("book.toml"))
            .unwrap()
            .parse()
            .unwrap();
        book["book"]["src"] = toml_edit::value(7);
        fs::write(project.join("book.toml"), book.to_string()).unwrap();
        assert!(advises_setup(&session_start(project, project)));
    }
}

// {test}`requirements.cli.setup_project`
// {test}`requirements.cli.setup_css`
// {test}`requirements.cli.setup`
#[test]
fn setup_rejects_invalid_book_configuration() {
    let temp = fixture();
    let project = temp.path();
    let binary = env!("CARGO_BIN_EXE_habeas");

    for (book, expected) in [
        ("book = 'wrong'\n", "book must be a table"),
        ("[book]\nsrc = 7\n", "book.src must be a string"),
        ("[book]\nsrc = ''\n", "book.src must be a directory"),
        ("[book]\nsrc = '/outside'\n", "book.src must be a directory"),
        (
            "[book]\nsrc = \"../outside\"\n",
            "book.src must be a directory",
        ),
        (
            "[book]\nsrc = 'md/../outside'\n",
            "book.src must be a directory",
        ),
        (
            "[book]\nsrc = \"md\"\n\n[output.html]\nadditional-css = \"wrong\"\n",
            "output.html.additional-css must be an array",
        ),
        (
            "[book]\nsrc = \"md\"\n\n[output.html]\nfold = true\n",
            "output.html.fold must be a table",
        ),
    ] {
        fs::write(project.join("book.toml"), book).unwrap();
        let output = Command::new(binary)
            .args(["setup", "--path", env!("CARGO_MANIFEST_DIR")])
            .current_dir(project)
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{:?}: {}",
            book,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fs::write(project.join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
    fs::remove_file(project.join("md/SUMMARY.md")).unwrap();
    let output = Command::new(binary)
        .args(["setup", "--path", env!("CARGO_MANIFEST_DIR")])
        .current_dir(project)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot find mdBook SUMMARY.md"));
}

// {test}`requirements.integration.symposium_setup_hook`
#[test]
fn session_start_advises_only_when_setup_is_incomplete() {
    let temp = fixture();
    let project = temp.path();
    assert_eq!(
        session_start(project, project),
        json!({"SessionStart": {}}),
        "a project without Habeas must not receive an advisory"
    );
    let manifest = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        format!("{manifest}\n[dependencies]\nhabeas = \"0.2\"\n"),
    )
    .unwrap();
    assert_eq!(
        session_start(project, project),
        json!({"SessionStart": {}}),
        "only a Habeas dev dependency makes the hook applicable"
    );
    fs::write(project.join("Cargo.toml"), manifest).unwrap();
    run(project, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);

    let nested = project.join("src/nested");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(session_start(project, &nested), skill_sentence_only());

    let css = project.join("md/habeas.css");
    fs::remove_file(&css).unwrap();
    let book = fs::read_to_string(project.join("book.toml")).unwrap();
    let response = session_start(project, &nested);
    let context = response["SessionStart"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(context.contains("Habeas Codicem is not fully configured"));
    assert!(context.contains("habeas setup"));
    assert!(!css.exists(), "the hook must not recreate the stylesheet");
    assert_eq!(fs::read_to_string(project.join("book.toml")).unwrap(), book);

    fs::write(&css, include_str!("../md/habeas.css")).unwrap();
    fs::write(
        project.join("book.toml"),
        book.replace("habeas mdbook", "wrong-preprocessor"),
    )
    .unwrap();
    let response = session_start(project, &nested);
    assert!(advises_setup(&response));

    fs::write(project.join("book.toml"), &book).unwrap();
    assert_eq!(session_start(project, &nested), skill_sentence_only());
    let mut without_fold: toml_edit::DocumentMut = book.parse().unwrap();
    without_fold["output"]["html"]["fold"]
        .as_table_like_mut()
        .unwrap()
        .remove("enable");
    fs::write(project.join("book.toml"), without_fold.to_string()).unwrap();
    let response = session_start(project, &nested);
    assert!(
        advises_setup(&response),
        "a book without `output.html.fold.enable` is not fully configured"
    );
    let mut disabled_fold = without_fold;
    disabled_fold["output"]["html"]["fold"]["enable"] = toml_edit::value(false);
    fs::write(project.join("book.toml"), disabled_fold.to_string()).unwrap();
    assert_eq!(
        session_start(project, &nested),
        skill_sentence_only(),
        "setup keeps an existing fold setting, so any value is complete"
    );

    // Each required file and the stylesheet entry is checked on its own.
    fs::write(project.join("book.toml"), &book).unwrap();
    let mut without_css: toml_edit::DocumentMut = book.parse().unwrap();
    without_css["output"]["html"]["additional-css"] = toml_edit::value(toml_edit::Array::new());
    fs::write(project.join("book.toml"), without_css.to_string()).unwrap();
    assert!(
        advises_setup(&session_start(project, &nested)),
        "a book without the stylesheet entry is not fully configured"
    );
    fs::write(project.join("book.toml"), &book).unwrap();
    let test = project.join("tests/habeas.rs");
    let test_source = fs::read_to_string(&test).unwrap();
    for (path, original) in [
        (&css, include_str!("../md/habeas.css").to_owned()),
        (&test, test_source),
    ] {
        fs::write(path, "user content\n").unwrap();
        assert!(
            advises_setup(&session_start(project, &nested)),
            "{} with different content is not compatible",
            path.display()
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "user content\n");
        fs::remove_file(path).unwrap();
        assert!(
            advises_setup(&session_start(project, &nested)),
            "a missing {} is not fully configured",
            path.display()
        );
        assert!(
            !path.exists(),
            "the hook must not recreate {}",
            path.display()
        );
        fs::write(path, original).unwrap();
        assert_eq!(session_start(project, &nested), skill_sentence_only());
    }

    fs::remove_file(project.join("book.toml")).unwrap();
    assert_eq!(session_start(project, &nested), json!({"SessionStart": {}}));
}

// {test}`requirements.integration.symposium_skill_hook`
// {test}`requirements.integration.symposium_skill_hook.configured`
#[test]
fn session_start_points_to_the_habeas_skill_once_setup_is_complete() {
    let temp = fixture();
    let project = temp.path();
    run(project, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
    let nested = project.join("src/nested");
    fs::create_dir_all(&nested).unwrap();

    for cwd in [project, nested.as_path()] {
        let response = session_start(project, cwd);
        assert_eq!(
            response,
            skill_sentence_only(),
            "the whole context of a configured project is the skill sentence"
        );
        assert!(!advises_setup(&response));
    }
}

// {test}`requirements.integration.symposium_skill_hook`
// {test}`requirements.integration.symposium_skill_hook.setup_state`
// {test}`requirements.integration.symposium_skill_hook.incomplete_setup`
#[test]
fn session_start_puts_the_skill_sentence_before_the_setup_advisory() {
    let temp = fixture();
    let project = temp.path();
    let manifest = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        format!("{manifest}\n[dev-dependencies]\nhabeas = \"0.2\"\n"),
    )
    .unwrap();
    assert!(!project.join("md/habeas.css").exists());

    let response = session_start(project, project);
    let event = response["SessionStart"].as_object().unwrap();
    assert_eq!(event.len(), 1, "one agent context: {response}");
    let context = event["additionalContext"].as_str().unwrap();
    let advisory = context
        .strip_prefix(SKILL_SENTENCE)
        .unwrap_or_else(|| panic!("the skill sentence must come first: {context:?}"));
    let advisory = advisory.trim_start();
    assert!(
        advisory.starts_with("Habeas Codicem is not fully configured"),
        "{advisory:?}"
    );
    assert!(advisory.contains("habeas setup"), "{advisory:?}");
    assert_eq!(
        context.matches("`habeas` skill").count(),
        1,
        "exactly one sentence points to the skill: {context:?}"
    );
}

// {test}`requirements.integration.symposium_skill_hook.not_applicable`
// {test}`requirements.integration.symposium_skill_hook.runtime_dependency_only`
#[test]
fn session_start_gives_no_context_outside_habeas_projects() {
    let no_context = json!({"SessionStart": {}});

    let outside = TempDir::new().unwrap();
    assert_eq!(
        session_start(outside.path(), outside.path()),
        no_context,
        "a directory outside every Cargo and mdBook project"
    );

    let temp = fixture();
    let project = temp.path();
    let manifest = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    let nested = project.join("src/nested");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(
        session_start(project, &nested),
        no_context,
        "a project that does not list Habeas"
    );

    for table in ["dependencies", "build-dependencies"] {
        fs::write(
            project.join("Cargo.toml"),
            format!("{manifest}\n[{table}]\nhabeas = \"0.2\"\n"),
        )
        .unwrap();
        assert_eq!(
            session_start(project, project),
            no_context,
            "a project listing Habeas only under [{table}]"
        );
    }

    // A Habeas dev dependency outside an mdBook project is not applicable either.
    fs::write(
        project.join("Cargo.toml"),
        format!("{manifest}\n[dev-dependencies]\nhabeas = \"0.2\"\n"),
    )
    .unwrap();
    fs::remove_file(project.join("book.toml")).unwrap();
    assert_eq!(session_start(project, project), no_context);
}

// {test}`requirements.cli.setup.validation_test`
#[test]
fn setup_upgrades_the_previous_generated_validation_test() {
    let temp = fixture();
    let root = temp.path();
    let path = root.join("tests/habeas.rs");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "#[test]\nfn habeas() {\n    habeas::validate();\n}\n",
    )
    .unwrap();
    run(root, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "// {test}`habeas:validate`\n#[test]\nfn habeas() {\n    habeas::validate();\n}\n"
    );
    run(root, &["validate"]);
}

// {test}`requirements.cli.setup.validation_test`
// {test}`requirements.cli.setup`
#[test]
fn setup_does_not_overwrite_a_differing_test_or_stylesheet() {
    for (existing, content) in [
        (
            "tests/habeas.rs",
            "#[test]\nfn habeas() {\n    // Keep this project-specific note.\n    habeas::validate();\n}\n",
        ),
        ("md/habeas.css", "user content\n"),
    ] {
        let temp = fixture();
        let project = temp.path();
        let path = project.join(existing);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        let book = fs::read_to_string(project.join("book.toml")).unwrap();
        let cargo = fs::read_to_string(project.join("Cargo.toml")).unwrap();

        let output = Command::new(env!("CARGO_BIN_EXE_habeas"))
            .args(["setup", "--path", env!("CARGO_MANIFEST_DIR")])
            .current_dir(project)
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{existing}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("already exists with different content") && stderr.contains(existing),
            "{existing}: {stderr}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        assert_eq!(fs::read_to_string(project.join("book.toml")).unwrap(), book);
        assert_eq!(
            fs::read_to_string(project.join("Cargo.toml")).unwrap(),
            cargo
        );
    }
}

// {test}`requirements.cli.setup_project`
#[test]
fn setup_finds_the_nearest_cargo_and_mdbook_ancestor() {
    let binary = env!("CARGO_BIN_EXE_habeas");
    for present in [
        ["Cargo.toml"].as_slice(),
        ["book.toml"].as_slice(),
        [].as_slice(),
    ] {
        let temp = TempDir::new().unwrap();
        for file in present {
            fs::write(temp.path().join(file), "").unwrap();
        }
        let nested = temp.path().join("nested");
        fs::create_dir_all(&nested).unwrap();
        let output = Command::new(binary)
            .args(["setup", "--path", env!("CARGO_MANIFEST_DIR")])
            .current_dir(&nested)
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{present:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("cannot find a project with Cargo.toml and book.toml"),
            "{present:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let split = TempDir::new().unwrap();
    fs::write(
        split.path().join("Cargo.toml"),
        "[package]\nname='split'\nversion='0.1.0'\n",
    )
    .unwrap();
    fs::create_dir_all(split.path().join("book/child")).unwrap();
    fs::write(split.path().join("book/book.toml"), "[book]\nsrc='md'\n").unwrap();
    let result = Command::new(binary)
        .arg("setup")
        .current_dir(split.path().join("book/child"))
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("cannot find a project with Cargo.toml and book.toml")
    );

    let temp = fixture();
    let project = temp.path();
    let nested = project.join("src/nested");
    fs::create_dir_all(&nested).unwrap();
    run(&nested, &["setup", "--path", env!("CARGO_MANIFEST_DIR")]);
    assert!(project.join("tests/habeas.rs").is_file());
    assert!(project.join("md/habeas.css").is_file());
    assert!(!nested.join("tests").exists());
}
