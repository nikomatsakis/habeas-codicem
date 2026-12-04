use std::collections::{BTreeMap, BTreeSet};

type RoundFindings = BTreeMap<String, Vec<super::corrections::Finding>>;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tokio::sync::watch;
use tokio::task::JoinSet;

use super::progress::BatchProgress;
use super::{
    AuthoringOptions, AuthoringOutcome, AuthoringSubject, PendingAssessment, prepare_assessment,
};
use crate::DefinitionKind;
use crate::config::{self, AssessmentPolicy};
use crate::evidence::{InspectionProgress, RepositoryInspection, inspect_repository_with_progress};
use crate::index::{EvidenceState, LoadedDetailEvidence};

pub struct BatchOutcome {
    pub completed: Vec<AuthoringOutcome>,
    pub failures: Vec<(String, String)>,
    /// Selected subjects skipped because their evidence is current.
    pub unchanged: usize,
    /// Orphaned review files deleted, relative to the project.
    pub deleted: Vec<String>,
    /// The policy assessments ran under, when any ran.
    pub policy: Option<AssessmentPolicy>,
    /// Whether the batch was cancelled before it finished.
    pub cancelled: bool,
}

/// The inspection phase that selects definitions and citation reviews.
const SELECTION_STAGE: &str = "selecting assessments";

pub async fn author_all(root: &Path, selection: Option<&str>) -> io::Result<BatchOutcome> {
    author_all_with_options(root, selection, AuthoringOptions::default()).await
}

pub async fn author_all_with_options(
    root: &Path,
    selection: Option<&str>,
    options: AuthoringOptions,
) -> io::Result<BatchOutcome> {
    run_batch(root, selection, options, None).await
}

/// Authors the site reviews of one distributed requirement, as
/// `habeas author sites:<full-name>`, under the batch's refresh rules.
pub async fn author_sites_with_options(
    root: &Path,
    requirement: &str,
    selection: Option<&str>,
    options: AuthoringOptions,
) -> io::Result<BatchOutcome> {
    run_batch(root, selection, options, Some(requirement)).await
}

/// Runs a batch over every subject, or, with `sites_of`, over the site
/// reviews of one distributed requirement.
async fn run_batch(
    root: &Path,
    selection: Option<&str>,
    options: AuthoringOptions,
    sites_of: Option<&str>,
) -> io::Result<BatchOutcome> {
    let root = fs::canonicalize(root)?;
    let selector = sites_of
        .map(|r| format!("sites:{r}"))
        .unwrap_or_else(|| "--all".into());
    let history = super::history::History::start(&root, &selector, options, selection, false)?;
    let result = run_batch_recorded(&root, selection, options, sites_of, &history).await;
    history.finish(result, |batch| {
        if batch.cancelled {
            "cancelled"
        } else if batch.failures.is_empty() {
            "completed"
        } else {
            "failed"
        }
    })
}

async fn run_batch_recorded(
    root: &Path,
    selection: Option<&str>,
    options: AuthoringOptions,
    sites_of: Option<&str>,
    history: &super::history::History,
) -> io::Result<BatchOutcome> {
    let round_seq = history.round(None)?;
    let mut progress = BatchProgress::new(options.verbose, true);
    let mut inspection =
        inspect_repository_with_progress(&root, |update| progress.inspect(update))?;
    if !inspection.discovery_errors.is_empty() {
        return Err(io::Error::other(inspection.discovery_errors.join("\n")));
    }
    // A FIXME record whose acknowledging issue closed is stale.
    crate::github::add_issue_findings(
        &mut inspection,
        &crate::github::GithubIssues::from_env(&root),
    );
    if let Some(requirement) = sites_of
        && !inspection.sites.contains_key(requirement)
    {
        return Err(io::Error::other(format!(
            "sites:{requirement}: no distributed requirement named {requirement}"
        )));
    }
    // Orphaned reviews are deleted before, and independently of, any model
    // configuration.
    let deleted = if sites_of.is_none() {
        delete_orphaned_reviews(&root, &inspection)?
    } else {
        Vec::new()
    };
    for path in &deleted {
        progress.println(&format!("Deleted orphaned review {path}"));
    }
    // A site-only request excludes ordinary definitions before loading their evidence.
    if sites_of.is_some() {
        for (name, definition) in &inspection.definitions {
            if definition.kind != DefinitionKind::Term {
                let subject = AuthoringSubject::Definition(name.clone());
                history.select(
                    round_seq,
                    "initial",
                    &subject,
                    None,
                    assessment_kind(&inspection, &subject),
                    "filter",
                    false,
                    &[],
                    &[],
                )?;
            }
        }
    }
    let all = inspect_subjects(&root, &inspection, sites_of, &mut |update| {
        progress.inspect(update)
    });
    let mut subjects = Vec::new();
    let mut selections = BTreeMap::new();
    let mut unchanged = 0;
    for (subject, evidence) in all {
        let selected = options.force || !current(&evidence);
        let seq = record_selection(
            history,
            round_seq,
            "initial",
            &inspection,
            &subject,
            &evidence,
            if selected { "assess" } else { "keep" },
            options.force,
            &[],
        )?;
        if selected {
            selections.insert(subject.label(), seq);
            subjects.push(subject);
        } else {
            unchanged += 1;
            crate::evidence_format::convert_file(
                &subject.evidence_path(root),
                &crate::sdk::HabeasNode::review_subject(&subject),
            )?;
        }
    }
    let mut outcome = BatchOutcome {
        completed: Vec::new(),
        failures: Vec::new(),
        unchanged,
        deleted,
        policy: None,
        cancelled: false,
    };
    // With nothing to assess, no configuration or credentials are resolved.
    if subjects.is_empty() {
        return Ok(outcome);
    }
    let config = config::resolve_authoring(&root, selection)?;
    let concurrency = config.effective_concurrency();
    let policy = config.effective_policy(options.policy);
    outcome.policy = Some(policy);
    progress.println(&format!(
        "Authoring {} assessments under the {policy} policy with concurrency {concurrency}; {unchanged} current records skipped",
        subjects.len()
    ));
    let round = assess_round(
        &root,
        &inspection,
        subjects,
        options.force,
        &config,
        policy,
        &mut progress,
        &mut outcome,
        history,
        round_seq,
        &selections,
    )
    .await?;
    finish_corrections(
        &root,
        &config,
        policy,
        &mut progress,
        &mut outcome,
        round,
        history,
        round_seq,
    )
    .await?;
    progress.finish(outcome.cancelled);
    Ok(outcome)
}

