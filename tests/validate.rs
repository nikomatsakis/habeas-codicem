//! `habeas::validate()` reads the process's current directory, so each case
//! runs it in a child copy of this test binary started in a fixture project.

mod common;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const CHILD: &str = "HABEAS_VALIDATE_CHILD";

/// Runs `habeas::validate()` when started as the child process; otherwise
/// does nothing, so the ordinary test run ignores it.
// {test}`requirements.integration.validate`
#[test]
fn validate_child() {
    if std::env::var_os(CHILD).is_some() {
        let observed = std::env::var_os("VALIDATE_COLLECTOR_OBSERVATION").map(|_| {
            let expected = if std::env::var("VALIDATE_MISMATCH").as_deref() == Ok("true") {
                "different dependency"
            } else {
                concat!(env!("CARGO_MANIFEST_DIR"), "@", env!("CARGO_PKG_VERSION"))
            };
            assert_eq!(std::env::var("HABEAS_VALIDATOR_SOURCE").unwrap(), expected);
            let validator = std::env::var_os("HABEAS_RELEASE_VALIDATOR").unwrap();
            assert_eq!(
                fs::read(validator).unwrap(),
                fs::read(std::env::var_os("EXPECTED_COLLECTOR").unwrap()).unwrap()
            );
            let profile = std::path::PathBuf::from(std::env::var_os("LLVM_PROFILE_FILE").unwrap());
            let directory = profile.parent().unwrap().to_owned();
            let before = fs::read_dir(&directory).unwrap().count();
            (directory, before)
        });
        habeas::validate();
        if let Some((directory, before)) = observed {
            assert_eq!(
                fs::read_dir(directory).unwrap().count(),
                before,
                "release validation must not create instrumented process profiles"
            );
            fs::write("collector-validation-observed", "ok").unwrap();
        }
    }
}

// {test}`requirements.integration.validate.optimized`
#[test]
fn coverage_runner_hands_its_release_validator_to_the_consumer() {
    let release = std::env::var_os("HABEAS_RELEASE_VALIDATOR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let status = Command::new("cargo")
                .args(["build", "--release", "--bin", "habeas"])
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .env_remove("RUSTC_WORKSPACE_WRAPPER")
                .env_remove("CARGO_TARGET_DIR")
                .status()
                .unwrap();
            assert!(status.success());
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target/release/habeas")
        });
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("md")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='validator-consumer'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    fs::write(root.join("book.toml"), "[book]\nsrc='md'\n").unwrap();
    fs::write(root.join("md/SUMMARY.md"), "# Summary\n").unwrap();
    fs::write(
        root.join("src/lib.rs"),
        r#"
// {test}`rules.validation`
#[test]
fn validate_consumer() {
    let mut child = std::process::Command::new(std::env::var_os("VALIDATE_TEST_BINARY").unwrap());
    child.args(["--exact", "validate_child", "--nocapture"])
        .env("HABEAS_VALIDATE_CHILD", "1")
        .env("VALIDATE_COLLECTOR_OBSERVATION", "1");
    if std::env::var("VALIDATE_MISMATCH").as_deref() == Ok("true") {
        child.env("HABEAS_VALIDATOR_SOURCE", "different dependency")
            .env("CARGO_TARGET_DIR", std::env::var_os("VALIDATE_FALLBACK_TARGET").unwrap());
    } else {
        child.env("CARGO", "must-not-build-a-validator");
    }
    let output = child.output().unwrap();
    assert!(output.status.success(), "{output:?}");
}
"#,
    )
    .unwrap();
    common::coverage_setup(root);
    fs::write(
        root.join("md/rules.md"),
        ":::{req} validation\nThe consumer validates its evidence.\n:::\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("evidence")).unwrap();
    fs::write(
        root.join("evidence/rules.validation.json"),
        serde_json::json!({
            "requirement": "The consumer validates its evidence.",
            "determination": true,
            "rationale": "Fixture evidence for testing validator dispatch.",
            "references": habeas::reference_set_digest_for(root, "rules.validation").unwrap(),
            "inputs": [habeas::outline_input(root, "src/lib.rs", "fn[validate_consumer]").unwrap()]
        })
        .to_string(),
    )
    .unwrap();
    let mut command = Command::new(&release);
    command
        .args(["coverage", "--", "-E", "test(validate_consumer)"])
        .current_dir(root)
        .env("VALIDATE_TEST_BINARY", std::env::current_exe().unwrap())
        .env("EXPECTED_COLLECTOR", &release)
        .env(
            "VALIDATE_FALLBACK_TARGET",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target"),
        )
        .env("CARGO_NET_OFFLINE", "true");
    for name in [
        "HABEAS_RELEASE_VALIDATOR",
        "HABEAS_VALIDATOR_SOURCE",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
        "RUSTC_WORKSPACE_WRAPPER",
        "HABEAS_PREVIOUS_WORKSPACE_WRAPPER",
        "HABEAS_COVERAGE_RUN",
        "HABEAS_COVERAGE_FEATURE_LEDGER",
    ] {
        command.env_remove(name);
    }
    for mismatch in [false, true] {
        let _ = fs::remove_file(root.join("collector-validation-observed"));
        let output = command
            .env("VALIDATE_MISMATCH", mismatch.to_string())
            .output()
            .unwrap();
        assert!(output.status.success(), "mismatch={mismatch}: {output:?}");
        assert_eq!(
            fs::read_to_string(root.join("collector-validation-observed")).unwrap(),
            "ok"
        );
    }
}

