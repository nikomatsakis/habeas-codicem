//! Decide which recorded reasoning applies before starting a review conversation.
use super::*;
use crate::inputs::InputSelector;
use crate::sdk::{HabeasDomain, HabeasEdgeLabel, HabeasNode};
use std::sync::Arc;
use trust_but_verify::domain::{Domain, NodeContents};
use trust_but_verify::graph::{Dependency, Record, edge_fingerprint};

type Saved = Record<HabeasNode, HabeasEdgeLabel>;

#[derive(Clone)]
pub(super) enum History {
    Fresh(&'static str),
    Saved {
        routes: Arc<Vec<Route>>,
        decisions: Value,
    },
}

// {impl}`requirements.authoring.assessment_kind.invalid_evidence`
pub(super) fn load(sources: &AssessmentSources, subject: &AuthoringSubject) -> io::Result<History> {
    let path = subject.evidence_path(&sources.root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(History::Fresh("Missing evidence."));
        }
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", path.display()),
            ));
        }
    };
    let parse = || {
        crate::evidence_format::criteria::review_history(
            &path,
            serde_json::from_slice(&bytes)?,
            &HabeasNode::review_subject(subject),
        )
    };
    let saved = match parse() {
        Ok(record) => record,
        Err(error) => {
            eprintln!(
                "{}: invalid evidence ({error}); starting a fresh assessment",
                path.display()
            );
            return Ok(History::Fresh(
                "Invalid evidence could not supply a criterion judgment.",
            ));
        }
    };
    let mut graph = sources.domain.clone();
    graph.github = sources.github.clone();
    let roots = attachments(sources)?;
    let node = HabeasNode::review_subject(subject);
    let routes = kinds(sources)
        .iter()
        .map(|&kind| route(sources, &graph, &node, kind, &roots, &saved))
        .collect::<io::Result<_>>()?;
    Ok(History::Saved {
        routes: Arc::new(routes),
        decisions: saved.output["review_context"]["decisions"].clone(),
    })
}

pub(super) fn kinds(sources: &AssessmentSources) -> &'static [ReviewKind] {
    if sources.split_criteria {
        &[ReviewKind::Structural, ReviewKind::Behavioral]
    } else {
        &[ReviewKind::Standard]
    }
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Clone)]
pub(super) struct Attachment {
    pub(super) role: String,
    pub(super) node: HabeasNode,
}

pub(super) fn attachments(sources: &AssessmentSources) -> io::Result<Vec<Attachment>> {
    let mut roots = Vec::new();
    if matches!(sources.subject_kind, AssessmentKind::Definition(..)) {
        for (role, nodes) in [
            ("implementation", &sources.roots.implementation),
            ("test", &sources.roots.tests),
        ] {
            roots.extend(nodes.iter().cloned().map(|node| Attachment {
                role: role.into(),
                node,
            }));
        }
    } else {
        for input in sources.inputs_for(ReviewKind::Standard)? {
            if let Some(selector) = InputSelector::from_input(&input) {
                let role = match &selector {
                    InputSelector::Requirements { .. } => "cited or governing declaration",
                    InputSelector::Outline { .. } => "reviewed item",
                    _ => continue,
                };
                roots.push(Attachment {
                    role: role.into(),
                    node: HabeasNode::from(&selector),
                });
            }
        }
    }
    Ok(roots)
}

