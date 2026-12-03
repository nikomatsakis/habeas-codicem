use std::collections::BTreeMap;
#[cfg(test)]
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::access::SourceAccess;
use crate::citations::CitationItem;
use crate::evidence::{Declaration, SourceReference};
use crate::github::GithubIssues;
use crate::inputs::{InputSelector, OutlineCache, recorded_input};
use crate::sites::{SiteFixme, SiteItem};
use crate::{DefinitionKind, ReferenceKind};

// {cite}`habeas:util`
pub(crate) enum AssessmentKind {
    /// A requirement or example, and whether it is distributed.
    Definition(DefinitionKind, bool),
    Citation(CitationItem),
    /// A site of a distributed requirement and the `{fixme}` references
    /// naming the requirement inside it.
    Site(SiteItem, Vec<SiteFixme>),
}

impl AssessmentKind {
    pub(crate) fn noun(&self) -> &'static str {
        match self {
            Self::Definition(kind, _) => kind.noun(),
            Self::Citation(_) => "citation review",
            Self::Site(..) => "site review",
        }
    }
}

/// The same node can provide evidence in both roles. Empty lists make absent edges explicit.
#[derive(Default, serde::Serialize)]
pub(crate) struct ReviewRoots {
    pub(super) implementation: Vec<crate::sdk::HabeasNode>,
    pub(super) tests: Vec<crate::sdk::HabeasNode>,
    #[serde(skip)]
    shared: Vec<crate::sdk::HabeasNode>,
}

impl ReviewRoots {
    fn add(&mut self, kind: ReferenceKind, selector: &InputSelector) {
        let nodes = match kind {
            ReferenceKind::Impl => &mut self.implementation,
            ReferenceKind::Test => &mut self.tests,
            _ => unreachable!("only implementation and test roots"),
        };
        let node = crate::sdk::HabeasNode::from(selector);
        if !nodes.contains(&node) {
            nodes.push(node);
        }
    }
}

pub(crate) struct AssessmentSources {
    pub(super) previous: super::reassessment::History,
    pub(crate) domain: crate::sdk::HabeasDomain,
    pub(crate) root: PathBuf,
    pub(crate) access: std::sync::Arc<SourceAccess>,
    pub(crate) subject_name: String,
    pub(crate) subject_kind: AssessmentKind,
    pub(super) roots: ReviewRoots,
    pub(super) split_criteria: bool,
    pub(crate) subject_text: String,
    pub(crate) has_applicable_fixme: bool,
    /// Parsed outlines, cached for this assessment.
    pub(crate) outlines: OutlineCache,
    /// Digest of the subject's reference set, recorded with the judgment.
    pub(crate) reference_set: String,
    /// Comment metadata, protected by the reference set without reading the
    /// containing implementation into the model conversation.
    acknowledgments: Vec<Value>,
    mandatory: Vec<Value>,
    /// The state of each issue a `{fixme}` in each mandatory input names,
    /// supplied to the model with the input but never recorded.
    issue_states: Vec<Vec<(String, &'static str)>>,
    /// GitHub reads for the `github` tool and the states above.
    pub(crate) github: GithubIssues,
    recorded: Vec<Value>,
}

impl AssessmentSources {
    #[cfg(test)]
    pub(crate) fn prepare(root: &Path, subject_name: &str) -> io::Result<Self> {
        Self::prepare_with_github(root, subject_name, GithubIssues::from_env(root))
    }

    // {cite}`habeas:util`
    #[cfg(test)]
    pub(crate) fn prepare_with_github(
        root: &Path,
        subject_name: &str,
        github: GithubIssues,
    ) -> io::Result<Self> {
        Self::prepare_with_context(
            crate::sdk::HabeasDomain::discover(root)?,
            subject_name,
            github,
        )
    }