// {cite}`habeas:util`
/// Runs [`validate_child`] in `cwd`, with Habeas state directed to `state`.
fn validate_in(cwd: &Path, state: &Path) -> Output {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "validate_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .current_dir(cwd)
        .env(CHILD, "1")
        .env("HABEAS_RELEASE_VALIDATOR", env!("CARGO_BIN_EXE_habeas"))
        .env(
            "HABEAS_VALIDATOR_SOURCE",
            concat!(env!("CARGO_MANIFEST_DIR"), "@", env!("CARGO_PKG_VERSION")),
        )
        .env("XDG_STATE_HOME", state)
        .env("XDG_CONFIG_HOME", state)
        .env("HOME", state)
        .output()
        .unwrap()
}

// {test}`requirements.integration.validate`
// {test}`requirements.integration.validate.optimized`
// {test}`requirements.test-coverage.check.guidance`
#[test]
fn validate_fails_the_test_with_every_error_and_authoring_instructions() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("project");
    let state = temp.path().join("state");
    fs::create_dir_all(root.join("md")).unwrap();
    fs::create_dir_all(root.join("src/nested")).unwrap();
    fs::create_dir_all(root.join("evidence")).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"fixture\"\n").unwrap();
    fs::write(root.join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
    fs::write(
        root.join("md/rules.md"),
        ":::{req} ready\nReady.\n:::\n\n:::{req} broken\nBroken.\n:::\n",
    )
    .unwrap();
    fs::write(root.join("evidence/rules.broken.json"), "{broken").unwrap();

    // Validation starts from a nested directory and finds the project.
    let output = validate_in(&root.join("src/nested"), &state);
    assert!(!output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = format!("{stdout}{stderr}");
    assert!(message.contains("Habeas validation failed"), "{message}");
    assert!(message.contains("rules.ready"), "{message}");
    assert!(message.contains("evidence/rules.broken.json"), "{message}");
    assert!(
        message.contains("Run `habeas author --all`")
            && message.contains("address any reported gaps and rerun the tests"),
        "{message}"
    );
    // Validation never authors: no evidence or usage history is written.
    assert_eq!(fs::read_dir(root.join("evidence")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&state).unwrap().count(), 0);

    // Repeating validation gives the same result.
    let again = validate_in(&root, &state);
    assert_eq!(
        format!(
            "{}{}",
            String::from_utf8_lossy(&again.stdout),
            String::from_utf8_lossy(&again.stderr)
        )
        .lines()
        .filter(|line| line.starts_with("- "))
        .collect::<Vec<_>>(),
        message
            .lines()
            .filter(|line| line.starts_with("- "))
            .collect::<Vec<_>>()
    );

    common::coverage_setup(&root);

    // Valid evidence passes.
    fs::write(root.join("md/rules.md"), ":::{req} ready\nReady.\n:::\n").unwrap();
    fs::remove_file(root.join("evidence/rules.broken.json")).unwrap();
    fs::write(
        root.join("evidence/rules.ready.json"),
        serde_json::json!({
            "requirement": "Ready.",
            "determination": true,
            "rationale": "Reviewed.",
            "references": habeas::reference_set_digest_for(&root, "rules.ready").unwrap(),
            "inputs": []
        })
        .to_string(),
    )
    .unwrap();
    let output = validate_in(&root, &state);
    assert!(output.status.success(), "{output:?}");
    assert!(
        !root.join("target/habeas/coverage").exists(),
        "static validation needs no execution data"
    );
}

// {test}`requirements.integration.validate.installed`
// {test}`requirements.integration.validate.optimized`
#[cfg(unix)]
#[test]
fn standalone_test_builds_the_dependency_validator_for_the_consumer() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname='consumer'\n").unwrap();
    fs::write(root.join("book.toml"), "[book]\n").unwrap();
    let cargo = root.join("cargo");
    fs::write(&cargo, "#!/bin/sh\npwd > cwd\nprintf '%s\\n' \"$@\" > args\necho 'consumer evidence is stale' >&2\nexit 1\n").unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "validate_child", "--nocapture"])
        .current_dir(&root)
        .env(CHILD, "1")
        .env("CARGO", cargo)
        .env("CARGO_TARGET_DIR", root.join("build cache"))
        .env("HABEAS_RELEASE_VALIDATOR", root.join("wrong-version"))
        .env("HABEAS_VALIDATOR_SOURCE", "different dependency")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("consumer evidence is stale"));
    assert_eq!(
        fs::read_to_string(root.join("cwd")).unwrap().trim(),
        root.to_str().unwrap()
    );
    let args = fs::read_to_string(root.join("args")).unwrap();
    let args: Vec<_> = args.lines().collect();
    assert!(args.contains(&"--release"));
    assert!(args.windows(2).any(|pair| pair
        == [
            "--manifest-path",
            concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")
        ]));
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--target-dir", root.join("build cache").to_str().unwrap()])
    );
    assert!(args.ends_with(&["--", "validate"]));
    // Exercise successful fallback dispatch and real consumer validation too.
    fs::create_dir_all(root.join("md")).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("evidence")).unwrap();
    fs::write(root.join("book.toml"), "[book]\nsrc='md'\n").unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
    common::coverage_setup(&root);
    fs::write(
        &root.join("cargo"),
        "#!/bin/sh\npwd > cwd\nprintf '%s\\n' \"$@\" > args\nexec \"$TEST_VALIDATOR\" validate\n",
    )
    .unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "validate_child", "--nocapture"])
        .current_dir(&root)
        .env(CHILD, "1")
        .env("CARGO", root.join("cargo"))
        .env("TEST_VALIDATOR", env!("CARGO_BIN_EXE_habeas"))
        .env("HABEAS_RELEASE_VALIDATOR", root.join("wrong-version"))
        .env("HABEAS_VALIDATOR_SOURCE", "different dependency");
    let valid = child.output().unwrap();
    assert!(valid.status.success(), "{valid:?}");
    fs::write(root.join("evidence/broken.json"), "{").unwrap();
    let invalid = child.output().unwrap();
    assert!(!invalid.status.success(), "{invalid:?}");
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("evidence/broken.json"));
    assert!(
        fs::read_to_string(root.join("args"))
            .unwrap()
            .lines()
            .any(|arg| arg == "--release")
    );
}

