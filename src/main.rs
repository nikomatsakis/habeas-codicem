use clap::{ArgGroup, Parser, Subcommand};
use std::error::Error;
use std::io;
use std::io::Write;
use std::path::PathBuf;

mod hook;
mod setup;

// {impl}`requirements.cli.clap`
#[derive(Parser)]
#[command(name = "habeas", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

// {impl}`requirements.authoring.invocation.alias`
#[derive(Subcommand)]
enum Command {
    /// Check saved requirement and review evidence for the current project.
    Validate,
    /// Run nextest with independent LLVM coverage for each test process.
    Coverage {
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Check saved file and function coverage, without running tests or a model.
    CoverageCheck,
    /// Collect coverage for the full workspace, then check its coverage policy.
    Test,
    #[command(hide = true)]
    CoverageProcess {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    Mdbook {
        #[command(subcommand)]
        command: Option<MdbookCommand>,
    },
    Setup {
        #[arg(long, value_name = "crate-dir")]
        path: Option<PathBuf>,
    },
    Status {
        /// List stale evidence with a brief reason per file.
        #[arg(long)]
        stale: bool,
        /// List missing evidence files.
        #[arg(long)]
        missing: bool,
        /// List evidence with a false determination, including stale records.
        #[arg(long = "false")]
        failed: bool,
        #[arg(long)]
        all: bool,
        /// Show the detailed report, including validation findings and FIXME entries.
        #[arg(long)]
        verbose: bool,
        /// A full requirement or example name, or a definition glob.
        selection: Option<String>,
    },
    Info {
        /// A full requirement or example name, or a definition glob.
        selection: String,
    },
    // The single-subject syntax, its alias, and the `--all` exclusions.
    // `--config <name>` selects a configuration for this invocation.
    // Category filters select a subset; `--force` reassesses current records.
    // `--stdout` implies `--force`, so it excludes category filters.
    // `--policy <name>` selects the assessment policy for every form.
    #[command(alias = "author-evidence", group(ArgGroup::new("author_target").required(false).multiple(false).args(["subject", "all"])))]
    Author {
        #[arg(required_unless_present_any = ["all", "stale", "missing"])]
        subject: Option<String>,
        /// Author all requirement and example evidence needing attention.
        #[arg(long, conflicts_with = "stdout")]
        all: bool,
        #[arg(long)]
        config: Option<String>,
        /// Write evidence JSON to stdout instead of updating its file.
        #[arg(long)]
        stdout: bool,
        /// Show the stored rationale for false judgments.
        #[arg(short, long)]
        verbose: bool,
        /// Assess only existing evidence needing reassessment.
        #[arg(long, conflicts_with_all = ["force", "stdout"])]
        stale: bool,
        /// Assess only subjects whose evidence file is absent.
        #[arg(long, conflicts_with_all = ["force", "stdout"])]
        missing: bool,
        /// Assess every selected subject, including those with current evidence.
        #[arg(long)]
        force: bool,
        /// `confirm` checks an initial true or FIXME result with one more
        /// independent assessment. `once` records a single assessment.
        #[arg(long, value_name = "name")]
        policy: Option<habeas::config::AssessmentPolicy>,
    },
    /// Update evidence after moving files, outline nodes, or definitions.
    Refactor {
        /// `<old>=<new>`: a file or directory path, a `<file>#<selector>`
        /// node, or a definition name.
        #[arg(long = "map", value_name = "old=new", required = true)]
        mappings: Vec<String>,
        /// Report what would change without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        command: HookCommand,
    },
}

#[derive(Subcommand)]
// {cite}`habeas:util`
enum MdbookCommand {
    Supports { renderer: String },
    Render,
}

#[derive(Subcommand)]
// {cite}`habeas:util`
enum HookCommand {
    SessionStart,
}

// {impl}`requirements.authoring.concurrency.execution`
// {impl}`requirements.authoring.reassessment.assessment_kind`
// {impl}`requirements.cli.status`
// {impl}`requirements.cli.fixme_issues`
// {impl}`requirements.authoring.invocation`
// {impl}`requirements.authoring.refresh`
// {impl}`requirements.authoring.concurrency`
// {impl}`requirements.cli.clap`
// {impl}`requirements.authoring.batch`
fn main() -> Result<(), Box<dyn Error>> {
    if std::env::current_exe()?
        .file_stem()
        .is_some_and(|name| name == "habeas-rustc")
    {
        std::process::exit(habeas::execution_coverage::compile_process(
            &std::env::args_os().skip(1).collect::<Vec<_>>(),
        )?);
    }
    let cli = Cli::parse();
    // Commands other than `author` load only the evidence settings, so status
    // and book rendering never need authoring configuration or credentials.
    // Only commands that resolve evidence inputs use the workspace evidence
    // path policy; setup, the session-start hook, and support queries do not.
    // `status` and `info` render the validation report, which records an
    // invalid workspace file as one finding and still runs the other checks,
    // so they must not stop here.
    if !matches!(
        cli.command,
        Command::Mdbook {
            command: Some(MdbookCommand::Supports { .. } | MdbookCommand::Render)
        } | Command::Setup { .. }
            | Command::Coverage { .. }
            | Command::CoverageCheck
            | Command::Validate
            | Command::Test
            | Command::CoverageProcess { .. }
            | Command::Hook { .. }
            | Command::Status { .. }
            | Command::Info { .. }
    ) {
        habeas::config::load_workspace_evidence(&std::env::current_dir()?)?;
    }
    match cli.command {
        Command::Validate => validate(),
        Command::Coverage { args } => {
            std::process::exit(habeas::execution_coverage::run(
                &setup::project_root()?,
                &args,
            )?);
        }
        Command::CoverageCheck => {
            let report = habeas::execution_coverage::check(&setup::project_root()?)?;
            print!("{}", report.text);
            std::process::exit(i32::from(!report.passed));
        }
        Command::Test => {
            std::process::exit(habeas::execution_coverage::test(&setup::project_root()?)?);
        }
        Command::CoverageProcess { args } => {
            std::process::exit(habeas::execution_coverage::collect_process(&args)?);
        }
        Command::Mdbook { command: None } => {
            let (context, mut book) = mdbook_preprocessor::parse_input(io::stdin())?;
            habeas::preprocess_book(&mut book, &context.root)?;
            habeas::rustdocs::preprocess(&mut book, &context.root, &context.config)?;
            serde_json::to_writer(io::stdout().lock(), &book)?;
            Ok(())
        }
        Command::Mdbook {
            command: Some(MdbookCommand::Render),
        } => {
            let context = mdbook_renderer::RenderContext::from_json(io::stdin())?;
            habeas::rustdocs::render(context)?;
            Ok(())
        }
        Command::Mdbook {
            command: Some(MdbookCommand::Supports { renderer }),
        } => {
            if renderer == "html" {
                Ok(())
            } else {
                std::process::exit(1)
            }
        }
        Command::Setup { path } => setup::run(path.as_deref()),
        Command::Status {
            stale,
            missing,
            failed,
            all,
            selection,
            verbose,
        } => {
            let root = setup::project_root()?;
            io::stdout().lock().write_all(
                habeas::status_markdown_with_filter(
                    &root,
                    all,
                    selection.as_deref(),
                    verbose,
                    &habeas::GithubIssues::from_env(&root),
                    habeas::EvidenceFilter {
                        stale,
                        missing,
                        failed,
                    },
                )?
                .as_bytes(),
            )?;
            Ok(())
        }
        Command::Refactor { mappings, dry_run } => {
            let root = setup::project_root()?;
            match habeas::refactor(&root, &mappings, dry_run) {
                Ok(report) => {
                    io::stdout().lock().write_all(report.as_bytes())?;
                    Ok(())
                }
                Err(habeas::RefactorError::Usage(message)) => {
                    use clap::CommandFactory;
                    Cli::command()
                        .error(clap::error::ErrorKind::ValueValidation, message)
                        .exit()
                }
                Err(habeas::RefactorError::Io(error)) => Err(error.into()),
            }
        }
        Command::Info { selection } => {
            let root = setup::project_root()?;
            io::stdout()
                .lock()
                .write_all(habeas::info_markdown(&root, &selection)?.as_bytes())?;
            Ok(())
        }
        Command::Author {
            subject,
            all,
            config,
            stdout,
            verbose,
            stale,
            missing,
            force,
            policy,
        } => {
            let root = setup::project_root()?;
            // Tokio's fixed worker pool is shared by all async assessments.
            let runtime = tokio::runtime::Runtime::new()?;
            // `sites:<full-name>` without a site authors every site review of
            // the requirement, as a batch.
            let sites_of = subject
                .as_deref()
                .and_then(|subject| subject.strip_prefix("sites:"))
                .filter(|rest| !rest.contains('/'));
            if all || sites_of.is_some() || subject.is_none() {
                if stdout && sites_of.is_some() {
                    return Err(io::Error::other(
                        "--stdout requires a single subject; sites:<full-name> names every site review of a requirement",
                    )
                    .into());
                }
                let options = habeas::authoring::AuthoringOptions {
                    verbose,
                    policy,
                    force,
                    filter: habeas::EvidenceFilter {
                        stale,
                        missing,
                        failed: false,
                    },
                };
                let outcome = match sites_of {
                    Some(requirement) => {
                        runtime.block_on(habeas::authoring::author_sites_with_options(
                            &root,
                            requirement,
                            config.as_deref(),
                            options,
                        ))?
                    }
                    None => runtime.block_on(habeas::authoring::author_all_with_options(
                        &root,
                        config.as_deref(),
                        options,
                    ))?,
                };
                let mut summary = format!(
                    "{} authored; {} skipped as current; {} failed",
                    outcome.completed.len(),
                    outcome.unchanged,
                    outcome.failures.len()
                );
                if let Some(policy) = outcome.policy {
                    summary.push_str(&format!("; policy {policy}"));
                }
                println!("{summary}");
                if outcome.cancelled && outcome.failures.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "evidence authoring cancelled",
                    )
                    .into());
                }
                if !outcome.failures.is_empty() {
                    return Err(io::Error::other(
                        "evidence authoring failed for one or more subjects; see diagnostics above",
                    )
                    .into());
                }
                return Ok(());
            }
            let output = if stdout {
                habeas::authoring::EvidenceOutput::Stdout
            } else {
                habeas::authoring::EvidenceOutput::File
            };
            let subject = subject.expect("clap requires a subject or --all");
            let outcome = runtime.block_on(habeas::authoring::author_evidence_with_options(
                &root,
                &subject,
                config.as_deref(),
                output,
                habeas::authoring::AuthoringOptions {
                    verbose,
                    policy,
                    force,
                    filter: habeas::EvidenceFilter {
                        stale,
                        missing,
                        failed: false,
                    },
                },
            ))?;
            // Current or excluded evidence is kept without a model.
            let Some(outcome) = outcome else {
                println!(
                    "{subject}: evidence is current or outside the selected categories; 1 skipped (use --force to reassess)"
                );
                return Ok(());
            };
            let mut summary = format!(
                "{}: {} / {}; policy {}; 0 skipped as current",
                outcome.subject, outcome.backend, outcome.model, outcome.policy,
            );
            if matches!(outcome.determination, habeas::judgment::Judgment::Fixme(_)) {
                summary.push_str(" — FIXME");
            }
            if let Some(path) = outcome.evidence_path {
                println!(
                    "{summary}\nEvidence: {}\nUsage: {}",
                    path.display(),
                    outcome.usage_path.display()
                );
            } else {
                eprintln!(
                    "{summary}\nEvidence: stdout\nUsage: {}",
                    outcome.usage_path.display()
                );
            }
            Ok(())
        }
        Command::Hook {
            command: HookCommand::SessionStart,
        } => hook::session_start(),
    }
}

// {impl}`requirements.integration.validate`
fn validate() -> Result<(), Box<dyn Error>> {
    let root = setup::find_project_root(&std::env::current_dir()?)
        .ok_or("cannot find Cargo and mdBook project root")?;
    let report = habeas::validate_repository(&root)?;
    if !report.errors.is_empty() {
        eprintln!(
            "Habeas validation failed ({} requirements, {} examples, {} evidence files, {} errors):\n- {}\n\nRun `habeas author --all` to author missing or outdated evidence using the configured model, then address any reported gaps and rerun the tests. Do not write evidence judgments or snapshots by hand.",
            report.requirements,
            report.examples,
            report.evidence_files,
            report.errors.len(),
            report.errors.join("\n- ")
        );
        std::process::exit(1);
    }
    Ok(())
}