/// Each round commits its evidence before this barrier. Inspect on both sides
/// of source edits so unrelated, previously stale evidence is left alone.
pub(super) async fn finish_corrections(
    root: &Path,
    config: &config::ResolvedAuthoringConfig,
    policy: AssessmentPolicy,
    progress: &mut BatchProgress,
    outcome: &mut BatchOutcome,
    mut round: RoundFindings,
    history: &super::history::History,
    mut round_seq: u64,
) -> io::Result<()> {
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let mut waiting = BTreeSet::new();
    while !outcome.cancelled {
        let mut proposed = BTreeSet::new();
        let mut edits = Vec::new();
        for (subject, findings) in std::mem::take(&mut round) {
            for finding in findings {
                eprintln!("{subject}: finding {}", finding.id);
                match finding.into_edit(&subject) {
                    Ok(edit) => {
                        proposed.insert(subject.clone());
                        edits.push(edit);
                    }
                    Err(instruction) => {
                        eprintln!("{subject}: paused for manual work: {instruction}");
                        waiting.insert(subject.clone());
                    }
                }
            }
        }
        if edits.is_empty() {
            break;
        }
        let inspect = || -> io::Result<_> {
            let mut inspection = crate::evidence::inspect_repository(root)?;
            crate::github::add_issue_findings(
                &mut inspection,
                &crate::github::GithubIssues::from_env(root),
            );
            if !inspection.discovery_errors.is_empty() {
                return Err(io::Error::other(inspection.discovery_errors.join("\n")));
            }
            let stale = inspect_subjects(root, &inspection, None, &mut |_| {});
            Ok((inspection, stale))
        };
        // Register the listener before scanning the pre-edit repository.
        tokio::select! {
            biased;
            _ = &mut interrupt => { outcome.cancelled = true; break; }
            _ = std::future::ready(()) => {}
        }
        let (original, before) = inspect()?;
        round_seq = history.round(Some(round_seq))?;
        let mut stale_before = BTreeSet::new();
        for (subject, evidence) in before {
            let fresh = current(&evidence);
            if !fresh {
                stale_before.insert(subject.label());
            }
            record_selection(
                history,
                round_seq,
                "before_edit",
                &original,
                &subject,
                &evidence,
                if fresh { "keep" } else { "defer" },
                false,
                &[],
            )?;
        }
        let repairs = tokio::select! {
            biased;
            _ = &mut interrupt => { outcome.cancelled = true; break; }
            repairs = super::corrections::apply(&original, &edits,history) => repairs?,
        };
        for (subject, reason) in repairs.outstanding {
            eprintln!("{subject}: paused with unapplied correction: {reason}");
            waiting.insert(subject);
        }
        if repairs.changed.is_empty() {
            for subject in proposed.difference(&waiting) {
                eprintln!(
                    "{subject}: paused; requested markers already present, no assessment inputs changed"
                );
            }
            break;
        }
        let (inspection, after) = inspect()?;
        let mut selections = BTreeMap::new();
        let mut retry = Vec::new();
        for (subject, evidence) in after {
            let label = subject.label();
            let fresh = current(&evidence);
            let selected = !fresh
                && (repairs.changed.contains(&label) || !stale_before.contains(&label))
                && !waiting.contains(&label)
                && subject.evidence_path(root).is_file();
            let seq = record_selection(
                history,
                round_seq,
                "after_edit",
                &inspection,
                &subject,
                &evidence,
                if selected {
                    "assess"
                } else if fresh {
                    "keep"
                } else {
                    "defer"
                },
                false,
                &repairs.events,
            )?;
            if selected {
                selections.insert(label, seq);
                retry.push(subject);
            }
        }
        let labels = retry
            .iter()
            .map(AuthoringSubject::label)
            .collect::<BTreeSet<_>>();
        for subject in proposed
            .difference(&waiting)
            .filter(|s| !labels.contains(*s))
        {
            eprintln!(
                "{subject}: paused; requested markers are present and assessment inputs are unchanged"
            );
        }
        if retry.is_empty() {
            break;
        }
        outcome.completed.retain(|a| !labels.contains(&a.subject));
        eprintln!("Reassessing {} subjects after reference edits", retry.len());

        tokio::select! {
            biased;
            _ = &mut interrupt => { outcome.cancelled = true; break; }
            _ = tokio::task::yield_now() => {}
        }
        round = assess_round(
            root,
            &inspection,
            retry,
            false,
            config,
            policy,
            progress,
            outcome,
            history,
            round_seq,
            &selections,
        )
        .await?;
    }
    Ok(())
}