    // {impl}`requirements.authoring.fixme_inputs`
    // {impl}`requirements.authoring.submission.criteria`
    // {impl}`requirements.authoring.github_reads`
    pub(crate) fn prepare_with_context(
        mut domain: crate::sdk::HabeasDomain,
        subject_name: &str,
        github: GithubIssues,
    ) -> io::Result<Self> {
        let root = domain.root.to_path_buf();
        let access = std::sync::Arc::new(SourceAccess::new(&root));
        domain.outlines = domain.outlines.for_authoring(access.clone());
        let catalog_definitions = domain.definitions.clone();
        let definitions = catalog_definitions.as_ref();
        let outlines = domain.outlines.clone();
        let subject = definitions
            .get(subject_name)
            .filter(|definition| definition.kind != DefinitionKind::Term)
            .ok_or_else(|| {
                io::Error::other(format!(
                    "{subject_name}: no matching requirement or named example"
                ))
            })?;
        let mut selectors = vec![InputSelector::Requirements {
            requirements: subject_name.to_owned(),
        }];

        let mut builtins = Vec::new();
        for (kind, name) in crate::text_references(&subject.text, true) {
            // A `{fixme}` in a declaration is a validation error when named
            // and is not an edge when unnamed.
            if matches!(kind, ReferenceKind::Term | ReferenceKind::Fixme) {
                continue;
            }
            // A built-in has no declaration; its fixed text is supplied instead.
            if let Some(builtin) = crate::builtins::builtin(&name) {
                if kind == ReferenceKind::Cite && !builtins.contains(&builtin.name) {
                    builtins.push(builtin.name);
                }
                continue;
            }
            if !definitions
                .get(&name)
                .is_some_and(|definition| definition.kind != DefinitionKind::Term)
            {
                return Err(io::Error::other(format!(
                    "{subject_name}: referenced subject {name} does not exist"
                )));
            }
            // Only `{cite}` leaves the subject; its `{impl}` and `{test}`
            // references point into it from the definitions it implements or tests.
            if kind != ReferenceKind::Cite {
                continue;
            }
            insert_selector(
                &mut selectors,
                InputSelector::Requirements { requirements: name },
            );
        }

        let catalog = outlines.reference_catalog(&root);
        let catalog = catalog
            .as_ref()
            .as_ref()
            .map_err(|error| io::Error::other(error.clone()))?;
        let files = &catalog.files;
        let references = &catalog.references;
        let sites =
            crate::evidence::definition_sites(&root, subject_name, subject, &files, &outlines)?;
        // The same edges determine the reference contributions below.
        let id = crate::sdk::RequirementId(subject_name.to_owned());
        let entries = crate::evidence::reference_set_entries(
            &root,
            &outlines,
            subject_name,
            subject,
            references,
            &sites,
        );
        let split_criteria = crate::evidence::reviews_both_dimensions(subject);
        let mut roots = ReviewRoots {
            shared: selectors.iter().map(crate::sdk::HabeasNode::from).collect(),
            ..Default::default()
        };
        let subject_node = crate::sdk::HabeasNode::Requirement(id);
        let reference_set = crate::evidence::digest_definition_entries(subject, entries);
        for reference in references.iter().filter(|reference| {
            reference.name == subject_name
                && matches!(reference.kind, ReferenceKind::Impl | ReferenceKind::Test)
        }) {
            let selector = reference_selector(&root, &definitions, &outlines, reference)?;
            roots.add(reference.kind, &selector);
            if split_criteria
                || reference.kind == ReferenceKind::Test
                || matches!(selector, InputSelector::Requirements { .. })
            {
                access.file(&root, &reference.file)?;
                insert_selector(&mut selectors, selector);
            }
        }

        for anchor in &subject.anchors {
            let selector = access
                .file(&root, Path::new(&anchor.file))
                .and_then(|_| {
                    anchor
                        .resolve(&root, &outlines)
                        .map(|_| anchor.selector())
                        .map_err(io::Error::other)
                })
                .map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!(
                            "{subject_name}: cannot read :{}: anchor {}: {error}",
                            anchor.kind.label(),
                            anchor.label()
                        ),
                    )
                })?;
            roots.add(anchor.kind, &selector);
            if split_criteria || anchor.kind == ReferenceKind::Test {
                insert_selector(&mut selectors, selector);
            }
        }

        let mut acknowledgments = crate::evidence::fixme_acknowledgments(
            &root,
            &outlines,
            references.iter().filter(|reference| {
                reference.name == subject_name
                    && !crate::sites::in_own_site(&root, &sites, reference)
            }),
        )
        .map_err(io::Error::other)?;
        for acknowledgment in &acknowledgments {
            access.file(&root, Path::new(acknowledgment["file"].as_str().unwrap()))?;
        }

        // Mandatory inputs come from current attachments.
        let mut mandatory = Vec::new();
        for selector in selectors {
            mandatory.push(source_input(
                &root,
                &access,
                &definitions,
                &outlines,
                &selector,
            )?);
        }
        // The dependency collector receives bodies separately so Markdown and
        // non-Markdown reference-literal rules keep their source semantics.
        let dependencies = crate::terms::dependencies(
            &root,
            &definitions,
            &outlines,
            json!({"inputs": mandatory, "acknowledgments": acknowledgments})
                .as_object()
                .unwrap(),
            Some(&subject.text),
        )
        .map_err(io::Error::other)?;
        for definition in dependencies {
            let input = source_input(
                &root,
                &access,
                &definitions,
                &outlines,
                &InputSelector::Definition { definition },
            )?;
            if !mandatory.contains(&input) {
                mandatory.push(input);
            }
        }
        mandatory.extend(builtins.into_iter().map(builtin_input));
        let issue_states = crate::github::input_issue_states(
            &root,
            &outlines,
            &github,
            &references,
            &definitions,
            &mandatory,
        );
        let issue_names = acknowledgments.iter().flat_map(|acknowledgment| {
            crate::fixme::FixmeBody::parse(acknowledgment["body"].as_str().unwrap()).issues
        });
        let issues = github.read_all(issue_names);
        for acknowledgment in &mut acknowledgments {
            let parsed = crate::fixme::FixmeBody::parse(acknowledgment["body"].as_str().unwrap());
            let mut seen = std::collections::BTreeSet::new();
            acknowledgment["issues"] = parsed
                .issues
                .into_iter()
                .filter(|issue| seen.insert(issue.clone()))
                .map(|reference| {
                    let state = issues
                        .get(&reference)
                        .map_or("open", crate::github::IssueRead::state);
                    json!({"reference": reference, "state": state})
                })
                .collect();
        }
        domain.install_edges(
            subject_node,
            crate::sdk::HabeasEdgeLabel::Mandatory,
            mandatory
                .iter()
                .filter_map(InputSelector::from_input)
                .map(|selector| crate::sdk::HabeasNode::from(&selector)),
        );
        Ok(Self {
            domain,
            root,
            access,
            subject_name: subject_name.to_owned(),
            roots,
            split_criteria,
            has_applicable_fixme: !acknowledgments.is_empty(),
            subject_kind: AssessmentKind::Definition(
                subject.kind,
                crate::structural::has_query_directive(subject),
            ),
            subject_text: subject.text.clone(),
            outlines,
            reference_set,
            acknowledgments,
            mandatory,
            issue_states,
            github,
            previous: super::reassessment::History::Fresh("Fresh assessment requested."),
            recorded: Vec::new(),
        })
    }

    // {impl}`requirements.references.citation_review`
    /// Prepares a citation review of a source item or opted-in book passage. Its
    /// mandatory inputs are the item's outline node, each cited declaration
    /// or built-in text, and the terminology they use; the citations and
    /// their commentary are supplied in the prompt.
    pub(crate) fn prepare_citation(
        mut domain: crate::sdk::HabeasDomain,
        file: &str,
        item: &str,
    ) -> io::Result<Self> {
        let root = domain.root.to_path_buf();
        let access = std::sync::Arc::new(SourceAccess::new(&root));
        domain.outlines = domain.outlines.for_authoring(access.clone());
        let definitions = domain.definitions.clone();
        let outlines = domain.outlines.clone();
        let catalog = outlines.reference_catalog(&root);
        let catalog = catalog
            .as_ref()
            .as_ref()
            .map_err(|error| io::Error::other(error.clone()))?;
        let references = &catalog.references;
        let subject_name = crate::citations::subject_label(file, item);
        let citation = crate::citations::citation_items(
            &root,
            &definitions,
            &references,
            &outlines,
        )
        .remove(&(file.to_owned(), item.to_owned()))
        .ok_or_else(|| {
            io::Error::other(format!(
                "{subject_name}: no reviewed source item or book passage with {{cite}} references matches"
            ))
        })?;
        let mut mandatory = vec![source_input(
            &root,
            &access,
            &definitions,
            &outlines,
            &InputSelector::Outline {
                file: file.to_owned(),
                item: item.to_owned(),
            },
        )?];
        let mut builtins = Vec::new();
        let mut selectors = Vec::new();
        for cited in &citation.citations {
            if crate::builtins::builtin(&cited.name).is_some() {
                if !builtins.contains(&cited.name) {
                    builtins.push(cited.name.clone());
                }
            } else {
                insert_selector(
                    &mut selectors,
                    InputSelector::Requirements {
                        requirements: cited.name.clone(),
                    },
                );
            }
        }
        for selector in selectors {
            mandatory.push(source_input(
                &root,
                &access,
                &definitions,
                &outlines,
                &selector,
            )?);
        }
        for input in definition_inputs(&root, &access, &definitions, &outlines, &mandatory, None)? {
            if !mandatory.contains(&input) {
                mandatory.push(input);
            }
        }
        mandatory.extend(builtins.iter().map(|name| builtin_input(name)));
        let github = GithubIssues::from_env(&root);
        let issue_states = crate::github::input_issue_states(
            &root,
            &outlines,
            &github,
            &references,
            &definitions,
            &mandatory,
        );
        Ok(Self {
            domain,
            root,
            access,
            subject_name,
            subject_kind: AssessmentKind::Citation(citation),
            roots: ReviewRoots::default(),
            split_criteria: false,
            has_applicable_fixme: false,
            subject_text: String::new(),
            outlines,
            reference_set: String::new(),
            acknowledgments: Vec::new(),
            mandatory,
            issue_states,
            github,
            previous: super::reassessment::History::Fresh("Fresh assessment requested."),
            recorded: Vec::new(),
        })
    }

    /// Prepares the review of one site of a distributed requirement. Its
    /// mandatory inputs are the site's outline node, the requirement's
    /// complete declaration, each declaration or built-in text it cites, and
    /// the terminology they use; a `{fixme}` naming the requirement inside
    /// the site is part of the site's node.
    pub(crate) fn prepare_site(
        mut domain: crate::sdk::HabeasDomain,
        requirement: &str,
        file: &str,
        item: &str,
    ) -> io::Result<Self> {
        let root = domain.root.to_path_buf();
        let access = std::sync::Arc::new(SourceAccess::new(&root));
        domain.outlines = domain.outlines.for_authoring(access.clone());
        let definitions = domain.definitions.clone();
        let subject_name = crate::sites::subject_label(requirement, file, item);
        let declaration = definitions
            .get(requirement)
            .filter(|definition| definition.kind == DefinitionKind::Requirement)
            .ok_or_else(|| {
                io::Error::other(format!(
                    "{subject_name}: no requirement named {requirement}"
                ))
            })?;
        let outlines = domain.outlines.clone();
        let catalog = outlines.reference_catalog(&root);
        let catalog = catalog
            .as_ref()
            .as_ref()
            .map_err(|error| io::Error::other(error.clone()))?;
        let references = &catalog.references;
        let files = &catalog.files;
        let site =
            crate::sites::requirement_sites(&root, requirement, declaration, &files, &outlines)
                .map_err(io::Error::other)?
                .into_iter()
                .find(|site| site.file == file && site.item == item)
                .ok_or_else(|| {
                    io::Error::other(format!("{subject_name}: no site of {requirement} matches"))
                })?;
        let mut selectors = vec![
            InputSelector::Outline {
                file: file.to_owned(),
                item: item.to_owned(),
            },
            InputSelector::Requirements {
                requirements: requirement.to_owned(),
            },
        ];
        let mut builtins = Vec::new();
        for (kind, name) in crate::text_references(&declaration.text, true) {
            if kind != ReferenceKind::Cite {
                continue;
            }
            if crate::builtins::builtin(&name).is_some() {
                if !builtins.contains(&name) {
                    builtins.push(name);
                }
            } else if definitions
                .get(&name)
                .is_some_and(|definition| definition.kind != DefinitionKind::Term)
            {
                insert_selector(
                    &mut selectors,
                    InputSelector::Requirements { requirements: name },
                );
            }
        }
        let mut mandatory = Vec::new();
        for selector in selectors {
            mandatory.push(source_input(
                &root,
                &access,
                &definitions,
                &outlines,
                &selector,
            )?);
        }
        for input in definition_inputs(&root, &access, &definitions, &outlines, &mandatory, None)? {
            if !mandatory.contains(&input) {
                mandatory.push(input);
            }
        }
        mandatory.extend(builtins.iter().map(|name| builtin_input(name)));
        let github = GithubIssues::from_env(&root);
        let issue_states = crate::github::input_issue_states(
            &root,
            &outlines,
            &github,
            &references,
            &definitions,
            &mandatory,
        );
        let fixmes = crate::sites::site_fixmes(&root, &site, &references, &outlines);
        Ok(Self {
            domain,
            root,
            access,
            subject_name,
            has_applicable_fixme: !fixmes.is_empty(),
            subject_kind: AssessmentKind::Site(site, fixmes),
            roots: ReviewRoots::default(),
            split_criteria: false,
            subject_text: String::new(),
            outlines,
            reference_set: String::new(),
            acknowledgments: Vec::new(),
            mandatory,
            issue_states,
            github,
            previous: super::reassessment::History::Fresh("Fresh assessment requested."),
            recorded: Vec::new(),
        })
    }

    #[cfg(test)]
    pub(crate) fn mandatory_inputs(&self) -> &[Value] {
        &self.mandatory
    }

    pub(crate) fn model_acknowledgments(&self) -> Vec<Value> {
        self.acknowledgments
            .iter()
            .map(|acknowledgment| {
                let mut acknowledgment = acknowledgment.clone();
                acknowledgment["body"] = Value::String(
                    crate::redaction::redact_text(acknowledgment["body"].as_str().unwrap())
                        .into_owned(),
                );
                acknowledgment
            })
            .collect()
    }
    pub(super) fn inputs_for(&self, kind: super::ReviewKind) -> io::Result<Vec<Value>> {
        let mut inputs = self.model_mandatory_inputs();
        if !self.split_criteria {
            return Ok(inputs);
        }
        let roots = &self.roots;
        let (terms, mut scoped): (Vec<_>, Vec<_>) = inputs
            .drain(..)
            .partition(|input| input.get("definition").is_some());
        scoped.retain(|input| {
            let Some(selector) = InputSelector::from_input(input) else {
                return true;
            };
            let node = crate::sdk::HabeasNode::from(&selector);
            if roots.shared.contains(&node) {
                return true;
            }
            match kind {
                super::ReviewKind::Structural => roots.implementation.contains(&node),
                super::ReviewKind::Behavioral => {
                    roots.tests.contains(&node)
                        || matches!(selector, InputSelector::Requirements { .. })
                }
                super::ReviewKind::Standard => true,
            }
        });
        let needed = crate::terms::dependencies(
            &self.root,
            &self.domain.definitions,
            &self.outlines,
            json!({"inputs":scoped,"acknowledgments":self.acknowledgments})
                .as_object()
                .unwrap(),
            Some(&self.subject_text),
        )
        .map_err(io::Error::other)?;
        scoped.extend(terms.into_iter().filter(|term| {
            term["definition"]
                .as_str()
                .is_some_and(|name| needed.contains(name))
        }));
        Ok(scoped)
    }

    /// The mandatory inputs as supplied to the model: each input containing
    /// a `{fixme}` that names issues also lists their states, `open` or
    /// `closed`, under `github_issues`.
    pub(crate) fn model_mandatory_inputs(&self) -> Vec<Value> {
        self.mandatory
            .iter()
            .zip(
                self.issue_states
                    .iter()
                    .chain(std::iter::repeat(&Vec::new())),
            )
            .map(|(input, states)| {
                let mut input = input.clone();
                if let (false, Some(object)) = (states.is_empty(), input.as_object_mut()) {
                    object.insert(
                        "github_issues".to_owned(),
                        states
                            .iter()
                            .map(|(issue, state)| json!({"issue": issue, "state": state}))
                            .collect(),
                    );
                }
                input
            })
            .collect()
    }

    /// Inputs recorded as evidence: outline inputs keep only their file,
    /// selector, and hash.
    pub(crate) fn recorded_inputs(&self) -> &[Value] {
        &self.recorded
    }

    pub(crate) fn record_inputs(&mut self, inputs: &[Value]) {
        // A built-in's fixed text is supplied to the model but is not an
        // evidence input form.
        for input in inputs.iter().filter(|input| input.get("builtin").is_none()) {
            let input = recorded_input(input);
            if !self.recorded.contains(&input) {
                self.recorded.push(input);
            }
        }
    }

    /// Reads a selector as a model-facing input, recording a project-local
    /// absolute path relative to the project.
    pub(crate) fn read_selector(&self, selector: &InputSelector) -> io::Result<Value> {
        let definitions = &self.domain.definitions;
        source_input(
            &self.root,
            &self.access,
            &definitions,
            &self.outlines,
            selector,
        )
    }
}