#[derive(Clone)]
pub(super) enum Route {
    Fresh(&'static str),
    Prior {
        record: Saved,
        judgment: Judgment,
        rationale: String,
        changes: Vec<Value>,
    },
}

impl Route {
    pub(super) fn current(&self) -> bool {
        matches!(self, Self::Prior {changes, ..} if changes.is_empty())
    }
}

// {impl}`requirements.authoring.assessment_kind`
// {impl}`requirements.authoring.stale_inputs`
fn route(
    sources: &AssessmentSources,
    graph: &HabeasDomain,
    subject: &HabeasNode,
    kind: ReviewKind,
    roots: &[Attachment],
    saved: &Saved,
) -> io::Result<Route> {
    let record = if kind == ReviewKind::Standard {
        if saved.output.get("criteria").is_some() {
            return Ok(Route::Fresh(
                "No previous result for the current criterion.",
            ));
        }
        saved.clone()
    } else if let Some(value) = saved.output["criteria"].get(kind.name()) {
        serde_json::from_value(value.clone())?
    } else {
        return Ok(Route::Fresh("No previous result for this criterion."));
    };
    if ![&record.version, &saved.version]
        .into_iter()
        .all(|v| crate::sdk::review_version().is_compatible_with(v.as_ref()))
    {
        return Ok(Route::Fresh("The review version changed."));
    }
    let has_subject_review = saved.output.get("determination").is_some();
    match &sources.subject_kind {
        AssessmentKind::Citation(item)
            if saved.output["file"] != item.file || saved.output["item"] != item.item =>
        {
            return Ok(Route::Fresh("Different citation review subject."));
        }
        AssessmentKind::Site(site, _)
            if saved.output["file"] != site.file
                || saved.output["item"] != site.item
                || saved.output["requirement"] != site.requirement =>
        {
            return Ok(Route::Fresh("Different site review subject."));
        }
        AssessmentKind::Definition(definition, _)
            if has_subject_review && saved.output.get(definition.noun()).is_none() =>
        {
            return Ok(Route::Fresh("Different declaration kind."));
        }
        _ => (),
    }
    let (judgment, rationale) = if kind == ReviewKind::Standard {
        (
            Judgment::from_value(&record.output["determination"]).map_err(io::Error::other)?,
            record.output["rationale"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    } else {
        serde_json::from_value::<corrections::AssessmentResult>(record.output.clone())?
            .evidence()?
    };
    let mut changes = Vec::new();
    let current = super::record(sources, &judgment, "", None);
    for (field, role) in [
        ("references", "reference set"),
        ("citations", "citation relationships"),
        ("queries", "matched site queries"),
        ("fixmes", "site acknowledgments"),
        ("example", "criterion source"),
        ("requirement", "criterion standard"),
    ] {
        if has_subject_review && current[field] != saved.output[field] {
            changes.push(json!({"changed": role}));
        }
    }
    let previous_roots: Option<Vec<Attachment>> = saved.output["review_context"]
        .get("attachments")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?;
    if let Some(previous) = &previous_roots {
        for old in previous.iter().filter(|r| !roots.contains(r)) {
            changes.push(json!({"removed_attachment":old}));
        }
        for added in roots.iter().filter(|r| !previous.contains(r)) {
            changes.push(json!({"added_attachment":added}));
        }
    } else if has_subject_review && current["references"] != saved.output["references"] {
        changes.push(json!({"historical_attachment_membership":"unknown"}));
    }
    // Application inputs pin the complete outline hash. An SDK node can also pin
    // just its own text, so a child edit may invalidate only the complete hash.
    let change = |dependency: &Dependency<HabeasNode, HabeasEdgeLabel>| {
        let inspect = |dep| {
            changed_dependency(
                sources,
                graph,
                subject,
                dep,
                roots,
                previous_roots.as_deref(),
            )
        };
        let event = inspect(dependency)?;
        if event.is_none()
            && let Dependency::Node(node @ HabeasNode::Source(_), _) = dependency
            && let Ok(selector) = node.selector()
            && let Some(input) = saved.output["inputs"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|input| InputSelector::from_input(input).as_ref() == Some(&selector))
        {
            return inspect(&Dependency::Node(
                node.clone(),
                crate::sdk::input_fingerprint(input),
            ));
        }
        Ok(event)
    };
    for dependency in &record.dependencies {
        if let Some(event) = change(dependency)? {
            changes.push(event);
        }
    }
    // Older confirmed records can contain observations from the other attempt
    // in the subject-wide union only. Their criterion ownership is unknown.
    if kind != ReviewKind::Standard {
        let peer = if kind == ReviewKind::Structural {
            "behavioral"
        } else {
            "structural"
        };
        let peer = saved.output["criteria"]
            .get(peer)
            .cloned()
            .map(serde_json::from_value::<Saved>)
            .transpose()?;
        for dep in &saved.dependencies {
            if !record.dependencies.contains(dep)
                && !peer
                    .as_ref()
                    .is_some_and(|peer| peer.dependencies.contains(dep))
                && let Some(event) = change(dep)?
            {
                changes.push(json!({"unattributed_observation":event}));
            }
        }
    }
    for issue in judgment
        .fixme_entries()
        .iter()
        .filter(|entry| crate::fixme::is_issue_reference(entry))
    {
        let state = sources.github.read(issue).state();
        if state != "open" {
            changes.push(json!({"tracking_issue":issue,"state":state}));
        }
    }
    let observed = |node: &HabeasNode| {
        record
            .dependencies
            .iter()
            .any(|d| matches!(d,Dependency::Node(n,_) if n == node))
    };
    if !has_subject_review
        && let HabeasNode::Requirement(id) = subject
        && !(observed(subject) && observed(&HabeasNode::ReferenceSet(id.clone())))
    {
        changes.push(json!({"unknown":"The independent criterion has no subject-wide review to establish the prior standard and reference set."}));
    }
    let mut relevant_roots = roots.iter().filter(|r| match kind {
        ReviewKind::Structural => r.role == "implementation",
        ReviewKind::Behavioral => r.role == "test",
        ReviewKind::Standard => true,
    });
    if !changes.is_empty()
        && changes
            .iter()
            .all(|event| event["event"] == "consulted context")
        && observed(subject)
        && relevant_roots.all(|r| observed(&r.node))
    {
        changes.push(json!({"scope":"secondary inputs only"}));
    }
    Ok(Route::Prior {
        record,
        judgment,
        rationale,
        changes,
    })
}

fn changed_dependency(
    sources: &AssessmentSources,
    graph: &HabeasDomain,
    subject: &HabeasNode,
    dep: &Dependency<HabeasNode, HabeasEdgeLabel>,
    roots: &[Attachment],
    previous_roots: Option<&[Attachment]>,
) -> io::Result<Option<Value>> {
    let (node, before, label) = match dep {
        Dependency::Node(node, fp) => (node, fp, None),
        Dependency::OutgoingEdges(node, label, fp) => (node, fp, Some(label)),
    };
    let id = graph.cache().intern_node(node.clone());
    let now = if let Some(label) = label {
        graph
            .outgoing_edges(&id, label.clone())
            .map(|nodes| edge_fingerprint(graph, &nodes))
    } else if matches!(node, HabeasNode::Source(_)) && before.scheme == "habeas-input-v1" {
        sources
            .read_selector(&node.selector()?)
            .map(|input| crate::sdk::input_fingerprint(&crate::inputs::recorded_input(&input)))
    } else {
        graph.node_content(&id).map(|v| v.fingerprint())
    };
    let roles: Vec<_> = roots
        .iter()
        .filter(|r| &r.node == node)
        .map(|r| &r.role)
        .collect();
    let former_roles: Vec<_> = previous_roots
        .into_iter()
        .flatten()
        .filter(|r| &r.node == node)
        .map(|r| &r.role)
        .collect();
    let observed = now.as_ref().ok().cloned();
    let event = match now {
        Ok(now) if &now == before => return Ok(None),
        Err(error) => json!({"unresolved":error.to_string()}),
        Ok(_) if label.is_some() => json!({"changed_edges":label}),
        Ok(_) if matches!(node, HabeasNode::ReferenceSet(_)) => json!("reference set"),
        Ok(_) if node == subject => json!("criterion source"),
        Ok(_) if !roles.is_empty() || !former_roles.is_empty() => {
            json!("primary input contents")
        }
        Ok(_) if matches!(node, HabeasNode::Fixme(_) | HabeasNode::GithubIssue(_)) => {
            json!("acknowledgment or issue state")
        }
        Ok(_) => json!("consulted context"),
    };
    let mut delta = json!({"node":node,"event":event,"current_attachment_roles":roles,"previous_attachment_roles":previous_roots.map(|_| former_roles),"expected_fingerprint":before});
    if node == subject {
        delta["subject_dependency"] = json!(true);
    }
    if let Some(fp) = observed {
        delta["observed_fingerprint"] = json!(fp);
    }
    Ok(Some(delta))
}

// {impl}`requirements.authoring.stale_reassessment`
// {impl}`requirements.authoring.assessment_kind.fixme`
pub(super) fn prompt(
    sources: &AssessmentSources,
    kind: ReviewKind,
    inputs: &[Value],
    judgment: &Judgment,
    rationale: &str,
    changes: &[Value],
    applies: Option<bool>,
) -> io::Result<Prompt> {
    let task = match (&sources.subject_kind, kind) {
        (_, ReviewKind::Structural) => "structural properties supported by implementation roots",
        (_, ReviewKind::Behavioral) => "test adequacy for observable behavioral obligations",
        (AssessmentKind::Site(..), _) => {
            "site applicability and compliance; submit applies, determination and rationale"
        }
        (AssessmentKind::Citation(_), _) => {
            "correctness of the reviewed citations; submit a boolean determination and rationale"
        }
        (AssessmentKind::Definition(DefinitionKind::Example, _), _) => {
            "test coverage of the example's expected outcomes"
        }
        _ => "distributed obligations, queries and test adequacy",
    };
    let mut system = format!(
        "Reassess {task}. Trust the previous judgment on its original facts. Check whether the changed inputs invalidate a specific premise or conclusion under the current standard. You have current bodies only. Do not infer edits from fingerprints. For changed obligations check whether the old rationale establishes them. For attached roots check assumptions and assertions. For changed secondary inputs or attachments, explain their bearing on the premises the rationale relied on. A changed relationship is distinct from a changed body. Do not audit for missed tests, stronger assertions, edge cases or new markers. Those concerns belong in a fresh audit. A hypothetical alternative implementation alone is insufficient. To reverse, identify the old premise, concrete current evidence or changed obligation, and why it defeats the justification. Otherwise retain the decision, explicitly identifying any premise too vague to check. Mandatory-input errors and deterministic validation findings still apply. Read the current sources your explanation relies on, including previously consulted helpers. Preserve the substantive grounds and explain which changes mattered. Submit through submit_result using its schema. Use only manual corrections on failure. Close delivered searches with finish_search. {}",
        location_guidance()
    );
    if matches!(judgment, Judgment::Fixme(_)) {
        system.push_str(" Revisit the recorded acknowledged gaps and the validity of each acknowledgment, including its tracking issue state.");
    }
    let details = match &sources.subject_kind {
        AssessmentKind::Citation(item) => item.model_citations_value(),
        AssessmentKind::Site(site, _) => site.matches_value(),
        _ => Value::Null,
    };
    let label = match &sources.subject_kind {
        AssessmentKind::Definition(kind, _) => {
            format!("Subject: {} {}", kind.noun(), sources.subject_name)
        }
        AssessmentKind::Site(site, _) => {
            format!("Site under review: {} {}", site.file, site.selector_label())
        }
        AssessmentKind::Citation(item) => {
            format!("Item under review: {} {}", item.file, item.selector_label())
        }
    };
    let subject = serde_json::to_string_pretty(
        &json!({"subject":sources.subject_name,"previous_judgment":judgment.to_value(),"previous_rationale":rationale,"previous_applies":applies,"changes":changes,"review_details":details,"acknowledgments":sources.model_acknowledgments(),"mandatory_inputs":inputs}),
    )?;
    Ok(Prompt {
        system,
        subject: format!("{label}\n{}", crate::redaction::redact_text(&subject)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use trust_but_verify::graph::Fingerprint;

    // {test}`requirements.authoring.prompt_parts`
    #[test]
    fn precedent_messages_are_stable_across_subjects_for_each_criterion_and_kind() {
        let mut book = String::new();
        let mut code = String::new();
        for suffix in ["one", "two"] {
            book.push_str(
                &crate::sites::tests::RULE.replace("{req} rule", &format!("{{req}} rule_{suffix}")),
            );
            book.push_str(&format!("\n:::{{req}} ordinary_{suffix}\nCheck readiness.\n:::\n:::{{example}} case_{suffix}\nA ready case. {{cite}}`requirements.ordinary_{suffix}`\n:::\n"));
            code.push_str(&format!(
                "// {{cite}}`requirements.ordinary_{suffix}`\nfn check_{suffix}() {{}}\n"
            ));
        }
        let project = crate::sites::tests::project(&book, &code);
        for (pattern, criterion, task) in [
            (
                "requirements.ordinary_X",
                ReviewKind::Structural,
                "structural properties",
            ),
            (
                "requirements.ordinary_X",
                ReviewKind::Behavioral,
                "test adequacy",
            ),
            (
                "requirements.rule_X",
                ReviewKind::Standard,
                "distributed obligations",
            ),
            (
                "requirements.case_X",
                ReviewKind::Standard,
                "coverage of the example",
            ),
            (
                "citations:src/lib.rs#fn[check_X]",
                ReviewKind::Standard,
                "reviewed citations",
            ),
            (
                "sites:requirements.rule_X/src/lib.rs#fn[check_X]",
                ReviewKind::Standard,
                "site applicability",
            ),
        ] {
            for judgment in [
                Judgment::True,
                Judgment::Fixme(vec!["unverified branch".into()]),
            ] {
                let prompts = ["one", "two"].map(|suffix| {
                    let name = pattern.replace('X', suffix);
                    let source = AuthoringSubject::parse(&name)
                        .sources(project.path())
                        .unwrap();
                    let reason = format!("The {suffix} review relied on its tagged assertion.");
                    let prompt = prompt(
                        &source,
                        criterion,
                        &source.inputs_for(criterion).unwrap(),
                        &judgment,
                        &reason,
                        &[json!({"changed": "tagged assertion"})],
                        None,
                    )
                    .unwrap();
                    assert!(prompt.subject.contains(&reason) && !prompt.system.contains(&reason));
                    assert!(
                        prompt.system.contains(task)
                            && prompt.system.contains("Trust the previous judgment")
                            && prompt.system.contains("submit_result")
                    );
                    assert_eq!(
                        prompt
                            .system
                            .contains("Revisit the recorded acknowledged gaps"),
                        matches!(judgment, Judgment::Fixme(_))
                    );
                    for fresh_task in [
                        "# Your task",
                        "Testing criteria:",
                        "Assess whether implementation roots",
                        "Assess whether a project's tests",
                        "Review one source item's citations",
                        "Review one site of a distributed requirement",
                        "Also assess the requirement and its queries",
                    ] {
                        assert!(
                            !prompt.system.contains(fresh_task)
                                && !prompt.subject.contains(fresh_task)
                        );
                    }
                    prompt
                });
                assert_eq!(prompts[0].system, prompts[1].system);
                assert_ne!(prompts[0].subject, prompts[1].subject);
            }
        }
    }

    // {test}`requirements.authoring.stale_inputs`
    #[test]
    fn changes_preserve_edge_identity_overlapping_roles_and_unknown_history() {
        let project = inputs::tests::project();
        let name = "requirements.ready";
        fs::write(
            project.path().join("md/requirements.md"),
            ":::{req} ready\n:impl: src/lib.rs#fn[ready]\nUse the ready function.\n:::\n",
        )
        .unwrap();
        fs::write(
            project.path().join("src/lib.rs"),
            "// {test}`requirements.ready`\nfn ready() {}\n",
        )
        .unwrap();
        let sources = AssessmentSources::prepare(project.path(), name).unwrap();
        let graph = &sources.domain;
        let roots = attachments(&sources).unwrap();
        let subject = HabeasNode::review_subject(&AuthoringSubject::Definition(name.into()));
        let id = crate::sdk::RequirementId(name.into());
        let old = Fingerprint::new("old".into(), "changed".into());
        let missing = HabeasNode::from(&InputSelector::Outline {
            file: "src/lib.rs".into(),
            item: "fn[removed]".into(),
        });
        let inspect = |dep| {
            changed_dependency(&sources, graph, &subject, &dep, &roots, None)
                .unwrap()
                .unwrap()
        };
        let primary = inspect(Dependency::Node(roots[0].node.clone(), old.clone()));
        assert_eq!(primary["event"], "primary input contents");
        assert_eq!(
            primary["current_attachment_roles"],
            json!(["implementation", "test"])
        );
        assert!(primary["previous_attachment_roles"].is_null());
        let source = inspect(Dependency::Node(subject.clone(), old.clone()));
        assert_eq!(source["event"], "criterion source");
        let edge = inspect(Dependency::OutgoingEdges(
            subject.clone(),
            HabeasEdgeLabel::Tests,
            old.clone(),
        ));
        assert_eq!(edge["event"], json!({"changed_edges":"Tests"}));
        let refs = inspect(Dependency::Node(HabeasNode::ReferenceSet(id), old.clone()));
        assert_eq!(refs["event"], "reference set");
        let unresolved = inspect(Dependency::Node(missing.clone(), old));
        assert_eq!(unresolved["node"], json!(missing));
        assert!(unresolved["event"]["unresolved"].is_string());
        let mut output =
            super::super::record(&sources, &Judgment::True, "Previously accepted.", None);
        output["references"] = json!("old digest without membership");
        let saved = Saved::new(None, Vec::new(), output);
        let Route::Prior { changes, .. } = route(
            &sources,
            graph,
            &subject,
            ReviewKind::Standard,
            &roots,
            &saved,
        )
        .unwrap() else {
            panic!("expected precedent")
        };
        assert!(changes.contains(&json!({"historical_attachment_membership":"unknown"})));
        assert!(!changes.contains(&json!({"scope":"secondary inputs only"})));
    }
}

// {impl}`requirements.authoring.history.selection.fingerprints`
/// Describe the independently changed observations, retaining the role from the saved review.
pub(super) fn selection_causes(
    inspection: &crate::evidence::RepositoryInspection,
    subject: &AuthoringSubject,
) -> io::Result<Vec<Value>> {
    let sources = subject.domain_sources(inspection.authoring_domain()?)?;
    let mut causes = Vec::new();
    if let History::Saved { routes, .. } = load(&sources, subject)? {
        for (criterion, route) in kinds(&sources).iter().zip(routes.iter()) {
            match route {
                Route::Fresh(reason) => {
                    let kind = if reason.contains("version") {
                        "version_incompatible"
                    } else {
                        "other"
                    };
                    causes.push(
                        json!({"kind":kind,"code":"fresh_review","criterion":criterion.name()}),
                    );
                }
                Route::Prior { changes, .. } => {
                    for change in changes {
                        let change = change.get("unattributed_observation").unwrap_or(change);
                        if change.get("scope").is_none() {
                            causes.push(selection_cause(criterion.name(), change));
                        }
                    }
                }
            }
        }
    }
    Ok(causes)
}

// {impl}`requirements.authoring.history.selection.prior_role`
// {impl}`requirements.authoring.history.selection.fingerprints`
// {impl}`requirements.authoring.history.selection.causes`
fn selection_cause(criterion: &str, change: &Value) -> Value {
    let mut cause = json!({"criterion":criterion});
    let kind = if let Some(node) = change.get("node") {
        let role = if change["event"] == "criterion source" || change["subject_dependency"] == true
        {
            "requirement"
        } else {
            match change["previous_attachment_roles"].as_array() {
                None => "unknown",
                Some(roles) if roles.is_empty() => "discovered",
                Some(_) => "primary",
            }
        };
        cause["dependency"] = node.clone();
        cause["prior_role"] = json!(role);
        cause["expected_fingerprint"] = change["expected_fingerprint"].clone();
        if let Some(fp) = change.get("observed_fingerprint") {
            cause["observed_fingerprint"] = fp.clone();
        } else {
            cause["resolution_error"] = json!("unresolved");
        }
        if change["event"] == "reference set" || change["event"].get("changed_edges").is_some() {
            "attachments_changed"
        } else {
            match role {
                "requirement" => "requirement_changed",
                "primary" => "primary_changed",
                "discovered" => "discovered_changed",
                _ => "other",
            }
        }
    } else if let Some(attachment) = change
        .get("added_attachment")
        .or_else(|| change.get("removed_attachment"))
    {
        cause["attachment"] = attachment.clone();
        "attachments_changed"
    } else {
        match change["changed"].as_str() {
            Some("criterion standard" | "criterion source") => "requirement_changed",
            Some("reference set") => "attachments_changed",
            _ => "other",
        }
    };
    cause["kind"] = json!(kind);
    if kind == "other" {
        cause["code"] = json!(change["changed"].as_str().unwrap_or("validation"));
    }
    cause
}