// {test}`requirements.integration.validate.optimized`
#[cfg(unix)]
#[test]
fn matching_collector_validates_the_consumer_without_cargo() {
    use std::os::unix::fs::PermissionsExt;
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let validator = root.join("release validator");
    fs::write(&validator, "#!/bin/sh\npwd > cwd\nprintf '%s\\n' \"$@\" > args\nif test -f stale; then echo 'consumer evidence is stale' >&2; exit 1; fi\n").unwrap();
    fs::set_permissions(&validator, fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "validate_child", "--nocapture"])
        .current_dir(&root)
        .env(CHILD, "1")
        .env("HABEAS_RELEASE_VALIDATOR", validator)
        .env(
            "HABEAS_VALIDATOR_SOURCE",
            concat!(env!("CARGO_MANIFEST_DIR"), "@", env!("CARGO_PKG_VERSION")),
        )
        .env("CARGO", root.join("must not invoke cargo"));
    assert!(child.output().unwrap().status.success());
    assert_eq!(fs::read_to_string(root.join("args")).unwrap(), "validate\n");
    assert_eq!(
        fs::read_to_string(root.join("cwd")).unwrap().trim(),
        root.to_str().unwrap()
    );
    fs::write(root.join("stale"), "").unwrap();
    let failure = child.output().unwrap();
    assert!(!failure.status.success());
    assert!(String::from_utf8_lossy(&failure.stderr).contains("consumer evidence is stale"));
}