fn source_input(
    root: &Path,
    access: &SourceAccess,
    definitions: &BTreeMap<String, Declaration>,
    outlines: &OutlineCache,
    selector: &InputSelector,
) -> io::Result<Value> {
    let normalized;
    let selector = match selector {
        InputSelector::Outline { file, item } => {
            let path = crate::inputs::project_relative(root, file);
            let relative = SourceAccess::relative(root, Path::new(&path))?;
            normalized = InputSelector::Outline {
                file: relative
                    .to_str()
                    .ok_or_else(|| io::Error::other("source path is not UTF-8"))?
                    .to_owned(),
                item: item.clone(),
            };
            access.file(root, &relative)?;
            &normalized
        }
        InputSelector::Definition { definition } => {
            if let Some(definition) = definitions.get(definition) {
                access.file(root, Path::new(&definition.file))?;
            }
            selector
        }
        InputSelector::Requirements { requirements } => {
            for (name, definition) in definitions {
                if definition.kind != DefinitionKind::Term
                    && crate::definition_glob::matches(requirements, name)
                {
                    access.file(root, Path::new(&definition.file))?;
                }
            }
            selector
        }
    };
    let resolved = crate::sdk::resolve_input(root, definitions, outlines, selector)
        .map_err(io::Error::other)?;
    for range in &resolved.ranges {
        access.file(root, Path::new(&range.file))?;
    }
    Ok(selector.to_model_input(&resolved))
}

/// The model-facing input carrying a built-in's fixed text.
pub(crate) fn builtin_input(name: &str) -> Value {
    let text = crate::builtins::builtin(name).map_or("", |builtin| builtin.text());
    json!({ "builtin": name, "text": [text] })
}

fn insert_selector(selectors: &mut Vec<InputSelector>, selector: InputSelector) {
    if !selectors.contains(&selector) {
        selectors.push(selector);
    }
}

/// The input a `{impl}` or `{test}` reference contributes: the enclosing
/// Markdown declaration, otherwise the smallest outline node the reference
/// belongs to, or the whole file in a plain-text source.
pub(crate) fn reference_selector(
    root: &Path,
    definitions: &BTreeMap<String, Declaration>,
    outlines: &OutlineCache,
    reference: &SourceReference,
) -> io::Result<InputSelector> {
    let file = reference
        .file
        .strip_prefix(root)
        .map_err(|_| io::Error::other("reference is outside project root"))?
        .to_str()
        .ok_or_else(|| io::Error::other("reference path is not UTF-8"))?
        .to_owned();
    if crate::outline::is_markdown_path(&reference.file)
        && let Some((name, declaration)) = definitions
            .iter()
            .filter(|(_, declaration)| {
                declaration.file == file
                    && declaration.line_start <= reference.line
                    && reference.line <= declaration.line_end
            })
            .min_by_key(|(_, declaration)| declaration.line_end - declaration.line_start)
    {
        return Ok(if declaration.kind == DefinitionKind::Term {
            InputSelector::Definition {
                definition: name.clone(),
            }
        } else {
            InputSelector::Requirements {
                requirements: name.clone(),
            }
        });
    }
    let parsed = outlines.parse(root, &file);
    let parsed = parsed
        .as_ref()
        .as_ref()
        .map_err(|error| io::Error::other(format!("cannot outline referenced source: {error}")))?;
    let item = if parsed.outline.language != "plain-text" {
        let index = parsed.reference_owner(reference.line, reference.column);
        parsed.outline.nodes[index].selector.clone()
    } else {
        String::new()
    };
    Ok(InputSelector::Outline { file, item })
}