// {impl}`requirements.authoring.concurrency`
async fn assess_round(
    root: &Path,
    inspection: &RepositoryInspection,
    subjects: Vec<AuthoringSubject>,
    force: bool,
    config: &config::ResolvedAuthoringConfig,
    policy: AssessmentPolicy,
    progress: &mut BatchProgress,
    outcome: &mut BatchOutcome,
    history: &super::history::History,
    round_seq: u64,
    selections: &BTreeMap<String, u64>,
) -> io::Result<RoundFindings> {
    let mut round = RoundFindings::new();
    let concurrency = config.effective_concurrency();
    let queued = subjects
        .iter()
        .map(|subject| {
            let label = subject.label();
            Ok((label.clone(), history.queue(selections[&label])?))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    history.event(
        "round_configured",
        serde_json::json!({"round_seq":round_seq,"concurrency":concurrency}),
    )?;
    progress.start_round(subjects.len());
    let mut subjects = subjects
        .into_iter()
        .map(|subject| (assessment_kind(inspection, &subject), subject))
        .collect::<Vec<_>>();
    let domain = inspection.authoring_domain()?;
    let mut warmup = CacheWarmup::default();
    let (warmed, mut warmed_kinds) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = JoinSet::new();
    let (cancel, cancellation) = watch::channel(None::<&'static str>);
    // The batch listens for interruption itself, so a signal arriving while no
    // assessment is waiting (between tasks, or while a record is written)
    // still stops the batch. Poll once now to register the listener before
    // any assessment starts; registered signals are kept until polled again.
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let mut listening = true;
    observe_interrupt(interrupt.as_mut(), &mut listening, &cancel).await;
    loop {
        // A signal received while the batch was busy stops further launches.
        observe_interrupt(interrupt.as_mut(), &mut listening, &cancel).await;
        while cancellation.borrow().is_none() && tasks.len() < concurrency {
            let Some((kind, subject, warms)) = warmup.next(&mut subjects) else {
                break;
            };
            let domain = domain.clone();
            let config = config.clone();
            let cancellation = cancellation.clone();
            let cancel = cancel.clone();
            let first_conversation_finished = warms.then(|| {
                let warmed = warmed.clone();
                Box::new(move || {
                    let _ = warmed.send(kind);
                }) as Box<dyn FnOnce() + Send>
            });
            let trace = queued[&subject.label()].clone();
            tasks.spawn(async move {
                let result = prepare_assessment(
                    domain,
                    &subject,
                    &config,
                    policy,
                    force,
                    cancellation,
                    first_conversation_finished,
                    trace,
                )
                .await;
                if let Err(error) = &result {
                    cancel_on_error(&cancel, error);
                }
                (kind, subject.label(), result)
            });
        }
        progress.refresh(tasks.len(), subjects.len());
        let joined = tokio::select! {
            biased;
            signal = &mut interrupt, if listening => {
                listening = false;
                if signal.is_ok() {
                    stop(&cancel);
                }
                continue;
            }
            Some(kind) = warmed_kinds.recv() => {
                warmup.warmed(kind);
                continue;
            }
            joined = tasks.join_next() => joined,
        };
        let Some(result) = joined else {
            break;
        };
        // A warming assessment signals before it finishes.
        while let Ok(kind) = warmed_kinds.try_recv() {
            warmup.warmed(kind);
        }
        let (label, result) = match result {
            Ok((kind, label, result)) => {
                warmup.finished(kind);
                (label, result)
            }
            Err(error) => {
                progress.failed("authoring task", &error);
                outcome
                    .failures
                    .push(("authoring task".into(), error.to_string()));
                continue;
            }
        };
        // ...and discards a judgment not yet written when it arrived.
        observe_interrupt(interrupt.as_mut(), &mut listening, &cancel).await;
        let result = match result {
            Ok(pending) => match stage_record(root, &pending) {
                Ok((file, path)) => {
                    // Preparation may involve slow filesystem writes. Observe
                    // cancellation again before committing the atomic replacement.
                    tokio::task::yield_now().await;
                    observe_interrupt(interrupt.as_mut(), &mut listening, &cancel).await;
                    match persist_record(file, path, &pending.record, &cancellation) {
                        Ok(path) => pending.persisted(path),
                        Err(error) => Err(pending.failed(error)),
                    }
                }
                Err(error) => Err(pending.failed(error)),
            },
            Err(error) => Err(error),
        };
        match result {
            Ok((assessment, findings)) => {
                if !findings.is_empty() {
                    round.insert(label, findings);
                }
                progress.completed(&assessment);
                outcome.completed.push(assessment);
            }
            Err(error) => {
                cancel_on_error(&cancel, &error);
                progress.failed(&label, &error);
                outcome.failures.push((label, error.to_string()));
            }
        }
    }
    if let Some(reason) = *cancellation.borrow() {
        let remaining = subjects.len();
        if remaining > 0 {
            let message = format!("{reason}; {remaining} assessments not started");
            progress.println(&format!("batch: {message}"));
            outcome.failures.push(("batch".into(), message));
        }
    }
    outcome.cancelled = cancellation.borrow().is_some();
    Ok(round)
}

/// The kind of a subject's assessment, whose system prompt every
/// assessment of that kind shares. Distributed and ordinary requirements
/// have different system prompts, while both retain the "requirement" usage label.
pub(super) fn record_selection(
    history: &super::history::History,
    round: u64,
    phase: &str,
    inspection: &RepositoryInspection,
    subject: &AuthoringSubject,
    evidence: &LoadedDetailEvidence,
    decision: &str,
    force: bool,
    edits: &[(String, crate::sdk::HabeasNode, u64)],
) -> io::Result<u64> {
    let kind = assessment_kind(inspection, subject);
    let causes = if evidence.state() == EvidenceState::Invalid {
        super::reassessment::selection_causes(inspection, subject).unwrap_or_default()
    } else {
        Vec::new()
    };
    let label = subject.label();
    let related: Vec<_> = edits
        .iter()
        .filter(|(owner, target, _)| {
            if owner == &label {
                return true;
            }
            let dependency = serde_json::json!(target);
            causes.iter().any(|cause| {
                cause.get("dependency") == Some(&dependency)
                    || cause.pointer("/attachment/node") == Some(&dependency)
            }) || match subject {
                AuthoringSubject::Site { file, item, .. }
                | AuthoringSubject::Citation { file, item } => {
                    target
                        == &crate::sdk::HabeasNode::from(&crate::inputs::InputSelector::Outline {
                            file: file.clone(),
                            item: item.clone(),
                        })
                        && evidence.state() == EvidenceState::Invalid
                }
                _ => false,
            }
        })
        .map(|(_, _, seq)| *seq)
        .collect();
    history.select(
        round,
        phase,
        subject,
        Some(evidence),
        kind,
        decision,
        force,
        &causes,
        &related,
    )
}
fn assessment_kind(inspection: &RepositoryInspection, subject: &AuthoringSubject) -> &'static str {
    match subject {
        AuthoringSubject::Definition(name) => {
            let Some(definition) = inspection.definitions.get(name) else {
                return "requirement";
            };
            if definition.kind == crate::DefinitionKind::Requirement
                && !crate::evidence::reviews_both_dimensions(definition)
            {
                "distributed requirement"
            } else {
                definition.kind.noun()
            }
        }
        AuthoringSubject::Citation { .. } => "citation review",
        AuthoringSubject::Site { .. } => "site review",
    }
}

/// Which assessment kinds have warmed their prompt cache: a kind's first
/// assessment starts alone, and the others of its kind wait until its first
/// conversation with a provider has finished, while other kinds proceed.
#[derive(Default)]
struct CacheWarmup {
    /// Kinds whose first assessment is running but has not yet finished a
    /// conversation with a provider.
    warming: std::collections::BTreeSet<&'static str>,
    /// Kinds whose cache an earlier provider request has written.
    warm: std::collections::BTreeSet<&'static str>,
}

impl CacheWarmup {
    /// Takes the first queued subject that may start now, and whether it
    /// warms its kind: a subject of a warm kind, or the first of a kind
    /// with none warming.
    fn next(
        &mut self,
        queue: &mut Vec<(&'static str, AuthoringSubject)>,
    ) -> Option<(&'static str, AuthoringSubject, bool)> {
        let index = queue
            .iter()
            .position(|(kind, _)| !self.warming.contains(kind))?;
        let (kind, subject) = queue.remove(index);
        let warms = !self.warm.contains(kind);
        if warms {
            self.warming.insert(kind);
        }
        Some((kind, subject, warms))
    }

    /// Records that a kind's first provider conversation has finished.
    fn warmed(&mut self, kind: &'static str) {
        self.warming.remove(kind);
        self.warm.insert(kind);
    }

    /// Records that an assessment of a kind finished. One that finished
    /// without a provider request warmed nothing, so another of its kind
    /// takes its place.
    fn finished(&mut self, kind: &'static str) {
        self.warming.remove(kind);
    }
}

/// Deletes each citation or site review whose item or site no longer exists,
/// returning their project-relative paths.
fn delete_orphaned_reviews(
    root: &Path,
    inspection: &RepositoryInspection,
) -> io::Result<Vec<String>> {
    let outlines = crate::inputs::OutlineCache::default();
    let mut expected = crate::citations::citation_items(
        root,
        &inspection.definitions,
        &inspection.references,
        &outlines,
    )
    .values()
    .map(|item| item.review_path())
    .collect::<std::collections::BTreeSet<_>>();
    expected.extend(
        inspection
            .sites
            .values()
            .flatten()
            .map(crate::sites::SiteItem::review_path),
    );
    let mut deleted = Vec::new();
    for directory in [crate::citations::CITATIONS_DIR, crate::sites::SITES_DIR] {
        let directory = root.join("evidence").join(directory);
        if !directory.is_dir() {
            continue;
        }
        // A listing failure aborts, so this is not a validation site.
        let mut failures = Vec::new();
        let files = crate::evidence::files_with_extension(root, &directory, "json", &mut failures);
        if !failures.is_empty() {
            return Err(io::Error::other(failures.join("\n")));
        }
        for file in files {
            let relative = crate::evidence::display_path(root, &file);
            if !expected.contains(&relative) {
                fs::remove_file(&file)?;
                deleted.push(relative);
            }
        }
    }
    Ok(deleted)
}

// {cite}`habeas:util`
/// Whether a record is current: valid, an accepted FIXME, or a false
/// judgment whose subject and inputs are unchanged.
fn current(evidence: &LoadedDetailEvidence) -> bool {
    matches!(
        evidence.state(),
        EvidenceState::Valid | EvidenceState::Fixme | EvidenceState::DeterminationFalse
    )
}

/// Whether one named subject's evidence is current, so that `--missing`
/// keeps it without resolving configuration. A subject naming no current
/// definition, item, or site is not current; its assessment reports it.
#[cfg(test)]
pub(super) fn subject_is_current(root: &Path, subject: &AuthoringSubject) -> io::Result<bool> {
    Ok(inspect_named(root, subject)?.1)
}
pub(super) fn inspect_named(
    root: &Path,
    subject: &AuthoringSubject,
) -> io::Result<(RepositoryInspection, bool, LoadedDetailEvidence)> {
    let mut inspection = crate::evidence::inspect_repository(root)?;
    if !inspection.discovery_errors.is_empty() {
        return Err(io::Error::other(inspection.discovery_errors.join("\n")));
    }
    // A FIXME record whose acknowledging issue closed is stale.
    crate::github::add_issue_findings(
        &mut inspection,
        &crate::github::GithubIssues::from_env(root),
    );
    let mut exists = true;
    let path = match subject {
        AuthoringSubject::Definition(name) => {
            if inspection
                .definitions
                .get(name)
                .is_none_or(|definition| definition.kind == DefinitionKind::Term)
            {
                exists = false;
            }
            format!("evidence/{name}.json")
        }
        AuthoringSubject::Citation { file, item } => {
            let path = crate::citations::review_path(file, item);
            let outlines = crate::inputs::OutlineCache::default();
            let items = crate::citations::citation_items(
                root,
                &inspection.definitions,
                &inspection.references,
                &outlines,
            );
            if !items.values().any(|item| item.review_path() == path) {
                exists = false;
            }
            path
        }
        AuthoringSubject::Site {
            requirement,
            file,
            item,
        } => {
            let path = crate::sites::review_path(requirement, file, item);
            if !inspection
                .sites
                .values()
                .flatten()
                .any(|site| site.review_path() == path)
            {
                exists = false;
            }
            path
        }
    };
    let evidence = LoadedDetailEvidence::load_path(root, &path, &inspection.report);
    Ok((inspection, exists && current(&evidence), evidence))
}

/// Selects the definitions, citation reviews, and site reviews needing
/// assessment, or with `sites_of` only that requirement's site reviews,
/// counting current records as unchanged, and reports selection as one
/// counted phase. With `force`, every subject is selected.
#[cfg(test)]
fn select_subjects(
    root: &Path,
    inspection: &RepositoryInspection,
    sites_of: Option<&str>,
    force: bool,
    progress: &mut dyn FnMut(InspectionProgress),
) -> (Vec<AuthoringSubject>, usize) {
    let all = inspect_subjects(root, inspection, sites_of, progress);
    let total = all.len();
    let selected: Vec<_> = all
        .into_iter()
        .filter(|(_, e)| force || !current(e))
        .map(|(s, _)| s)
        .collect();
    let unchanged = total - selected.len();
    (selected, unchanged)
}
fn inspect_subjects(
    root: &Path,
    inspection: &RepositoryInspection,
    sites_of: Option<&str>,
    progress: &mut dyn FnMut(InspectionProgress),
) -> Vec<(AuthoringSubject, LoadedDetailEvidence)> {
    let mut subjects = Vec::new();

    // Selection checks every definition and every item needing a citation
    // review; finding those items comes first, with an activity display.
    progress(InspectionProgress {
        stage: SELECTION_STAGE,
        completed: 0,
        total: None,
    });
    // Source items and opted-in book passages share the citation-review lifecycle.
    let outlines = crate::inputs::OutlineCache::default();
    let (definitions, items) = if sites_of.is_some() {
        (Default::default(), Default::default())
    } else {
        (
            inspection.definitions.iter().collect::<Vec<_>>(),
            crate::citations::citation_items(
                root,
                &inspection.definitions,
                &inspection.references,
                &outlines,
            ),
        )
    };
    let sites = inspection
        .sites
        .iter()
        .filter(|(name, _)| sites_of.is_none_or(|selected| selected == *name))
        .flat_map(|(_, sites)| sites)
        .collect::<Vec<_>>();
    let total = definitions.len() + items.len() + sites.len();
    let mut checked = 0;
    let mut advance = |progress: &mut dyn FnMut(InspectionProgress)| {
        progress(InspectionProgress {
            stage: SELECTION_STAGE,
            completed: checked,
            total: Some(total),
        });
        checked += 1;
    };
    advance(progress);
    for (name, definition) in definitions {
        if definition.kind != DefinitionKind::Term {
            let evidence = LoadedDetailEvidence::load(root, name, &inspection.report);
            // A current false judgment stays until its subject or inputs change.
            subjects.push((AuthoringSubject::Definition(name.clone()), evidence));
        }
        advance(progress);
    }
    for item in items.into_values() {
        let evidence =
            LoadedDetailEvidence::load_path(root, &item.review_path(), &inspection.report);
        subjects.push((
            AuthoringSubject::Citation {
                file: item.file,
                item: item.item,
            },
            evidence,
        ));
        advance(progress);
    }
    // Every site of a distributed requirement needs a review.
    for site in sites {
        let evidence =
            LoadedDetailEvidence::load_path(root, &site.review_path(), &inspection.report);
        subjects.push((
            AuthoringSubject::Site {
                requirement: site.requirement.clone(),
                file: site.file.clone(),
                item: site.item.clone(),
            },
            evidence,
        ));
        advance(progress);
    }
    subjects
}

fn cancel_on_error(cancel: &watch::Sender<Option<&'static str>>, error: &io::Error) {
    if error.kind() == io::ErrorKind::Interrupted {
        stop(cancel);
    }
}

/// Records an interruption that has already arrived, without waiting. The
/// first poll registers the listener.
async fn observe_interrupt(
    interrupt: std::pin::Pin<&mut impl std::future::Future<Output = io::Result<()>>>,
    listening: &mut bool,
    cancel: &watch::Sender<Option<&'static str>>,
) {
    if !*listening {
        return;
    }
    tokio::select! {
        biased;
        signal = interrupt => {
            *listening = false;
            if signal.is_ok() {
                stop(cancel);
            }
        }
        () = std::future::ready(()) => {}
    }
}

/// Signals every assessment and the launcher that the batch is stopping.
fn stop(cancel: &watch::Sender<Option<&'static str>>) {
    cancel.send_if_modified(|current| {
        if current.is_none() {
            *current = Some("evidence authoring cancelled");
            true
        } else {
            false
        }
    });
}

fn stage_record(
    root: &Path,
    pending: &PendingAssessment,
) -> io::Result<(tempfile::NamedTempFile, PathBuf)> {
    let path = pending.subject.evidence_path(root);
    let record = crate::evidence_format::criteria::subject_file(pending.record.clone())?;
    let parent = path.parent().expect("evidence parent");
    fs::create_dir_all(parent)?;
    // Other assessments may read the existing selectors while this one finishes.
    // Replace the complete file so those reads see either complete version.
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    writeln!(file, "{}", serde_json::to_string_pretty(&record)?)?;
    Ok((file, path))
}

fn persist_record(
    file: tempfile::NamedTempFile,
    path: PathBuf,
    record: &serde_json::Value,
    cancellation: &watch::Receiver<Option<&'static str>>,
) -> io::Result<PathBuf> {
    // The commit is atomic relative to cancellation notification: a commit
    // already holding this guard may finish, but none starts after cancellation.
    let _guard = crate::evidence_format::criteria::publication_lock(&path, record)?;
    let reason = cancellation.borrow();
    if let Some(reason) = *reason {
        return Err(io::Error::new(io::ErrorKind::Interrupted, reason));
    }
    crate::evidence_format::criteria::save_members(&path, record)?;
    file.persist(&path).map_err(|error| error.error)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    // {test}`requirements.authoring.batch`
    // {test}`requirements.authoring.persistence`
    #[test]
    fn cancellation_after_staging_prevents_replacement_but_preserves_committed_evidence() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("record.json");
        fs::write(&path, "old").unwrap();
        let staged = || {
            let mut file = tempfile::NamedTempFile::new_in(root.path()).unwrap();
            write!(file, "new").unwrap();
            file
        };
        let (cancel, receiver) = watch::channel(None);
        let file = staged();
        cancel.send(Some("cancelled")).unwrap();
        assert_eq!(
            persist_record(file, path.clone(), &serde_json::Value::Null, &receiver)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        cancel.send(None).unwrap();
        persist_record(staged(), path.clone(), &serde_json::Value::Null, &receiver).unwrap();
        cancel.send(Some("cancelled")).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "new");
    }

    // {test}`requirements.authoring.cache_warmup`
    #[test]
    fn each_kind_starts_one_assessment_until_its_first_conversation_finishes() {
        let subject = |name: &str| AuthoringSubject::Definition(name.into());
        let mut queue = vec![
            ("requirement", subject("a")),
            ("requirement", subject("b")),
            ("example", subject("c")),
            ("requirement", subject("d")),
            ("example", subject("e")),
        ];
        let mut warmup = CacheWarmup::default();
        let label = |next: Option<(&str, AuthoringSubject, bool)>| {
            next.map(|(kind, subject, warms)| (kind.to_owned(), subject.label(), warms))
        };
        let started =
            |kind: &str, name: &str, warms| Some((kind.to_owned(), name.to_owned(), warms));
        // One of each kind starts; the rest wait for their kind.
        assert_eq!(
            label(warmup.next(&mut queue)),
            started("requirement", "a", true)
        );
        assert_eq!(
            label(warmup.next(&mut queue)),
            started("example", "c", true)
        );
        assert_eq!(label(warmup.next(&mut queue)), None);
        // An assessment that finished without a request warmed nothing, so
        // the next of its kind warms it instead.
        warmup.finished("example");
        assert_eq!(
            label(warmup.next(&mut queue)),
            started("example", "e", true)
        );
        // Once a kind's first conversation finishes, the others of it start.
        warmup.warmed("requirement");
        assert_eq!(
            label(warmup.next(&mut queue)),
            started("requirement", "b", false)
        );
        assert_eq!(
            label(warmup.next(&mut queue)),
            started("requirement", "d", false)
        );
        assert!(queue.is_empty());
    }

    // {test}`requirements.authoring.cache_warmup`
    // {test}`requirements.authoring.prompt_parts`
    // {test}`requirements.authoring.structural_review`
    #[test]
    fn requirements_share_a_cache_across_edge_combinations() {
        let project = super::super::inputs::tests::project();
        let root = project.path();
        fs::write(
            root.join("md/requirements.md"),
            ":::{req} structure\nStructure.\n:::\n:::{req} behavior\nBehavior.\n:::\n:::{req} more_structure\nStructure.\n:::\n:::{req} more_behavior\nBehavior.\n:::\n",
        )
        .unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "// {impl}`requirements.structure`\n// {impl}`requirements.more_structure`\nfn api() {}\n// {test}`requirements.behavior`\n// {test}`requirements.more_behavior`\nfn test_api() {}\n",
        )
        .unwrap();
        let inspection = crate::evidence::inspect_repository(root).unwrap();
        let mut queue = ["structure", "behavior", "more_structure", "more_behavior"]
            .map(|name| {
                let subject = AuthoringSubject::Definition(format!("requirements.{name}"));
                assert_eq!(subject.kind_noun(root), Some("requirement"));
                (assessment_kind(&inspection, &subject), subject)
            })
            .to_vec();
        let mut warmup = CacheWarmup::default();
        assert_eq!(warmup.next(&mut queue).unwrap().0, "requirement");
        assert!(warmup.next(&mut queue).is_none());
        warmup.warmed("requirement");
        for expected in ["behavior", "more_structure", "more_behavior"] {
            let (kind, subject, warms) = warmup.next(&mut queue).unwrap();
            assert_eq!(kind, "requirement");
            assert_eq!(subject.label(), format!("requirements.{expected}"));
            assert!(!warms);
        }
        assert!(queue.is_empty());
    }

    // {test}`requirements.authoring.progress`
    // {test}`requirements.authoring.batch`
    #[test]
    fn selection_counts_definitions_and_citation_reviews_in_one_phase() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("md")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
        fs::write(
            root.join("md/requirements.md"),
            ":::{req} ready\nReady.\n:::\n",
        )
        .unwrap();
        let cite = "{cite}`requirements.ready`".to_owned();
        fs::write(
            root.join("src/main.rs"),
            format!("// {cite}\nfn one() {{}}\n// {cite}\nfn two() {{}}\n"),
        )
        .unwrap();
        let inspection = crate::evidence::inspect_repository(root).unwrap();
        let mut updates = Vec::new();
        let (subjects, unchanged) =
            select_subjects(root, &inspection, None, false, &mut |update| {
                updates.push(update)
            });
        assert_eq!(unchanged, 0);
        assert_eq!(
            subjects
                .iter()
                .map(AuthoringSubject::label)
                .collect::<Vec<_>>(),
            [
                "requirements.ready",
                "citations:src/main.rs#fn[one]",
                "citations:src/main.rs#fn[two]"
            ]
        );
        assert!(
            updates
                .iter()
                .all(|update| update.stage == "selecting assessments")
        );
        assert_eq!(
            updates
                .iter()
                .map(|update| (update.completed, update.total))
                .collect::<Vec<_>>(),
            [
                (0, None),
                (0, Some(3)),
                (1, Some(3)),
                (2, Some(3)),
                (3, Some(3))
            ]
        );
    }

    // {test}`requirements.references.citation_review.book_commentary`
    // {test}`requirements.authoring.batch`
    #[test]
    fn book_passages_are_selected_refreshed_skipped_and_removed_with_citation_reviews() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("md")).unwrap();
        fs::write(root.join("book.toml"), "[book]\nsrc='md'\n").unwrap();
        fs::write(
            root.join("md/requirements.md"),
            ":::{req} ready\nReady.\n:::\n",
        )
        .unwrap();
        let text = ":::{cite} requirements.ready\nThe project is ready.\n:::\n";
        fs::write(root.join("md/notes.md"), text).unwrap();
        let inspect = || crate::evidence::inspect_repository(root).unwrap();
        let inspection = inspect();
        let (subjects, unchanged) = select_subjects(root, &inspection, None, false, &mut |_| {});
        assert_eq!(unchanged, 0);
        let subject = subjects
            .into_iter()
            .find(|s| matches!(s, AuthoringSubject::Citation { .. }))
            .unwrap();
        let sources = subject.sources(root).unwrap();
        let super::super::inputs::AssessmentKind::Citation(item) = &sources.subject_kind else {
            panic!("expected citation");
        };
        let path = subject.evidence_path(root);
        let fixture = serde_json::json!({
            "file": item.file, "item": item.item, "citations": item.citations_value(),
            "determination": true, "rationale": "The passage agrees with its requirement.",
            "inputs": sources.mandatory_inputs().iter().map(crate::inputs::recorded_input).collect::<Vec<_>>()
        });
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let inspection = inspect();
        assert!(subject_is_current(root, &subject).unwrap());
        let (subjects, unchanged) = select_subjects(root, &inspection, None, false, &mut |_| {});
        assert_eq!(unchanged, 1);
        assert!(!subjects.iter().any(|s| s.label() == subject.label()));
        let (forced, _) = select_subjects(root, &inspection, None, true, &mut |_| {});
        assert!(forced.iter().any(|s| s.label() == subject.label()));
        fs::write(
            root.join("md/notes.md"),
            text.replace("is ready", "is unready"),
        )
        .unwrap();
        let (subjects, unchanged) = select_subjects(root, &inspect(), None, false, &mut |_| {});
        assert_eq!(unchanged, 0);
        assert!(subjects.iter().any(|s| s.label() == subject.label()));
        fs::write(root.join("md/notes.md"), "Ordinary prose.\n").unwrap();
        let inspection = inspect();
        assert!(!subject_is_current(root, &subject).unwrap());
        assert_eq!(
            delete_orphaned_reviews(root, &inspection).unwrap(),
            [crate::evidence::display_path(root, &path)]
        );
        assert!(!path.exists());
    }

    // {test}`requirements.authoring.batch`
    // {test}`requirements.references.site_review`
    #[test]
    fn selection_includes_site_reviews_and_sites_of_selects_only_them() {
        let temp =
            crate::sites::tests::project(crate::sites::tests::RULE, crate::sites::tests::SOURCE);
        let root = temp.path();
        crate::sites::tests::write_review(root, "fn[check_two]", serde_json::json!({}));
        let inspection = crate::evidence::inspect_repository(root).unwrap();
        let labels = |subjects: Vec<AuthoringSubject>| {
            subjects
                .iter()
                .map(AuthoringSubject::label)
                .collect::<Vec<_>>()
        };
        let (subjects, unchanged) = select_subjects(root, &inspection, None, false, &mut |_| {});
        assert_eq!(
            labels(subjects),
            [
                "requirements.rule",
                "sites:requirements.rule/src/lib.rs#fn[check_one]",
                "sites:requirements.rule/src/lib.rs#mod[inner]/fn[check_three]",
            ]
        );
        assert_eq!(unchanged, 1);
        let (subjects, unchanged) = select_subjects(
            root,
            &inspection,
            Some("requirements.rule"),
            false,
            &mut |_| {},
        );
        assert_eq!(
            labels(subjects),
            [
                "sites:requirements.rule/src/lib.rs#fn[check_one]",
                "sites:requirements.rule/src/lib.rs#mod[inner]/fn[check_three]",
            ]
        );
        assert_eq!(unchanged, 1);
    }

    // {test}`requirements.authoring.batch`
    // {test}`requirements.references.site_review`
    // {test}`requirements.references.citation_review`
    #[test]
    fn orphaned_citation_and_site_reviews_are_deleted() {
        let temp =
            crate::sites::tests::project(crate::sites::tests::RULE, crate::sites::tests::SOURCE);
        let root = temp.path();
        crate::sites::tests::write_review(root, "fn[check_two]", serde_json::json!({}));
        crate::sites::tests::write_review(root, "fn[other]", serde_json::json!({}));
        fs::create_dir_all(root.join("evidence/citations/src/lib.rs")).unwrap();
        fs::write(
            root.join("evidence/citations/src/lib.rs/fn[gone].json"),
            "{}",
        )
        .unwrap();
        let inspection = crate::evidence::inspect_repository(root).unwrap();
        assert_eq!(
            delete_orphaned_reviews(root, &inspection).unwrap(),
            [
                "evidence/citations/src/lib.rs/fn[gone].json",
                "evidence/sites/requirements.rule/src/lib.rs/fn[other].json",
            ]
        );
        assert!(
            root.join("evidence/sites/requirements.rule/src/lib.rs/fn[check_two].json")
                .exists()
        );
        assert!(
            !root
                .join("evidence/sites/requirements.rule/src/lib.rs/fn[other].json")
                .exists()
        );
    }
}