// {test}`requirements.integration.validate.installed`
#[cfg(unix)]
#[test]
// {test}`requirements.integration.validate.optimized`
fn path_validator_requires_crates_io_and_an_exact_successful_version_probe() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("Cargo.toml"), "[package]\nname='consumer'\n").unwrap();
    fs::write(root.join("book.toml"), "[book]\n").unwrap();
    let cargo = root.join("cargo");
    fs::write(
        &cargo,
        r#"#!/bin/sh
if test "$1" = pkgid; then
    test "$2" = --frozen && test "$3" = "habeas@$DEP_VERSION" || exit 2
    printf '%s\n' "$PACKAGE_ID"
    exit "$PKGID_STATUS"
fi
test "$1" = run || exit 2
echo build >> calls
"#,
    )
    .unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let cli = root.join("habeas");
    fs::write(
        &cli,
        r#"#!/bin/sh
echo "$1" >> calls
case "$1" in
    --version) echo "$REPORTED_VERSION"; exit "$PROBE_STATUS" ;;
    validate) echo 'cached CLI validation failed' >&2; exit 1 ;;
    *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();

    let version = env!("CARGO_PKG_VERSION");
    let matching = format!("habeas {version}");
    let registry =
        format!("registry+https://github.com/rust-lang/crates.io-index#habeas@{version}");
    let alternate_registry = format!("registry+https://example.org/index#habeas@{version}");
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "validate_child", "--nocapture"])
        .current_dir(root)
        .env(CHILD, "1")
        .env("CARGO", cargo)
        .env("DEP_VERSION", version)
        .env("PATH", root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env_remove("HABEAS_RELEASE_VALIDATOR");
    let calls = root.join("calls");
    for (source, reported, pkgid_status, probe_status, expected) in [
        (
            registry.as_str(),
            matching.as_str(),
            "0",
            "0",
            "--version\nvalidate\n",
        ),
        (&registry, "habeas 0.0.0", "0", "0", "--version\nbuild\n"),
        (&registry, &matching, "0", "1", "--version\nbuild\n"),
        (&registry, &matching, "1", "0", "build\n"),
        (&alternate_registry, &matching, "0", "0", "build\n"),
        (
            "path+file:///checkout#habeas",
            &matching,
            "0",
            "0",
            "build\n",
        ),
        (
            "git+https://example.org/habeas#habeas",
            &matching,
            "0",
            "0",
            "build\n",
        ),
    ] {
        fs::write(&calls, "").unwrap();
        let output = child
            .env("PACKAGE_ID", source)
            .env("REPORTED_VERSION", reported)
            .env("PKGID_STATUS", pkgid_status)
            .env("PROBE_STATUS", probe_status)
            .output()
            .unwrap();
        assert_eq!(fs::read_to_string(&calls).unwrap(), expected);
        if expected.ends_with("validate\n") {
            assert!(!output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("cached CLI validation failed")
            );
        } else {
            assert!(output.status.success(), "{output:?}");
        }
    }

    fs::remove_file(cli).unwrap();
    fs::write(&calls, "").unwrap();
    let missing = child.env("PACKAGE_ID", &registry).output().unwrap();
    assert!(missing.status.success(), "{missing:?}");
    assert_eq!(fs::read_to_string(calls).unwrap(), "build\n");
}

// {test}`requirements.integration.validate.test_annotations`
#[test]
fn unmarked_tests_fail_validation_with_their_locations() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("project");
    let state = temp.path().join("state");
    fs::create_dir_all(root.join("md")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = 'fixture'\n").unwrap();
    fs::write(root.join("book.toml"), "[book]\nsrc = 'md'\n").unwrap();
    common::coverage_setup(&root);
    let output = validate_in(&root, &state);
    assert!(output.status.success(), "{output:?}");
    fs::write(
        root.join("tests/items.rs"),
        "#[test]\nfn first() {}\n#[tokio::test]\nasync fn second() {}\n",
    )
    .unwrap();
    fs::write(root.join("tests/another.rs"), "#[test]\nfn third() {}\n").unwrap();
    for _ in 0..2 {
        let output = validate_in(&root, &state);
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let findings: Vec<_> = stderr
            .lines()
            .filter(|line| line.starts_with("- "))
            .collect();
        assert_eq!(
            findings,
            [
                "- tests/another.rs:2: test function third has no {test} annotation",
                "- tests/items.rs:2: test function first has no {test} annotation",
                "- tests/items.rs:4: test function second has no {test} annotation",
            ]
        );
    }
}

// {test}`requirements.integration.validate`
#[test]
fn validate_fails_outside_a_cargo_and_mdbook_project() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let output = validate_in(temp.path(), temp.path());
    assert!(!output.status.success(), "{output:?}");
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        message.contains("cannot find Cargo and mdBook project root"),
        "{message}"
    );
}