fn definition_inputs(
    root: &Path,
    access: &SourceAccess,
    definitions: &BTreeMap<String, Declaration>,
    outlines: &OutlineCache,
    inputs: &[Value],
    subject: Option<&str>,
) -> io::Result<Vec<Value>> {
    let record = json!({ "inputs": inputs });
    crate::terms::dependencies(
        root,
        definitions,
        outlines,
        record.as_object().unwrap(),
        subject,
    )
    .map_err(io::Error::other)?
    .into_iter()
    .map(|definition| {
        let selector = InputSelector::Definition { definition };
        source_input(root, access, definitions, outlines, &selector)
    })
    .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::authoring::access::tests::git;

    // {test}`requirements.authoring.mandatory_inputs`
    pub(crate) fn role(kind: &str, name: &str) -> String {
        format!("{{{kind}}}`{name}`")
    }

    // {test}`requirements.authoring.mandatory_inputs`
    pub(crate) fn project() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("md")).unwrap();
        fs::create_dir_all(root.path().join("src")).unwrap();
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname='fixture'\nversion='0.1.0'\n",
        )
        .unwrap();
        fs::write(root.path().join("book.toml"), "[book]\nsrc='md'\n").unwrap();
        fs::write(
            root.path().join("md/requirements.md"),
            ":::{req} ready\nThe project MUST be ready.\n:::\n",
        )
        .unwrap();
        root
    }

    // {test}`requirements.authoring.structural_inputs`
    #[test]
    fn plain_implementation_reference_supplies_the_entire_file_as_the_only_root() {
        let root = project();
        let reference = role("impl", "requirements.ready");
        let lines = ["Before the reference", &reference, "After the reference"];
        fs::write(root.path().join("notes.txt"), lines.join("\n")).unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        assert!(sources.split_criteria);
        let files: Vec<_> = sources
            .mandatory_inputs()
            .iter()
            .filter(|input| input.get("file").is_some())
            .collect();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["file"], "notes.txt");
        assert_eq!(files[0]["item"], "");
        assert_eq!(files[0]["text"], serde_json::json!(lines));
    }

    // {test}`requirements.authoring.fixme_inputs`
    // {test}`requirements.definitions.dependencies`
    // {test}`requirements.ci.reference_set`
    // {test}`requirements.definitions.authoring_inputs`
    #[test]
    // {test}`requirements.authoring.redaction`
    fn acknowledgment_only_terms_are_supplied_and_validated_without_implementation_reads() {
        let root = project();
        let (path, configuration) = crate::execution_coverage::configure(root.path()).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, configuration).unwrap();
        fs::create_dir(root.path().join("evidence")).unwrap();
        let terms = ":::{definition} unit\n:phrase: unit\nA unit.\n:::\n\n:::{definition} boundary\n:phrase: boundary\nA {term}`terms.unit` at the limit.\n:::\n";
        fs::write(root.path().join("md/terms.md"), terms).unwrap();
        let source = "// :::{fixme} requirements.ready\n// The {term}`terms.boundary` is untested.\n// :::\nfn gap() { panic!(\"IMPLEMENTATION_BODY\"); }\n";
        fs::write(root.path().join("src/lib.rs"), source).unwrap();
        let mut sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let prompt = super::super::initial_prompt(&sources).unwrap().joined();
        assert!(prompt.contains("A unit."));
        assert!(prompt.contains("at the limit."));
        assert!(prompt.contains("is untested."));
        for (name, declaration) in [
            (
                "terms.unit",
                ":::{definition} unit\n:phrase: unit\nA unit.\n:::",
            ),
            (
                "terms.boundary",
                ":::{definition} boundary\n:phrase: boundary\nA {term}`terms.unit` at the limit.\n:::",
            ),
        ] {
            let entry = sources
                .mandatory_inputs()
                .iter()
                .find(|i| i["definition"] == name)
                .unwrap();
            assert_eq!(
                entry["text"],
                json!(declaration.lines().collect::<Vec<_>>())
            );
        }
        assert!(!prompt.contains("IMPLEMENTATION_BODY"));
        assert!(
            !sources
                .mandatory_inputs()
                .iter()
                .any(|input| input.get("item").is_some())
        );
        let secret = crate::redaction::tests::github_token();
        fs::write(
            root.path().join("src/lib.rs"),
            source.replace("is untested.", &format!("is untested. {secret}")),
        )
        .unwrap();
        let protected = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let body = &protected.model_acknowledgments()[0]["body"];
        assert!(body.as_str().unwrap().contains("[REDACTED:GitHub Token]"));
        assert!(!body.as_str().unwrap().contains(&secret));
        fs::write(root.path().join("src/lib.rs"), source).unwrap();
        let mandatory = sources.mandatory_inputs().to_vec();
        sources.record_inputs(&mandatory);
        let record = json!({
            "requirement": "The project MUST be ready.",
            "determination": {"FIXME": ["The {term}`terms.boundary` is untested."]},
            "rationale": "The boundary test is acknowledged as missing.",
            "references": sources.reference_set,
            "inputs": sources.recorded_inputs(),
        });
        let path = root.path().join("evidence/requirements.ready.json");
        fs::write(&path, record.to_string()).unwrap();
        let check = || {
            crate::evidence::validate_repository(root.path())
                .unwrap()
                .errors
        };
        assert!(check().is_empty(), "{:?}", check());

        // An unread body can change without changing the judgment's inputs.
        fs::write(
            root.path().join("src/lib.rs"),
            source.replace("panic!(\"IMPLEMENTATION_BODY\")", "let _value = 1"),
        )
        .unwrap();
        assert!(check().is_empty(), "{:?}", check());

        // The acknowledgment introduces a real, transitive term dependency.
        fs::write(
            root.path().join("md/terms.md"),
            terms.replace("A unit.", "A changed unit."),
        )
        .unwrap();
        let errors = check().join("\n");
        assert!(
            errors.contains("input text changed for Definition { definition: \"terms.unit\" }"),
            "{errors}"
        );
        fs::write(root.path().join("md/terms.md"), terms).unwrap();
        let mut missing = record.clone();
        missing["inputs"]
            .as_array_mut()
            .unwrap()
            .retain(|input| input["definition"] != "terms.boundary");
        fs::write(&path, missing.to_string()).unwrap();
        let errors = check().join("\n");
        assert!(
            errors.contains("expected exactly one definition input for terms.boundary, found 0"),
            "{errors}"
        );
    }

    // {test}`requirements.references.outline_comments`
    // {test}`requirements.references.authoring_inputs`
    #[test]
    fn direct_test_edges_select_the_nested_item_without_expanding_its_citations() {
        let root = project();
        fs::write(root.path().join("md/requirements.md"), format!(
            ":::{{req}} ready\nReady MUST work.\n:::\n\n:::{{example}} case\n{} {}\n:::\n\n:::{{req}} declaration_only\nA declaration.\n:::\n\n:::{{req}} source_only\nAnother declaration.\n:::\n",
            role("test", "requirements.ready"),
            role("cite", "requirements.declaration_only"),
        )).unwrap();
        fs::write(
            root.path().join("src/lib.rs"),
            format!(
                "mod tests {{\n    // {} {}\n    fn nested() {{}}\n    fn sibling() {{}}\n}}\n",
                role("test", "requirements.ready"),
                role("cite", "requirements.source_only"),
            ),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let inputs = sources.mandatory_inputs();
        let source: Vec<_> = inputs
            .iter()
            .filter(|input| input["file"] == "src/lib.rs")
            .collect();
        assert_eq!(source.len(), 1, "{inputs:?}");
        assert_eq!(source[0]["item"], "mod[tests]/fn[nested]");
        assert!(!source[0]["text"].to_string().contains("fn sibling"));
        let mut declarations: Vec<_> = inputs
            .iter()
            .filter_map(|input| input["requirements"].as_str())
            .collect();
        declarations.sort_unstable();
        assert_eq!(declarations, ["requirements.case", "requirements.ready"]);
    }

    // {test}`requirements.authoring.complete_initial_bundle`
    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.authoring_input`
    // {test}`requirements.examples.authoring_inputs`
    // {test}`requirements.references.authoring_inputs`
    // {test}`requirements.definitions.authoring_inputs`
    // {test}`requirements.ci.authoring_inputs`
    // {test}`requirements.ci.reference_set`
    #[test]
    fn bundle_combines_direct_references_terms_and_current_existing_selectors() {
        let root = project();
        let terms = format!(
            ":::{{definition}} unit\n:phrase: unit\nA {}.\n:::\n\n:::{{definition}} value\n:phrase: value\nA {}.\n:::\n",
            role("term", "terms.value"),
            role("term", "terms.unit")
        );
        fs::write(root.path().join("md/terms.md"), terms).unwrap();
        let declarations = format!(
            ":::{{req}} ready\nReady uses {} and {}.\n:::\n\n:::{{req}} base\nBase cites {}.\n:::\n\n:::{{req}} distant\nDistant MUST work.\n:::\n\n:::{{example}} case\nReady example. {} {}\n:::\n",
            role("cite", "requirements.base"),
            role("term", "terms.unit"),
            role("cite", "requirements.distant"),
            role("cite", "requirements.ready"),
            role("test", "requirements.ready")
        );
        fs::write(root.path().join("md/requirements.md"), declarations).unwrap();
        fs::write(root.path().join("src/lib.rs"), format!("struct Thing;\nimpl Thing {{\n    // {}\n    fn run(&self) {{}}\n    fn unrelated(&self) {{}}\n}}\n// {}\nfn test_ready() {{}}\n", role("impl", "requirements.ready"), role("test", "requirements.ready"))).unwrap();
        fs::write(root.path().join("notes.txt"), "new source text\n").unwrap();
        fs::create_dir(root.path().join("evidence")).unwrap();
        fs::write(
            root.path().join("evidence/requirements.ready.json"),
            json!({
                "determination": false, "rationale": "old secret judgment",
                "inputs": [{"file":"notes.txt", "line_start":1, "line_end":1, "text":["old text"]}]
            })
            .to_string(),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        // The recorded digest covers the same `{impl}` and `{test}` edges.
        assert_eq!(
            sources.reference_set,
            crate::evidence::reference_set_digest_for(root.path(), "requirements.ready").unwrap()
        );
        let inputs = sources.mandatory_inputs();
        assert!(sources.recorded_inputs().is_empty());
        assert!(
            inputs
                .iter()
                .any(|input| input["item"] == "impl[Thing]/fn[run]")
        );
        assert!(inputs.iter().any(|input| input["item"] == "fn[test_ready]"));
        assert!(!inputs.iter().any(|input| input["item"] == "impl[Thing]"));
        assert!(
            inputs
                .iter()
                .any(|input| input["requirements"] == "requirements.case")
        );
        assert!(
            inputs
                .iter()
                .any(|input| input["requirements"] == "requirements.base")
        );
        assert!(
            !inputs
                .iter()
                .any(|input| input["requirements"] == "requirements.distant")
        );
        assert_eq!(
            inputs
                .iter()
                .filter(|input| input.get("definition").is_some())
                .count(),
            2
        );
        // Earlier evidence inputs are not carried forward.
        assert!(!inputs.iter().any(|input| input["file"] == "notes.txt"));
        assert!(
            !serde_json::to_string(inputs)
                .unwrap()
                .contains("old secret judgment")
        );
        let example = AssessmentSources::prepare(root.path(), "requirements.case").unwrap();
        assert!(matches!(
            example.subject_kind,
            AssessmentKind::Definition(DefinitionKind::Example, false)
        ));
        assert_eq!(
            example.mandatory_inputs()[0]["requirements"],
            "requirements.case"
        );
        assert_eq!(
            example.mandatory_inputs()[0]["text"],
            json!([
                ":::{example} case",
                format!(
                    "Ready example. {} {}",
                    role("cite", "requirements.ready"),
                    role("test", "requirements.ready")
                ),
                ":::"
            ])
        );
    }

    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.ci.authoring_inputs`
    // {test}`requirements.authoring_input`
    #[test]
    fn unresolvable_earlier_inputs_do_not_block_reassessment() {
        let root = project();
        fs::create_dir(root.path().join("evidence")).unwrap();
        fs::write(
            root.path().join("evidence/requirements.ready.json"),
            json!({
                "inputs": [
                    {"file":"missing.txt", "line_start":1, "line_end":1},
                    {"rust_file":"src/lib.rs", "rust_item":"fn[removed]", "text":["fn removed() {}"]},
                    {"requirements":"requirements.removed", "matches":["requirements.removed"], "text":["gone"]}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        assert_eq!(
            sources.mandatory_inputs(),
            &[json!({
                "requirements": "requirements.ready",
                "matches": ["requirements.ready"],
                "text": [":::{req} ready", "The project MUST be ready.", ":::"]
            })]
        );
        assert!(AssessmentSources::prepare(root.path(), "missing").is_err());
    }

    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.ci.authoring_inputs`
    #[test]
    fn earlier_evidence_inputs_and_judgments_are_not_carried_forward() {
        let root = project();
        fs::write(root.path().join("notes.txt"), "current source\n").unwrap();
        fs::create_dir_all(root.path().join("evidence")).unwrap();
        let old = json!({
            "requirement": "The project MUST be ready.",
            "determination": false,
            "rationale": "old secret judgment",
            "inputs": [
                {"file":"evidence/requirements.ready.json", "line_start":1, "line_end":1, "text":["old judgment"]},
                {"file":"notes.txt", "line_start":1, "line_end":1, "text":["old source"]},
            ]
        });
        let path = root.path().join("evidence/requirements.ready.json");
        fs::write(&path, old.to_string()).unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let supplied = serde_json::to_string(sources.mandatory_inputs()).unwrap();
        assert!(!supplied.contains("notes.txt"), "{supplied}");
        assert!(!supplied.contains("evidence/"), "{supplied}");
        assert!(!supplied.contains("old secret judgment"), "{supplied}");
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(path).unwrap()).unwrap(),
            old
        );
    }

    // {test}`requirements.authoring.source_tools`
    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.definitions.authoring_inputs`
    // {test}`requirements.authoring_input`
    // {test}`requirements.references.authoring_inputs`
    // {test}`requirements.authoring.read_denial`
    // {test}`requirements.references.discovery`
    #[test]
    fn mandatory_inputs_can_read_untracked_declarations_and_terms() {
        let root = project();
        git(root.path(), &["init", "--quiet"]);
        git(root.path(), &["add", "Cargo.toml", "book.toml"]);
        AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        git(root.path(), &["add", "md"]);
        fs::write(
            root.path().join("src/lib.rs"),
            format!(
                "// {}\nfn ready() {{}}\n",
                role("test", "requirements.ready")
            ),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let supplied = serde_json::to_string(sources.mandatory_inputs()).unwrap();
        assert!(supplied.contains("src/lib.rs"), "{supplied}");
        fs::write(
            root.path().join("md/terms.md"),
            ":::{definition} ready\n:phrase: ready\nReady to proceed.\n:::\n",
        )
        .unwrap();
        fs::write(
            root.path().join("src/lib.rs"),
            format!(
                "// {} {}\nfn ready() {{}}\n",
                role("test", "requirements.ready"),
                role("term", "terms.ready")
            ),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        assert!(
            sources
                .mandatory_inputs()
                .iter()
                .any(|input| input["definition"] == "terms.ready")
        );
    }

    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.authoring.read_denial`
    #[cfg(unix)]
    // {test}`requirements.references.anchors`
    #[test]
    fn mandatory_inputs_through_symlinks_leaving_the_project_abort_preparation() {
        let root = project();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.rs"), "fn secret() {}\n").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.rs"),
            root.path().join("src/escape.rs"),
        )
        .unwrap();
        fs::write(
            root.path().join("md/requirements.md"),
            ":::{req} ready\n:impl: src/escape.rs\nThe project MUST be ready.\n:::\n",
        )
        .unwrap();
        let error = AssessmentSources::prepare(root.path(), "requirements.ready")
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("src/escape.rs"), "{error}");
        assert!(error.to_string().contains("outside"), "{error}");
    }

    // {test}`requirements.authoring.mandatory_inputs`
    #[test]
    fn mandatory_anchors_respect_git_metadata_and_nested_ignore_exceptions() {
        let root = project();
        fs::create_dir(root.path().join(".git")).unwrap();
        fs::write(root.path().join(".git/config"), "[core]\n").unwrap();
        fs::write(root.path().join("src/.gitignore"), "*.rs\n!keep.rs\n").unwrap();
        for file in ["src/ignore.rs", "src/keep.rs"] {
            fs::write(root.path().join(file), "fn check() {}\n").unwrap();
        }
        for file in [".git/config", "src/ignore.rs", "src/keep.rs"] {
            fs::write(
                root.path().join("md/requirements.md"),
                format!(":::{{req}} ready\n:test: {file}\nThe project MUST be ready.\n:::\n"),
            )
            .unwrap();
            let prepared = AssessmentSources::prepare(root.path(), "requirements.ready");
            if file == "src/keep.rs" {
                assert!(
                    prepared
                        .unwrap()
                        .mandatory_inputs()
                        .iter()
                        .any(|input| input["file"] == file)
                );
            } else {
                let error = prepared.err().expect("hidden mandatory input");
                assert_eq!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied,
                    "{file}: {error}"
                );
                assert!(error.to_string().contains(file), "{error}");
            }
        }
    }

    // {test}`requirements.configuration.evidence_paths`
    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.authoring.read_denial`
    #[test]
    fn disallowed_mandatory_inputs_abort_preparation() {
        let root = project();
        fs::write(root.path().join(".gitignore"), "md/requirements.md\n").unwrap();
        let error = AssessmentSources::prepare(root.path(), "requirements.ready")
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("md/requirements.md"), "{error}");
    }

    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.references.citation_review`
    #[test]
    fn citation_review_inputs_combine_item_declarations_terms_and_built_ins_once() {
        let root = project();
        fs::write(
            root.path().join("md/terms.md"),
            ":::{definition} unit\n:phrase: unit\nA unit.\n:::\n",
        )
        .unwrap();
        fs::write(
            root.path().join("md/requirements.md"),
            format!(
                ":::{{req}} ready\nReady uses {}.\n:::\n\n:::{{req}} other\nOther uses {}.\n:::\n",
                role("term", "terms.unit"),
                role("term", "terms.unit")
            ),
        )
        .unwrap();
        let util = "// :::{cite} habeas:util\n// Glue.\n// :::\n".to_owned();
        fs::write(
            root.path().join("src/lib.rs"),
            format!(
                "// {}\n// {}\n// {}\n{util}{util}fn helper() {{}}\n",
                role("cite", "requirements.ready"),
                role("cite", "requirements.ready"),
                role("cite", "requirements.other"),
            ),
        )
        .unwrap();
        let sources = AssessmentSources::prepare_citation(
            crate::sdk::HabeasDomain::discover(root.path()).unwrap(),
            "src/lib.rs",
            "fn[helper]",
        )
        .unwrap();
        let inputs = sources.mandatory_inputs();
        // The item, each cited declaration once, the shared term once, and the
        // built-in text once.
        assert_eq!(inputs[0]["item"], "fn[helper]");
        let count =
            |key: &str, value: &str| inputs.iter().filter(|input| input[key] == value).count();
        assert_eq!(
            count("requirements", "requirements.ready"),
            1,
            "{inputs:#?}"
        );
        assert_eq!(
            count("requirements", "requirements.other"),
            1,
            "{inputs:#?}"
        );
        assert_eq!(count("definition", "terms.unit"), 1, "{inputs:#?}");
        assert_eq!(count("builtin", "habeas:util"), 1, "{inputs:#?}");
        assert_eq!(inputs.len(), 5, "{inputs:#?}");

        // An unresolvable mandatory input aborts preparation.
        fs::write(root.path().join(".gitignore"), "md/terms.md\n").unwrap();
        let error = AssessmentSources::prepare_citation(
            crate::sdk::HabeasDomain::discover(root.path()).unwrap(),
            "src/lib.rs",
            "fn[helper]",
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("md/terms.md"), "{error}");
    }

    // {test}`requirements.references.authoring_inputs`
    // {test}`requirements.references.roles`
    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.examples.definition`
    #[test]
    fn only_edges_leaving_the_subject_contribute_inputs() {
        let root = project();
        let declarations = format!(
            ":::{{req}} ready\nReady relies on {} and refines {}.\n:::\n\n:::{{req}} base\nBase MUST hold.\n:::\n\n:::{{req}} parent\nParent MUST hold.\n:::\n\n:::{{example}} citer\nA case relying on ready. {}\n:::\n\n:::{{example}} tester\nA ready case. {} {}\n:::\n",
            role("cite", "requirements.base"),
            role("impl", "requirements.parent"),
            role("cite", "requirements.ready"),
            role("cite", "requirements.base"),
            role("test", "requirements.ready")
        );
        fs::write(root.path().join("md/requirements.md"), declarations).unwrap();
        fs::write(
            root.path().join("src/lib.rs"),
            format!(
                "// {}\nfn run() {{}}\n// {}\nfn helper() {{}}\n// {}\nfn check() {{}}\n",
                role("impl", "requirements.ready"),
                role("cite", "requirements.ready"),
                role("test", "requirements.ready")
            ),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let inputs = sources.mandatory_inputs();
        let has_requirements =
            |name: &str| inputs.iter().any(|input| input["requirements"] == name);
        let has_item = |item: &str| inputs.iter().any(|input| input["item"] == item);
        assert!(has_requirements("requirements.ready"));
        assert!(has_requirements("requirements.base"), "{inputs:#?}");
        assert!(has_requirements("requirements.tester"), "{inputs:#?}");
        assert!(has_item("fn[run]"), "{inputs:#?}");
        assert!(has_item("fn[check]"), "{inputs:#?}");
        assert!(!has_item("fn[helper]"), "{inputs:#?}");
        assert!(!has_requirements("requirements.citer"), "{inputs:#?}");
        assert!(!has_requirements("requirements.parent"), "{inputs:#?}");

        let example = AssessmentSources::prepare(root.path(), "requirements.citer").unwrap();
        assert!(
            example
                .mandatory_inputs()
                .iter()
                .any(|input| input["requirements"] == "requirements.ready"),
            "{:#?}",
            example.mandatory_inputs()
        );

        let parent = AssessmentSources::prepare(root.path(), "requirements.parent").unwrap();
        let inputs = parent.mandatory_inputs();
        assert!(
            inputs
                .iter()
                .any(|input| input["requirements"] == "requirements.ready"),
            "{inputs:#?}"
        );
        assert!(
            !inputs
                .iter()
                .any(|input| input["requirements"] == "requirements.base"),
            "{inputs:#?}"
        );
    }

    // {test}`requirements.references.anchors`
    // {test}`requirements.references.authoring_inputs`
    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.authoring_input`
    // {test}`requirements.authoring.no_line_numbers`
    #[test]
    fn anchored_files_contribute_root_node_inputs() {
        let root = project();
        fs::create_dir_all(root.path().join("skills")).unwrap();
        fs::write(root.path().join("skills/ready.md"), "# Skill\nBe ready.\n").unwrap();
        fs::write(
            root.path().join("md/requirements.md"),
            ":::{req} ready\n:impl: skills/ready.md\n:test: skills/ready.md\nThe project MUST be ready.\n\nKeep the whole body.\n:impl: this is body text\n:::\n",
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let inputs = sources.mandatory_inputs();
        let hash =
            crate::inputs::outline_input(root.path(), "skills/ready.md", "").unwrap()["hash"]
                .clone();
        assert_eq!(
            inputs,
            &[
                json!({
                    "requirements": "requirements.ready",
                    "matches": ["requirements.ready"],
                    "text": [":::{req} ready", "The project MUST be ready.", "", "Keep the whole body.", ":impl: this is body text", ":::"]
                }),
                json!({
                    "file": "skills/ready.md",
                    "item": "",
                    "hash": hash,
                    "kind": "file",
                    "text": ["# Skill", "Be ready."]
                }),
            ]
        );
        assert_eq!(
            sources.subject_text,
            "The project MUST be ready.\n\nKeep the whole body.\n:impl: this is body text"
        );
    }

    // {test}`requirements.references.authoring_inputs`
    // {test}`requirements.references.anchors`
    // {test}`requirements.authoring.mandatory_inputs`
    #[test]
    fn test_anchors_supply_only_the_selected_node() {
        let root = project();
        fs::write(
            root.path().join("src/lib.rs"),
            "fn target() { assert_eq!(1, 1); }\nfn sibling() { panic!(\"UNRELATED_SOURCE\"); }\n",
        )
        .unwrap();
        fs::write(
            root.path().join("md/requirements.md"),
            ":::{req} ready\n:test: src/lib.rs#fn[target]\nThe project MUST be ready.\n:::\n",
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let inputs = sources.mandatory_inputs();
        assert_eq!(inputs.len(), 2, "{inputs:?}");
        let expected =
            crate::inputs::outline_input(root.path(), "src/lib.rs", "fn[target]").unwrap();
        for key in ["file", "item", "hash"] {
            assert_eq!(inputs[1][key], expected[key]);
        }
        assert_eq!(inputs[1]["kind"], "fn");
        assert_eq!(
            inputs[1]["text"],
            json!(["fn target() { assert_eq!(1, 1); }"])
        );
        let prompt = super::super::criterion_prompt(&sources, super::super::ReviewKind::Behavioral)
            .unwrap()
            .joined();
        assert!(prompt.contains("assert_eq!(1, 1)"), "{prompt}");
        assert!(!prompt.contains("UNRELATED_SOURCE"), "{prompt}");
        assert!(!prompt.contains("fn sibling"), "{prompt}");
    }

    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.references.anchors`
    // {test}`requirements.authoring.read_denial.mandatory`
    #[test]
    fn outside_test_anchors_stay_outside_the_project_with_an_allow_rule() {
        let root = project();
        let outside = tempfile::tempdir().unwrap();
        let path = outside.path().join("check.txt");
        fs::write(&path, "CHECK_OUTSIDE_SOURCE\n").unwrap();
        let relative = format!(
            "../{}/check.txt",
            outside.path().file_name().unwrap().to_str().unwrap()
        );
        for anchor in [path.to_string_lossy().into_owned(), relative] {
            fs::write(
                root.path().join("md/requirements.md"),
                format!(":::{{req}} ready\n:test: {anchor}\nThe project MUST be ready.\n:::\n"),
            )
            .unwrap();
            let config = root.path().join("habeas.toml");
            fs::write(&config, "version = 1\n").unwrap();
            let error = AssessmentSources::prepare(root.path(), "requirements.ready")
                .err()
                .unwrap();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
            assert!(error.to_string().contains("outside"), "{error}");
            fs::write(
                &config,
                format!("version = 1\n[evidence]\nallow = ['{}']\n", path.display()),
            )
            .unwrap();
            assert!(AssessmentSources::prepare(root.path(), "requirements.ready").is_err());
        }
    }

    // {test}`requirements.authoring.fixme_inputs`
    #[test]
    fn acknowledgment_order_follows_file_then_source_position_even_when_names_sort_backwards() {
        let root = project();
        let comment = |name: &str, body: &str| {
            format!("// :::{{fixme}} requirements.ready\n// {body}\n// :::\nfn {name}() {{}}\n")
        };
        fs::write(
            root.path().join("src/z.rs"),
            comment("middle", "Middle description."),
        )
        .unwrap();
        fs::write(
            root.path().join("src/a.rs"),
            format!(
                "{}\n{}",
                comment("zeta", "Z description."),
                comment("alpha", "A description.")
            ),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let entries = sources.model_acknowledgments();
        let locations: Vec<_> = entries
            .iter()
            .map(|a| {
                (
                    a["file"].as_str().unwrap(),
                    a["item"].as_str().unwrap(),
                    a["body"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            locations,
            [
                ("src/a.rs", "fn[zeta]", "Z description."),
                ("src/a.rs", "fn[alpha]", "A description."),
                ("src/z.rs", "fn[middle]", "Middle description.")
            ]
        );
    }

    // {test}`requirements.authoring.github_reads.acknowledgments`
    // {test}`requirements.authoring.fixme_inputs`
    #[test]
    fn acknowledgment_metadata_is_ordered_and_deduplicates_issue_options() {
        let root = project();
        let acknowledgment = |issues: &str, body: &str| {
            format!(":::{{fixme}} requirements.ready\n{issues}{body}\n:::\n")
        };
        let first = acknowledgment(
            ":github: o/r#2\n:github: o/r#1\n:github: o/r#2\n",
            "First gap.",
        );
        let second = acknowledgment("", "Second gap.");
        fs::write(root.path().join("a.txt"), format!("{first}\n{second}")).unwrap();
        let invalid = [
            acknowledgment(":unsupported: option\n", "Unsupported option gap."),
            acknowledgment(":github: not-an-issue\n", "Malformed issue gap."),
            acknowledgment(":github: o/r#3\n", ""),
            ":::{fixme} requirements.ready\nUnclosed gap.\n".to_owned(),
        ];
        fs::write(root.path().join("invalid.txt"), invalid.join("\n")).unwrap();
        fs::write(root.path().join("z.txt"), acknowledgment("", "Last gap.")).unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let metadata = sources.model_acknowledgments();
        assert_eq!(metadata.len(), 3, "{metadata:?}");
        assert_eq!(
            metadata
                .iter()
                .map(|m| m["file"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["a.txt", "a.txt", "z.txt"]
        );
        assert!(
            metadata[0]["body"]
                .as_str()
                .unwrap()
                .contains(":github: o/r#2\n:github: o/r#1\n:github: o/r#2\nFirst gap."),
            "{metadata:?}"
        );
        assert!(
            metadata[1]["body"]
                .as_str()
                .unwrap()
                .contains("Second gap.")
        );
        assert!(metadata[2]["body"].as_str().unwrap().contains("Last gap."));
        assert_eq!(metadata[0]["item"], "<root>");
        assert_eq!(
            metadata[0]["issues"],
            json!([
                {"reference":"o/r#2","state":"open"}, {"reference":"o/r#1","state":"open"}
            ])
        );
        assert!(
            sources
                .mandatory_inputs()
                .iter()
                .all(|input| input.get("file").is_none()),
            "{:?}",
            sources.mandatory_inputs()
        );
    }

    // {test}`requirements.authoring.fixme_inputs`
    #[cfg(unix)]
    #[test]
    fn inaccessible_acknowledgment_source_aborts_preparation() {
        use std::os::unix::fs::PermissionsExt;
        let root = project();
        let path = root.path().join("src/gap.rs");
        fs::write(
            &path,
            "// :::{fixme} requirements.ready\n// Untested.\n// :::\nfn gap() {}\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&path).is_ok() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            return;
        }
        let result = AssessmentSources::prepare(root.path(), "requirements.ready");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let error = result.err().unwrap();
        assert!(error.to_string().contains("gap.rs"), "{error}");
        assert!(error.to_string().contains("Permission denied"), "{error}");
    }
    // {test}`requirements.references.anchors`
    // {test}`requirements.authoring.read_denial`
    // {test}`requirements.authoring.read_denial.mandatory`
    #[test]
    // {test}`requirements.authoring.mandatory_inputs`
    fn unreadable_or_denied_anchors_fail_before_inference() {
        let root = project();
        fs::write(
            root.path().join("md/requirements.md"),
            ":::{req} ready\n:impl: skills/missing.md\nThe project MUST be ready.\n:::\n",
        )
        .unwrap();
        let error = AssessmentSources::prepare(root.path(), "requirements.ready")
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("requirements.ready: cannot read :impl: anchor skills/missing.md"),
            "{error}"
        );

        // An anchor naming a node its existing file lacks fails the same way.
        fs::write(root.path().join("src/lib.rs"), "fn present() {}\n").unwrap();
        fs::write(
            root.path().join("md/requirements.md"),
            ":::{req} ready\n:impl: src/lib.rs#fn[missing]\nThe project MUST be ready.\n:::\n",
        )
        .unwrap();
        let error = AssessmentSources::prepare(root.path(), "requirements.ready")
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("cannot read :impl: anchor src/lib.rs#fn[missing]"),
            "{error}"
        );

        fs::create_dir_all(root.path().join("private")).unwrap();
        fs::write(root.path().join("private/skill.md"), "secret\n").unwrap();
        fs::write(
            root.path().join("md/requirements.md"),
            ":::{req} ready\n:impl: private/skill.md\nThe project MUST be ready.\n:::\n",
        )
        .unwrap();
        fs::write(root.path().join(".gitignore"), "private\n").unwrap();
        let error = AssessmentSources::prepare(root.path(), "requirements.ready")
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("private/skill.md"), "{error}");
    }

    // {test}`requirements.authoring.adaptive.acknowledgments`
    // {test}`requirements.references.authoring_inputs`
    // {test}`requirements.references.builtin_definitions`
    // {test}`requirements.references.site_review`
    // {test}`requirements.authoring.adaptive`
    // {test}`requirements.authoring.fixme_inputs`
    #[test]
    fn cited_built_ins_contribute_their_text_and_fixmes_in_own_sites_do_not() {
        let project = crate::authoring::tests::citing_site_project();
        let root = project.path();
        let fixme = |issue: &str| {
            format!(
                "    // :::{{fixme}} requirements.rule\n    // :github: o/r#{issue}\n    // Panics instead of reporting.\n    // :::\n"
            )
        };
        let source = crate::sites::tests::SOURCE
            .replace(
                "fn check_two() {}",
                &format!("fn check_two() {{\n{}}}", fixme("1")),
            )
            .replace(
                "fn other() { panic!(\"y\"); }",
                &format!("fn other() {{\n{}}}", fixme("2")),
            );
        fs::write(root.join("src/lib.rs"), &source).unwrap();
        let sources = AssessmentSources::prepare(root, "requirements.rule").unwrap();
        assert!(sources.has_applicable_fixme);
        let own_site = AssessmentSources::prepare_site(
            crate::sdk::HabeasDomain::discover(root).unwrap(),
            "requirements.rule",
            "src/lib.rs",
            "fn[check_two]",
        )
        .unwrap();
        assert!(own_site.has_applicable_fixme);
        let clean_site = AssessmentSources::prepare_site(
            crate::sdk::HabeasDomain::discover(root).unwrap(),
            "requirements.rule",
            "src/lib.rs",
            "fn[check_one]",
        )
        .unwrap();
        assert!(!clean_site.has_applicable_fixme);
        assert!(clean_site.model_acknowledgments().is_empty());
        let only_site = source.replace(&fixme("2"), "");
        fs::write(root.join("src/lib.rs"), only_site).unwrap();
        assert!(
            !AssessmentSources::prepare(root, "requirements.rule")
                .unwrap()
                .has_applicable_fixme
        );
        fs::write(root.join("src/lib.rs"), &source).unwrap();
        let mandatory = sources.mandatory_inputs();
        let items = mandatory
            .iter()
            .filter_map(|input| input["item"].as_str())
            .collect::<Vec<_>>();
        // Only the acknowledgment outside the subject's own sites belongs to
        // this assessment, and it contributes no containing source.
        assert!(items.is_empty(), "{mandatory:#?}");
        let acknowledgments = sources.model_acknowledgments();
        assert_eq!(acknowledgments.len(), 1, "{acknowledgments:#?}");
        assert_eq!(acknowledgments[0]["item"], "fn[other]");
        assert_eq!(acknowledgments[0]["issues"][0]["reference"], "o/r#2");
        // A cited built-in contributes its fixed text once, and a cited
        // declaration its own declaration.
        assert_eq!(
            mandatory
                .iter()
                .filter(|input| input["builtin"] == "habeas:util")
                .collect::<Vec<_>>(),
            [&builtin_input("habeas:util")]
        );
        assert!(
            mandatory
                .iter()
                .any(|input| input["requirements"] == "requirements.other"),
            "{mandatory:#?}"
        );
    }

    // {test}`requirements.references.authoring_inputs`
    // {test}`requirements.references.outline_comments`
    // {test}`requirements.references.anchors`
    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.authoring.fixme_inputs`
    // {test}`requirements.references.roles`
    #[test]
    fn references_contribute_their_owning_outline_nodes() {
        let root = project();
        fs::create_dir_all(root.path().join("docs")).unwrap();
        fs::write(
            root.path().join("md/requirements.md"),
            ":::{req} ready\n:impl: src/lib.rs#mod[inner]\nThe project MUST be ready.\n:::\n",
        )
        .unwrap();
        // A `{fixme}` contributes metadata for the node its comment belongs to;
        // an unnamed one is not an acknowledgment edge.
        fs::write(
            root.path().join("src/lib.rs"),
            "mod inner {\n    fn unrelated() {}\n}\n\n// :::{fixme} requirements.ready\n// The gap.\n// :::\nfn gap() {}\n\n// :::{fixme}\n// :github: example/app#1\n// :::\nfn tracked() {}\n",
        )
        .unwrap();
        fs::write(
            root.path().join("docs/guide.md"),
            format!(
                "# Intro\n\nText.\n\n# Usage\n\nSee {}.\n",
                role("test", "requirements.ready")
            ),
        )
        .unwrap();
        fs::write(
            root.path().join("notes.txt"),
            format!("first\n{}\n", role("test", "requirements.ready")),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let items = sources
            .mandatory_inputs()
            .iter()
            .filter(|input| input.get("item").is_some())
            .map(|input| {
                (
                    input["file"].as_str().unwrap(),
                    input["item"].as_str().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(items.len(), 3);
        assert!(items.contains(&("src/lib.rs", "mod[inner]")));
        assert_eq!(items[0].0, "docs/guide.md");
        assert!(
            items[0].1.starts_with("section[Usage]/paragraph@"),
            "{items:#?}"
        );
        // A plain-text file contributes the complete file.
        assert_eq!(items[1], ("notes.txt", ""));
        let acknowledgments = sources.model_acknowledgments();
        assert_eq!(acknowledgments.len(), 1, "{acknowledgments:#?}");
        assert_eq!(acknowledgments[0]["file"], "src/lib.rs");
        assert_eq!(acknowledgments[0]["item"], "fn[gap]");
        assert_eq!(acknowledgments[0]["body"], "The gap.");
    }

    // {test}`requirements.references.authoring_inputs`
    #[test]
    fn references_in_terminology_declarations_contribute_that_declaration() {
        let root = project();
        fs::write(
            root.path().join("md/requirements.md"),
            format!(
                ":::{{req}} ready\nThe project MUST be ready.\n:::\n\n:::{{definition}} widget\n:phrase: widget\n\nA part that is ready, as {} shows.\n:::\n",
                role("test", "requirements.ready")
            ),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        let definitions = sources
            .mandatory_inputs()
            .iter()
            .filter_map(|input| input.get("definition"))
            .collect::<Vec<_>>();
        assert_eq!(definitions, [&json!("requirements.widget")]);
        // The declaration contributes as a whole, not as a Markdown section.
        assert!(
            !sources
                .mandatory_inputs()
                .iter()
                .any(|input| input["file"] == "md/requirements.md"),
            "{:?}",
            sources.mandatory_inputs()
        );
    }

    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.authoring.read_denial`
    #[test]
    fn evidence_anchors_and_aliases_follow_project_ignore_rules() {
        let root = project();
        fs::create_dir_all(root.path().join("evidence")).unwrap();
        fs::write(root.path().join("evidence/report.md"), "# Report\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("evidence", root.path().join("alias")).unwrap();
        let declaration = |anchor: &str| {
            fs::write(
                root.path().join("md/requirements.md"),
                format!(":::{{req}} ready\n:test: {anchor}\nThe project MUST be ready.\n:::\n"),
            )
            .unwrap();
        };
        let has_file = |sources: &AssessmentSources, file: &str| {
            sources
                .mandatory_inputs()
                .iter()
                .any(|input| input["file"] == file)
        };

        declaration("evidence/report.md");
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        assert!(has_file(&sources, "evidence/report.md"));
        fs::write(root.path().join(".gitignore"), "/evidence/\n").unwrap();
        assert!(AssessmentSources::prepare(root.path(), "requirements.ready").is_err());
        #[cfg(unix)]
        {
            declaration("alias/report.md");
            assert!(AssessmentSources::prepare(root.path(), "requirements.ready").is_err());
        }
    }

    // {test}`requirements.authoring.mandatory_inputs`
    // {test}`requirements.references.authoring_inputs`
    #[test]
    fn generated_evidence_references_are_omitted_by_default() {
        let root = project();
        fs::create_dir_all(root.path().join("evidence")).unwrap();
        fs::write(
            root.path().join("evidence/notes.md"),
            format!("# Notes\n\n{}\n", role("test", "requirements.ready")),
        )
        .unwrap();
        fs::write(
            root.path().join("src/literal.rs"),
            format!(
                "const REFERENCE: &str = {:?};\n",
                role("test", "requirements.ready")
            ),
        )
        .unwrap();
        fs::write(
            root.path().join("evidence/copy.json"),
            json!({"rationale":role("test", "requirements.ready")}).to_string(),
        )
        .unwrap();
        fs::write(
            root.path().join("notes.txt"),
            role("test", "requirements.ready"),
        )
        .unwrap();
        let sources = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        assert!(
            sources
                .mandatory_inputs()
                .iter()
                .any(|input| input["file"] == "notes.txt")
        );
        assert!(
            !sources
                .mandatory_inputs()
                .iter()
                .any(|input| input["file"] == "evidence/notes.md"),
            "{:#?}",
            sources.mandatory_inputs()
        );
        for excluded in ["src/literal.rs", "evidence/copy.json"] {
            assert!(
                !sources
                    .mandatory_inputs()
                    .iter()
                    .any(|input| input["file"] == excluded)
            );
        }
        fs::write(
            root.path().join("habeas.toml"),
            "version = 1\n[evidence]\nallow = ['evidence/notes.md']\n",
        )
        .unwrap();
        let allowed = AssessmentSources::prepare(root.path(), "requirements.ready").unwrap();
        // Reference discovery has fixed exclusions under references.discovery.
        // Explicit allowances permit an anchor or requested read into evidence/,
        // as the anchor test checks; they do not discover references there.
        assert!(
            !allowed
                .mandatory_inputs()
                .iter()
                .any(|input| input["file"] == "evidence/notes.md"),
            "{:#?}",
            allowed.mandatory_inputs()
        );
        assert!(!allowed.mandatory_inputs().iter().any(|input| input["file"]
            == "evidence/copy.json"
            || input["file"] == "src/literal.rs"));
    }
}
