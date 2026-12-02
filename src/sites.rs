//! Distributed requirements and site reviews: the queries a requirement
//! declares, the sites they select, and an assessment of each site.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::evidence::{
    Declaration, InspectionProgress, SourceReference, array_field, check_keys, display_path,
    string_field, validate_input,
};
use crate::inputs::{InputSelector, OutlineCache};
use crate::judgment::Judgment;
use crate::structural::{DeclaredQuery, QueryKind};
use crate::{DefinitionKind, ReferenceKind};

/// The directory under `evidence/` holding site reviews.
pub(crate) const SITES_DIR: &str = "sites";

/// The inspection phase that validates site reviews.
// {impl}`requirements.authoring.progress`
const SITE_STAGE: &str = "site reviews";

// {cite}`habeas:util`
/// One query match at a site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SiteMatch {
    pub(crate) kind: QueryKind,
    pub(crate) query: String,
    pub(crate) line_start: usize,
    pub(crate) line_end: usize,
    /// Selector of the innermost outline node containing the match.
    pub(crate) item: String,
    pub(crate) text: String,
}

// {cite}`habeas:util`
/// One site of a distributed requirement: the innermost outline node
/// containing a match of one of its queries.
#[derive(Clone, Debug)]
pub(crate) struct SiteItem {
    pub(crate) requirement: String,
    /// Project-relative path.
    pub(crate) file: String,
    /// Outline selector; empty for the root node.
    pub(crate) item: String,
    /// Half-open source range, in one-based lines and byte columns.
    pub(crate) range: std::ops::Range<(usize, usize)>,
    /// The matches at the site, in query declaration and source order.
    pub(crate) matches: Vec<SiteMatch>,
}

impl SiteItem {
    // {cite}`habeas:util`
    /// The review's path relative to the project root.
    pub(crate) fn review_path(&self) -> String {
        review_path(&self.requirement, &self.file, &self.item)
    }

    // {cite}`habeas:util`
    /// The selector as displayed, `<root>` for the root node.
    pub(crate) fn selector_label(&self) -> &str {
        if self.item.is_empty() {
            "<root>"
        } else {
            &self.item
        }
    }

    // {impl}`requirements.references.site_review`
    /// The sorted names of the queries with a match at the site.
    pub(crate) fn queries(&self) -> Vec<String> {
        self.matches
            .iter()
            .map(|found| found.query.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// The matches as the model receives them: each query's kind and name
    /// and the selector of the innermost node containing the match, without
    /// line numbers, and, for a violation match, its redacted text.
    // {impl}`requirements.authoring.site_prompt`
    // {impl}`requirements.authoring.no_line_numbers`
    pub(crate) fn matches_value(&self) -> Value {
        Value::Array(
            self.matches
                .iter()
                .map(|found| {
                    let mut value = json!({
                        "kind": found.kind.label(),
                        "query": found.query,
                        "item": found.item,
                    });
                    if found.kind == QueryKind::Violations {
                        value["text"] =
                            Value::String(crate::redaction::redact_text(&found.text).into_owned());
                    }
                    value
                })
                .collect(),
        )
    }

    // {impl}`requirements.references.site_review`
    /// Whether a reference lies inside the site's node.
    pub(crate) fn contains(&self, root: &Path, reference: &SourceReference) -> bool {
        display_path(root, &reference.file) == self.file
            && self.range.contains(&(reference.line, reference.column))
    }

    // {impl}`requirements.references.site_review`
    /// The `{fixme}` references naming the requirement inside the site,
    /// which acknowledge gaps at this site only.
    pub(crate) fn fixmes<'a>(
        &self,
        root: &Path,
        references: &'a [SourceReference],
    ) -> Vec<&'a SourceReference> {
        references
            .iter()
            .filter(|reference| {
                reference.kind == ReferenceKind::Fixme
                    && reference.name == self.requirement
                    && reference.is_fixme_edge()
                    && reference.closed
                    && self.contains(root, reference)
            })
            .collect()
    }
}

/// The sites of each distributed requirement, by full name.
pub(crate) type Sites = BTreeMap<String, Vec<SiteItem>>;

/// Whether a reference is a `{fixme}` naming a distributed requirement from
/// inside one of its sites, so it belongs to that site's review alone.
// {cite}`habeas:util`
pub(crate) fn in_own_site(root: &Path, sites: &Sites, reference: &SourceReference) -> bool {
    reference.kind == ReferenceKind::Fixme
        && sites
            .get(&reference.name)
            .is_some_and(|sites| sites.iter().any(|site| site.contains(root, reference)))
}

// {impl}`requirements.references.site_review`
/// `evidence/sites/<full-name>/<file>/<selector>.json`, with the selector
/// encoded as for citation reviews.
pub(crate) fn review_path(requirement: &str, file: &str, item: &str) -> String {
    format!(
        "evidence/{SITES_DIR}/{requirement}/{file}/{}.json",
        crate::citations::encoded_selector(item)
    )
}

// {cite}`habeas:util`
/// `sites:<full-name>/<file>#<selector>`.
pub(crate) fn subject_label(requirement: &str, file: &str, item: &str) -> String {
    format!("sites:{requirement}/{file}#{item}")
}

// {cite}`habeas:util`
/// Whether a path lies in the site review directory.
pub(crate) fn is_review_path(evidence_root: &Path, path: &Path) -> bool {
    path.strip_prefix(evidence_root)
        .ok()
        .and_then(|relative| relative.components().next())
        .is_some_and(|first| first.as_os_str() == SITES_DIR)
}

/// The sites of one distributed requirement's well-formed queries, without
/// validating the queries; a requirement without queries has none.
// {impl}`requirements.references.distributed`
pub(crate) fn requirement_sites(
    root: &Path,
    name: &str,
    declaration: &Declaration,
    files: &[PathBuf],
    outlines: &OutlineCache,
) -> Result<Vec<SiteItem>, String> {
    let (queries, _) = crate::structural::parse_queries(declaration);
    let mut matches = Vec::new();
    for query in &queries {
        let found = crate::structural::query_matches(root, files, outlines, &queries, &query.name)
            .map_err(|error| format!("{name}: query {}: {error}", query.name))?;
        matches.push((query, found));
    }
    Ok(collect_sites(name, matches))
}

/// Groups query matches by site, in path and selector order.
fn collect_sites(
    name: &str,
    matches: Vec<(&DeclaredQuery, Vec<crate::structural::QueryMatch>)>,
) -> Vec<SiteItem> {
    let mut sites = BTreeMap::<(String, String), SiteItem>::new();
    for (query, found) in matches {
        for found in found {
            let site = sites
                .entry((found.site.file.clone(), found.site.item.clone()))
                .or_insert_with(|| SiteItem {
                    requirement: name.to_owned(),
                    file: found.site.file,
                    item: found.site.item,
                    range: found.site_range,
                    matches: Vec::new(),
                });
            site.matches.push(SiteMatch {
                kind: query.kind,
                query: query.name.clone(),
                line_start: found.line_start,
                line_end: found.line_end,
                item: found.item,
                text: found.text,
            });
        }
    }
    sites.into_values().collect()
}

/// Validates every requirement's query directives and finds each
/// distributed requirement's sites. A query that is malformed, or whose
/// `within` query is, finds no sites.
// {impl}`requirements.ci.errors`
pub(crate) fn discover(
    root: &Path,
    definitions: &BTreeMap<String, Declaration>,
    files: &[PathBuf],
    outlines: &OutlineCache,
    errors: &mut Vec<String>,
    incomplete: &mut Vec<String>,
) -> Sites {
    let mut sites = Sites::new();
    for (name, declaration) in definitions {
        if declaration.kind != DefinitionKind::Requirement
            || !crate::structural::has_query_directive(declaration)
        {
            continue;
        }
        let (queries, problems) = crate::structural::parse_queries(declaration);
        errors.extend(problems);
        let runnable = validate_queries(&outlines.validation, name, declaration, &queries, errors);
        // Evaluate dependencies first, even when a violation is declared
        // before its site query. Report results in declaration order below.
        let mut site_results = BTreeMap::new();
        let mut failed_sites = BTreeSet::new();
        for query in &runnable {
            if query.kind == QueryKind::Sites {
                let result =
                    crate::structural::query_matches(root, files, outlines, &queries, &query.name);
                if result.is_err() {
                    failed_sites.insert(query.name.as_str());
                }
                site_results.insert(query.name.as_str(), result);
            }
        }
        let mut matches = Vec::new();
        for query in runnable {
            if query
                .body
                .within
                .as_deref()
                .is_some_and(|within| failed_sites.contains(within))
            {
                continue;
            }
            let location = format!("{}:{}", declaration.file, query.line);
            let result = site_results.remove(query.name.as_str()).unwrap_or_else(|| {
                crate::structural::query_matches(root, files, outlines, &queries, &query.name)
            });
            match result {
                Ok(found) => {
                    if query.kind == QueryKind::Sites && found.is_empty() {
                        errors.push(format!(
                            "{location}: site query {} of {name} matches nothing in the project",
                            query.name
                        ));
                    }
                    matches.push((query, found));
                }
                // A query that cannot run leaves its sites unknown: the
                // scan is incomplete, so authoring must not treat the
                // missing sites' reviews as orphans.
                // {impl}`requirements.authoring.batch`
                Err(error) => {
                    let error = format!(
                        "{location}: query {} of {name} cannot run: {error}",
                        query.name
                    );
                    incomplete.push(error.clone());
                    errors.push(error);
                }
            }
        }
        sites.insert(name.clone(), collect_sites(name, matches));
    }
    sites
}

/// Reports the problems of a requirement's well-formed queries and returns
/// the names of those that can run: each name must be a unique identifier
/// segment, a violation query needs a site query to lie `within`, each rule
/// must compile, and each `match` snippet must contain a match and each
/// `no_match` snippet none.
// {impl}`requirements.ci.errors`
fn validate_queries<'a>(
    cache: &crate::inputs::SourceCache,
    name: &str,
    declaration: &Declaration,
    queries: &'a [DeclaredQuery],
    errors: &mut Vec<String>,
) -> Vec<&'a DeclaredQuery> {
    let mut valid = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut runnable = Vec::new();
    let mut examples = Vec::new();
    let has_sites = queries.iter().any(|query| query.kind == QueryKind::Sites);
    for query in queries {
        let location = format!("{}:{}", declaration.file, query.line);
        let mut problems = Vec::new();
        if !crate::valid_name(&query.name) || query.name.contains('.') {
            problems.push(format!(
                "query name {:?} must be a single identifier segment of ASCII letters, digits, underscores, or hyphens",
                query.name
            ));
        }
        if !seen.insert(query.name.clone()) {
            problems.push(format!(
                "query name {} is declared more than once in {name}",
                query.name
            ));
        }
        if query.kind == QueryKind::Violations && !has_sites {
            problems.push(format!(
                "{name} has a violation query, so it must also have a site query"
            ));
        }
        // With no site queries, the diagnostic above already explains why
        // a supplied target cannot resolve. Missing `within` is independent.
        let within = crate::structural::within_query(queries, query);
        if let Err(error) = &within
            && !(query.kind == QueryKind::Violations && !has_sites && query.body.within.is_some())
        {
            problems.push(error.clone());
        }
        let rule = crate::structural::compile(&query.body.language, &query.body.rule_core());
        match (rule, within) {
            (Err(error), _) => problems.push(error.to_string()),
            (Ok(rule), Ok(target)) => {
                // A target's compilation error is reported at its declaration.
                let site_rule = target
                    .map(|target| {
                        crate::structural::compile(&target.body.language, &target.body.rule_core())
                    })
                    .transpose();
                if let Ok(site_rule) = site_rule {
                    examples.push((query, rule, site_rule));
                }
            }
            (Ok(_), Err(_)) => {}
        }
        for (field, snippets) in [
            ("match", &query.body.matches),
            ("no_match", &query.body.no_match),
        ] {
            if snippets.is_empty() {
                problems.push(format!("{field} must be a nonempty list of snippets"));
            }
        }
        for problem in &problems {
            errors.push(format!(
                "{location}: query {} of {name}: {problem}",
                query.name
            ));
        }
        if problems.is_empty() {
            valid.insert(query.name.clone());
            runnable.push(query);
        }
    }
    // A violation query runs only when the site query it lies within does.
    runnable.retain(|query| {
        query
            .body
            .within
            .as_ref()
            .is_none_or(|within| valid.contains(within))
    });
    for (query, rule, site_rule) in examples {
        let location = format!("{}:{}", declaration.file, query.line);
        for (field, snippets, expect_match) in [
            ("match", &query.body.matches, true),
            ("no_match", &query.body.no_match, false),
        ] {
            for (index, snippet) in snippets.iter().enumerate() {
                let problem = match crate::structural::snippet_matches(
                    cache,
                    &query.body.language,
                    &rule,
                    site_rule.as_ref(),
                    snippet,
                ) {
                    Err(error) => Some(error),
                    Ok(0) if expect_match => Some("contains no match of the query".to_owned()),
                    Ok(count) if !expect_match && count > 0 => {
                        Some(format!("contains {count} matches of the query"))
                    }
                    Ok(_) => None,
                };
                if let Some(problem) = problem {
                    errors.push(format!(
                        "{location}: query {} of {name}: {field}[{index}] snippet {problem}",
                        query.name
                    ));
                }
            }
        }
    }
    runnable
}

/// Reports query directives outside a `{req}` body in one chapter. Text in
/// code blocks stays literal.
// {impl}`requirements.ci.errors`
pub(crate) fn validate_query_placement(
    label: &str,
    content: &str,
    blocks: &[crate::DefinitionBlock],
    errors: &mut Vec<String>,
) {
    let code = crate::code_block_ranges(content);
    let mut offset = 0;
    for (index, line) in content.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += line.len();
        let text = line.trim_end_matches(['\n', '\r']);
        let Some((_, kind, name)) = crate::structural::query_fence(text.trim_start_matches(' '))
        else {
            continue;
        };
        if code.iter().any(|range| range.contains(&start)) {
            continue;
        }
        let inside = blocks.iter().any(|block| {
            block.kind == DefinitionKind::Requirement
                && block.body_start <= start
                && start < block.body_end
        });
        if !inside {
            errors.push(format!(
                "{label}:{}: {{{}}} query {name} must appear inside a {{req}} body",
                index + 1,
                kind.label()
            ));
        }
    }
}

// {impl}`requirements.references.site_review`
/// The declarations a requirement cites, which every site review receives.
pub(crate) fn cited_declarations(
    declaration: &Declaration,
    definitions: &BTreeMap<String, Declaration>,
) -> Vec<String> {
    let mut cited = Vec::new();
    for (kind, name) in crate::text_references(&declaration.text, true) {
        if kind == ReferenceKind::Cite
            && definitions
                .get(&name)
                .is_some_and(|definition| definition.kind != DefinitionKind::Term)
            && !cited.contains(&name)
        {
            cited.push(name);
        }
    }
    cited
}

// {cite}`habeas:util`
/// One acknowledgment inside a site as recorded: the outline node it
/// belongs to and its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SiteFixme {
    pub(crate) item: String,
    pub(crate) commentary: String,
}

impl SiteFixme {
    // {cite}`habeas:util`
    pub(crate) fn to_value(&self) -> Value {
        json!({"item": self.item, "commentary": self.commentary})
    }

    // {impl}`requirements.references.site_review`
    /// The comparison key: the node and the body's words, so reflowing the
    /// body does not make the review stale.
    fn key(&self) -> (String, Vec<String>) {
        (
            self.item.clone(),
            self.commentary
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        )
    }
}

// {impl}`requirements.references.site_review`
/// The `{fixme}` references naming the requirement inside a site, in source
/// order, as recorded in its review.
pub(crate) fn site_fixmes(
    root: &Path,
    site: &SiteItem,
    references: &[SourceReference],
    outlines: &OutlineCache,
) -> Vec<SiteFixme> {
    let parsed = outlines.parse(root, &site.file);
    site.fixmes(root, references)
        .into_iter()
        .map(|reference| SiteFixme {
            item: parsed
                .as_ref()
                .as_ref()
                .ok()
                .filter(|parsed| parsed.outline.language != "plain-text")
                .map(|parsed| {
                    parsed.outline.nodes[parsed.reference_owner(reference.line, reference.column)]
                        .selector
                        .clone()
                })
                .unwrap_or_default(),
            commentary: reference.commentary.clone().unwrap_or_default(),
        })
        .collect()
}

// {impl}`requirements.references.site_review`
/// Whether two lists of site `{fixme}` references are the same, by node and
/// body words.
fn same_fixmes(recorded: &[SiteFixme], current: &[SiteFixme]) -> bool {
    let key = |fixmes: &[SiteFixme]| {
        let mut keys = fixmes.iter().map(SiteFixme::key).collect::<Vec<_>>();
        keys.sort();
        keys
    };
    key(recorded) == key(current)
}

/// Validates site reviews: each current site needs a current, accepted
/// review, and every review file must name a current site. `files` are the
/// review files already listed with the rest of `evidence/`.
// {impl}`requirements.ci.outcomes`
// {impl}`requirements.ci.errors`
#[allow(clippy::too_many_arguments)]
// {impl}`requirements.references.site_review`
pub(crate) fn validate(
    domain: &crate::sdk::HabeasDomain,
    references: &[SourceReference],
    sites: &Sites,
    files: &[PathBuf],
    errors: &mut Vec<String>,
    progress: &mut impl FnMut(InspectionProgress),
) {
    let root = domain.root.as_ref();
    let total = sites.values().map(Vec::len).sum::<usize>() + files.len();
    let mut completed = 0;
    let mut advance = |progress: &mut dyn FnMut(InspectionProgress)| {
        progress(InspectionProgress {
            stage: SITE_STAGE,
            completed,
            total: Some(total),
        });
        completed += 1;
    };
    advance(progress);
    let mut expected = BTreeSet::new();
    for site in sites.values().flatten() {
        let path = site.review_path();
        expected.insert(root.join(&path));
        if root.join(&path).exists() {
            validate_review(domain, &path, site, references, errors);
        } else {
            errors.push(format!(
                "{path}: missing site review of {} for {} {} at {}:{}",
                site.requirement,
                site.file,
                site.selector_label(),
                site.file,
                site.range.start.0
            ));
        }
        advance(progress);
    }
    for file in files {
        if !expected.contains(file) {
            errors.push(format!(
                "{}: orphaned site review: its file and selector name no site of a distributed requirement",
                display_path(root, file)
            ));
        }
        advance(progress);
    }
}

/// Validates one review file against its current site.
// {impl}`requirements.ci.errors`
// {impl}`requirements.references.site_review`
fn validate_review(
    domain: &crate::sdk::HabeasDomain,
    label: &str,
    site: &SiteItem,
    references: &[SourceReference],
    errors: &mut Vec<String>,
) {
    let root = domain.root.as_ref();
    let definitions = domain.definitions.as_ref();
    let outlines = &domain.outlines;
    let content = match fs::read_to_string(root.join(label)) {
        Ok(content) => content,
        Err(error) => {
            errors.push(format!("{label}: cannot read site review: {error}"));
            return;
        }
    };
    let value: Value = match serde_json::from_str(&content) {
        Ok(value) => value,
        Err(error) => {
            errors.push(format!("{label}: invalid JSON: {error}"));
            return;
        }
    };
    let subject =
        crate::sdk::HabeasNode::review_subject(&crate::authoring::AuthoringSubject::Site {
            requirement: site.requirement.clone(),
            file: site.file.clone(),
            item: site.item.clone(),
        });
    crate::evidence_format::check_native(&value, &subject, &domain, &label, errors);
    let value = match crate::evidence_format::application_fields(&value) {
        Ok(value) => value,
        Err(error) => {
            errors.push(format!("{label}: invalid evidence format: {error}"));
            return;
        }
    };
    let Some(object) = value.as_object() else {
        errors.push(format!("{label}: expected a JSON object"));
        return;
    };
    check_keys(
        object,
        &[
            "requirement",
            "file",
            "item",
            "queries",
            "applies",
            "fixmes",
            "determination",
            "rationale",
            "inputs",
        ],
        label,
        errors,
    );
    for (field, expected) in [
        ("requirement", &site.requirement),
        ("file", &site.file),
        ("item", &site.item),
    ] {
        if let Some(recorded) = string_field(object, field, label, errors)
            && recorded != expected
        {
            errors.push(format!("{label}: {field} must be {expected:?}"));
        }
    }
    if let Some(recorded) = array_field(object, "queries", label, errors) {
        let queries = site.queries();
        let current = queries.iter().map(|query| json!(query)).collect::<Vec<_>>();
        if *recorded != current {
            errors.push(format!(
                "{label}: queries changed for {} {}: recorded {}, now {}",
                site.file,
                site.selector_label(),
                Value::Array(recorded.clone()),
                Value::Array(current)
            ));
        }
    }
    if let Some(recorded) = array_field(object, "fixmes", label, errors) {
        let current = site_fixmes(root, site, references, outlines);
        let parsed = recorded
            .iter()
            .map(|fixme| {
                Some(SiteFixme {
                    item: fixme.get("item")?.as_str()?.to_owned(),
                    commentary: fixme.get("commentary")?.as_str()?.to_owned(),
                })
            })
            .collect::<Option<Vec<_>>>();
        match parsed {
            None => errors.push(format!(
                "{label}: fixmes must be an array of objects with string item and commentary"
            )),
            Some(parsed) if !same_fixmes(&parsed, &current) => errors.push(format!(
                "{label}: {{fixme}} references to {} inside {} {} changed: recorded {}, now {}",
                site.requirement,
                site.file,
                site.selector_label(),
                Value::Array(parsed.iter().map(SiteFixme::to_value).collect()),
                Value::Array(current.iter().map(SiteFixme::to_value).collect())
            )),
            Some(_) => {}
        }
    }
    let applies = match object.get("applies") {
        Some(Value::Bool(applies)) => Some(*applies),
        Some(_) => {
            errors.push(format!("{label}: applies must be a Boolean"));
            None
        }
        None => {
            errors.push(format!("{label}: missing field \"applies\""));
            None
        }
    };
    let determination = match object.get("determination") {
        Some(value) => match Judgment::from_value(value) {
            Ok(judgment) => Some(judgment),
            Err(error) => {
                errors.push(format!("{label}: determination: {error}"));
                None
            }
        },
        None => {
            errors.push(format!("{label}: missing field \"determination\""));
            None
        }
    };
    let rationale = string_field(object, "rationale", label, errors);
    if rationale.is_some_and(|text| text.trim().is_empty()) {
        errors.push(format!("{label}: rationale must not be empty"));
    }
    if applies == Some(false)
        && determination
            .as_ref()
            .is_some_and(|judgment| *judgment != Judgment::True)
    {
        errors.push(format!(
            "{label}: applies is false, so the determination must be true"
        ));
    }
    match &determination {
        Some(Judgment::False) => errors.push(format!(
            "{label}: determination is false{}",
            rationale
                .filter(|text| !text.trim().is_empty())
                .map_or(String::new(), |text| format!(": {}", text.trim()))
        )),
        Some(Judgment::Fixme(entries)) => crate::evidence::validate_fixme_entries(
            root,
            label,
            &site.requirement,
            entries,
            &site.fixmes(root, references),
            errors,
        ),
        _ => {}
    }
    let Some(inputs) = array_field(object, "inputs", label, errors) else {
        return;
    };
    let mut selects_site = false;
    let mut declared = BTreeSet::new();
    for (index, input) in inputs.iter().enumerate() {
        validate_input(
            root,
            definitions,
            outlines,
            input,
            &format!("{label}: inputs[{index}]"),
            errors,
        );
        match InputSelector::from_input(input) {
            Some(InputSelector::Outline { file, item }) => {
                selects_site |= file == site.file && item == site.item;
            }
            Some(InputSelector::Requirements { .. }) => declared.extend(
                input
                    .get("matches")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            ),
            _ => {}
        }
    }
    if !selects_site {
        errors.push(format!(
            "{label}: inputs must select the site {} {}",
            site.file,
            site.selector_label()
        ));
    }
    let mut needed = vec![site.requirement.clone()];
    if let Some(declaration) = definitions.get(&site.requirement) {
        needed.extend(cited_declarations(declaration, definitions));
    }
    for name in needed {
        if !declared.contains(&name) {
            errors.push(format!(
                "{label}: inputs must include the declaration of {name}"
            ));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A requirement with a site query selecting `check_` functions and a
    /// violation query for panics within them.
    pub(crate) const RULE: &str = r#":::::{req} rule
Each checker MUST report problems instead of panicking.

::::{sites} checkers
```yaml
language: rust
paths: [src]
rule:
  kind: function_item
  has: { field: name, regex: "^check_" }
match:
  - "fn check_one() {}"
no_match:
  - "fn other() {}"
```
::::

::::{violations} panics
```yaml
language: rust
within: checkers
rule: { kind: macro_invocation, regex: "^panic" }
match:
  - "fn check_one() { panic!(); }"
no_match:
  - "fn other() { panic!(); }"
```
::::
:::::
"#;

    /// Sources with three checker sites, one panicking directly and one
    /// through a nested function, and a panic outside every site.
    pub(crate) const SOURCE: &str = "fn check_one() { panic!(\"x\"); }\nfn check_two() {}\nfn other() { panic!(\"y\"); }\nmod inner {\n    fn check_three() {\n        fn nested() { panic!(\"z\"); }\n    }\n}\n";

    /// A project outside Git whose book declares `chapter` and whose
    /// `src/lib.rs` is `source`.
    // {cite}`habeas:util`
    pub(crate) fn project(chapter: &str, source: &str) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("md")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("evidence")).unwrap();
        fs::write(root.join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
        fs::write(root.join("md/requirements.md"), chapter).unwrap();
        fs::write(root.join("src/lib.rs"), source).unwrap();
        temp
    }

    /// Validation errors and the sites of every distributed requirement.
    // {cite}`habeas:util`
    pub(crate) fn inspect(root: &Path) -> (Vec<String>, Sites) {
        let inspection = crate::evidence::inspect_repository(root).unwrap();
        (inspection.report.errors, inspection.sites)
    }

    // {test}`requirements.authoring.redaction`
    // {test}`requirements.authoring.site_prompt`
    #[test]
    // {test}`requirements.authoring.site_prompt`
    fn violation_text_reaches_the_model_redacted() {
        let token = ["ghp_", "abcdefghijklmnopqrstuvwxyz0123456789"].concat();
        let found = |kind, text: &str| SiteMatch {
            kind,
            query: "q".to_owned(),
            line_start: 1,
            line_end: 1,
            item: "fn[check]".to_owned(),
            text: text.to_owned(),
        };
        let site = SiteItem {
            requirement: "requirements.rule".to_owned(),
            file: "src/lib.rs".to_owned(),
            item: "fn[check]".to_owned(),
            range: (1, 1)..(2, 1),
            matches: vec![
                found(QueryKind::Sites, "fn check() {}"),
                found(QueryKind::Violations, &format!("connect(\"{token}\")")),
            ],
        };
        let value = site.matches_value();
        assert_eq!(
            value[0],
            json!({"kind": "sites", "query": "q", "item": "fn[check]"})
        );
        assert_eq!(value[1]["kind"], "violations");
        assert_eq!(site.selector_label(), "fn[check]");
        let root_site = SiteItem {
            item: String::new(),
            ..site.clone()
        };
        assert_eq!(root_site.selector_label(), "<root>");
        assert_eq!(value[1]["text"], "connect(\"[REDACTED:GitHub Token]\")");
        assert!(!value.to_string().contains(&token), "{value}");
    }

    // {test}`requirements.authoring.batch`
    #[cfg(unix)]
    #[test]
    fn a_query_that_cannot_run_is_a_discovery_error() {
        use std::os::unix::fs::PermissionsExt;
        let temp = project(RULE, SOURCE);
        let root = temp.path();
        let unreadable = root.join("src/other.rs");
        fs::write(&unreadable, "fn check_four() {}\n").unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&unreadable).is_ok() {
            // Running as root: permissions do not stop reads.
            return;
        }
        let inspection = crate::evidence::inspect_repository(root).unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
        // The incomplete scan aborts authoring, so no site review is taken
        // for an orphan and deleted.
        assert!(
            inspection
                .discovery_errors
                .iter()
                .any(|error| error.contains("cannot run") && error.contains("other.rs")),
            "{:#?}",
            inspection.discovery_errors
        );
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn declared_queries_share_discovery_exclusions_and_filter_source_language() {
        let chapter = r#"::::{req} rule
Rust sentinel uses are sites.
:::{sites} sentinels
```yaml
language: rust
rule: {kind: identifier, regex: "^sentinel$"}
match: ["fn check() { let sentinel = 1; }"]
no_match: ["fn check() { let other = 1; }"]
```
:::
::::
"#;
        let source = "fn check() { let sentinel = 1; }\n";
        for with_git in [false, true] {
            let temp = project(chapter, source);
            let root = temp.path();
            let git = |args: &[&str]| {
                let result = std::process::Command::new("git")
                    .current_dir(root)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
            };
            if with_git {
                git(&["init", "-q"]);
            }
            fs::write(root.join("src/other.py"), "sentinel = 1\n").unwrap();
            for file in [
                "src/untracked.rs",
                "src/ignored.rs",
                "src/blocked/deep.rs",
                "src/nested/ignored.rs",
                "src/nested/local.rs",
                "src/nested/visible.rs",
                "src/restricted.rs",
                "src/restricted/deep.rs",
                "target/excluded.rs",
                "book/excluded.rs",
                "evidence/excluded.rs",
                ".git/excluded.rs",
                "crates/a/target/excluded.rs",
                "crates/a/.git/excluded.rs",
                "docs/book/visible.rs",
                "docs/evidence/visible.rs",
            ] {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, source).unwrap();
            }
            fs::write(root.join(".gitignore"), "ignored.rs\nsrc/blocked/\n").unwrap();
            fs::write(
                root.join("src/nested/.gitignore"),
                "!ignored.rs\nlocal.rs\n",
            )
            .unwrap();
            fs::write(root.join("habeas.toml"), "version = 1\n[evidence]\nallow = ['src/restricted.rs']\ndisallow = ['src/restricted.rs', 'src/restricted']\n").unwrap();
            if with_git {
                git(&[
                    "add",
                    "--",
                    "book.toml",
                    "md/requirements.md",
                    "src/lib.rs",
                    "src/other.py",
                ]);
                git(&[
                    "add",
                    "-f",
                    "--",
                    "target/excluded.rs",
                    "book/excluded.rs",
                    "evidence/excluded.rs",
                    "crates/a/target/excluded.rs",
                ]);
            }
            let (errors, sites) = inspect(root);
            assert!(
                !errors.iter().any(|error| error.contains("query")),
                "{errors:?}"
            );
            let found = &sites["requirements.rule"];
            let files: Vec<_> = found.iter().map(|site| site.file.as_str()).collect();
            assert_eq!(
                files,
                [
                    "docs/book/visible.rs",
                    "docs/evidence/visible.rs",
                    "src/lib.rs",
                    "src/nested/ignored.rs",
                    "src/nested/visible.rs",
                    "src/untracked.rs"
                ],
                "with_git={with_git}"
            );
            for site in found {
                assert_eq!(site.item, "fn[check]");
                assert_eq!(site.queries(), ["sentinels"]);
            }
        }
    }

    // {test}`requirements.references.distributed`
    #[test]
    // {test}`requirements.authoring.no_line_numbers`
    // {test}`requirements.authoring.site_prompt`
    fn sites_are_the_innermost_nodes_of_site_matches_and_violations_within_them() {
        let temp = project(RULE, SOURCE);
        let (errors, sites) = inspect(temp.path());
        let sites = &sites["requirements.rule"];
        let found = sites
            .iter()
            .map(|site| (site.item.as_str(), site.queries()))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                (
                    "fn[check_one]",
                    vec!["checkers".to_owned(), "panics".to_owned()]
                ),
                ("fn[check_two]", vec!["checkers".to_owned()]),
                (
                    "mod[inner]/fn[check_three]",
                    vec!["checkers".to_owned(), "panics".to_owned()]
                ),
            ]
        );
        let nested = &sites[2];
        assert_eq!(nested.range, (5, 5)..(7, 6));
        let violation = nested
            .matches
            .iter()
            .find(|found| found.kind == QueryKind::Violations)
            .unwrap();
        assert_eq!(violation.text, "panic!(\"z\")");
        assert_eq!(violation.line_start, 6);
        assert_eq!(
            nested.matches_value()[1],
            json!({"kind": "violations", "query": "panics", "item": "mod[inner]/fn[check_three]/fn[nested]", "text": "panic!(\"z\")"})
        );
        // No query problems; each site lacks its own review.
        assert!(
            !errors.iter().any(|error| error.contains("query")),
            "{errors:?}"
        );
        for item in [
            "fn[check_one]",
            "fn[check_two]",
            "mod[inner]/fn[check_three]",
        ] {
            let path = review_path("requirements.rule", "src/lib.rs", item);
            assert!(
                errors
                    .iter()
                    .any(|error| error.starts_with(&format!("{path}: missing site review"))),
                "{item}: {errors:?}"
            );
        }
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn query_paths_include_named_files_and_directory_descendants_and_apply_exclude() {
        let rule = RULE.replace(
            "paths: [src]",
            "paths: [src, single.rs]\nexclude: [src/skipped.rs, src/blocked]",
        );
        let temp = project(&rule, "fn check_lib() {}");
        for file in [
            "src/nested/child.rs",
            "src/skipped.rs",
            "src/blocked/a.rs",
            "src/blocked/nested/b.rs",
            "single.rs",
            "outside.rs",
        ] {
            let path = temp.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "fn check_file() {}").unwrap();
        }
        let (_, sites) = inspect(temp.path());
        let mut files: Vec<_> = sites["requirements.rule"]
            .iter()
            .map(|s| s.file.as_str())
            .collect();
        files.sort();
        assert_eq!(files, ["single.rs", "src/lib.rs", "src/nested/child.rs"]);
        fs::write(
            temp.path().join("md/requirements.md"),
            rule.replace("paths: [src, single.rs]\n", ""),
        )
        .unwrap();
        let (_, sites) = inspect(temp.path());
        let mut files: Vec<_> = sites["requirements.rule"]
            .iter()
            .map(|site| site.file.as_str())
            .collect();
        files.sort();
        assert_eq!(
            files,
            [
                "outside.rs",
                "single.rs",
                "src/lib.rs",
                "src/nested/child.rs"
            ]
        );
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn query_directives_in_markdown_code_blocks_are_literal() {
        let literal = "\n````markdown\n:::{sites} fake\nnot yaml\n:::\n:::{violations} fake\n```yaml\ninvalid: [\n```\n:::\n````\n";
        for chapter in [
            format!(":::::{{req}} rule\nLiteral examples.\n{literal}:::::\n"),
            RULE.replacen("Each checker", &format!("{literal}Each checker"), 1),
        ] {
            let has_real_queries = chapter.contains("checkers");
            let temp = project(&chapter, SOURCE);
            let (errors, sites) = inspect(temp.path());
            assert!(
                !errors.iter().any(|error| error.contains("query")),
                "{errors:?}"
            );
            if has_real_queries {
                assert_eq!(sites["requirements.rule"].len(), 3);
            } else {
                assert!(!sites.contains_key("requirements.rule"), "{sites:?}");
            }
        }
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn violations_belong_to_the_innermost_containing_site() {
        let source = "fn check_outer() {\n    fn check_inner() { panic!(\"inner\"); }\n}\n";
        let temp = project(RULE, source);
        let (errors, sites) = inspect(temp.path());
        assert!(
            !errors.iter().any(|error| error.contains("query")),
            "{errors:?}"
        );
        let sites = &sites["requirements.rule"];
        assert_eq!(sites.len(), 2, "{sites:?}");
        let outer = sites
            .iter()
            .find(|site| site.item == "fn[check_outer]")
            .unwrap();
        assert!(
            outer
                .matches
                .iter()
                .all(|found| found.kind == QueryKind::Sites),
            "{outer:?}"
        );
        let inner = sites
            .iter()
            .find(|site| site.item == "fn[check_outer]/fn[check_inner]")
            .unwrap();
        let violations = inner
            .matches
            .iter()
            .filter(|found| found.kind == QueryKind::Violations)
            .collect::<Vec<_>>();
        assert_eq!(violations.len(), 1, "{inner:?}");
        assert_eq!(violations[0].query, "panics");
        assert_eq!(violations[0].item, "fn[check_outer]/fn[check_inner]");
        assert_eq!(violations[0].text, "panic!(\"inner\")");
    }

    // {test}`requirements.references.site_review`
    #[test]
    // {test}`requirements.references.distributed`
    fn site_query_names_are_sorted_and_nested_review_paths_are_encoded() {
        let duplicate = "\n::::{sites} a_checkers\n```yaml\nlanguage: rust\npaths: [src]\nrule:\n  kind: function_item\n  has: { field: name, regex: \"^check_\" }\nmatch: [\"fn check_one() {}\"]\nno_match: [\"fn other() {}\"]\n```\n::::\n:::::\n";
        let chapter = RULE
            .replace("checkers", "z_checkers")
            .replace(":::::\n", duplicate);
        let temp = project(&chapter, SOURCE);
        let (_, sites) = inspect(temp.path());
        let site = &sites["requirements.rule"][2];
        assert_eq!(site.queries(), ["a_checkers", "panics", "z_checkers"]);
        assert_eq!(
            site.review_path(),
            "evidence/sites/requirements.rule/src/lib.rs/mod[inner]%2Ffn[check_three].json"
        );
        assert_eq!(
            review_path("rules.ready", "src/lib.rs", "fn[check%25]"),
            "evidence/sites/rules.ready/src/lib.rs/fn[check%2525].json",
        );
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn declared_queries_apply_their_utils_and_constraints() {
        // Without `utils` the rule cannot compile, and without `constraints`
        // it would also select `other` and fail its `no_match` snippet.
        let chapter = r#":::::{req} rule
Each checker MUST report problems instead of panicking.

::::{sites} checkers
```yaml
language: rust
rule:
  all:
    - pattern: "fn $NAME() { $$$BODY }"
    - matches: function
utils:
  function: { kind: function_item }
constraints:
  NAME: { regex: "^check_" }
match:
  - "fn check_one() {}"
no_match:
  - "fn other() {}"
  - "struct check_one;"
```
::::
:::::
"#;
        let temp = project(chapter, SOURCE);
        let (errors, sites) = inspect(temp.path());
        assert!(
            !errors
                .iter()
                .any(|error| error.contains("query") || error.contains("snippet")),
            "{errors:#?}"
        );
        let found = sites["requirements.rule"]
            .iter()
            .map(|site| site.item.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                "fn[check_one]",
                "fn[check_two]",
                "mod[inner]/fn[check_three]"
            ]
        );
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn malformed_queries_are_reported_each_on_its_own() {
        let chapter = r#":::::{req} rule
Text.

::::{sites} bad.name
```yaml
language: rust
rule: { kind: function_item }
match: ["fn a() {}"]
no_match: ["fn a() {}"]
```
::::

::::{sites} nothing
```yaml
language: rust
rule: { kind: function_item, regex: "^fn never_defined" }
match: ["struct S;"]
no_match: ["fn"]
```
::::

::::{sites} uncompiled
```yaml
language: rust
rule: { kind: no_such_kind }
match: ["fn a() {}"]
no_match: ["fn b() {}"]
```
::::

::::{violations} loose
```yaml
language: rust
rule: { kind: function_item }
match: ["fn a() {}"]
no_match: ["fn b() {}"]
```
::::

::::{violations} astray
```yaml
language: rust
within: missing
rule: { kind: function_item }
match: ["fn a() {}"]
no_match: []
```
::::

::::{sites} keyed
```yaml
language: rust
within: nothing
rule: { kind: function_item }
match: ["fn a() {}"]
no_match: ["struct S;"]
```
::::

::::{sites} extra
```yaml
language: rust
rule: { kind: function_item }
fix: ""
match: ["fn a() {}"]
no_match: ["struct S;"]
```
::::

::::{sites} twice
```yaml
language: rust
rule: { kind: struct_item }
match: ["struct S;"]
no_match: ["fn a() {}"]
```
::::

::::{sites} twice
```yaml
language: rust
rule: { kind: struct_item }
match: ["struct S;"]
no_match: ["fn a() {}"]
```
::::

::::{sites} prose
Not a code block.
::::
:::::

::::{sites} outside
```yaml
language: rust
rule: { kind: function_item }
match: ["fn a() {}"]
no_match: ["struct S;"]
```
::::

```text
::::{sites} literal
```
"#;
        let temp = project(chapter, "fn run() {}\n");
        let (errors, sites) = inspect(temp.path());
        let errors = errors
            .into_iter()
            .filter(|error| error.starts_with("md/"))
            .collect::<Vec<_>>();
        let expect = |line: usize, text: &str| {
            assert!(
                errors.iter().any(|error| {
                    error.starts_with(&format!("md/requirements.md:{line}:"))
                        && error.contains(text)
                }),
                "{line}: {text}: {errors:#?}"
            );
        };
        expect(4, "single identifier segment");
        expect(4, "no_match[0] snippet contains 1 matches");
        // The first matching snippet has no match, the no_match snippet does
        // not parse, and nothing in the project matches.
        expect(13, "match[0] snippet contains no match");
        expect(13, "no_match[0] snippet does not parse as rust");
        expect(
            13,
            "site query nothing of requirements.rule matches nothing in the project",
        );
        expect(22, "invalid ast-grep rule");
        expect(31, "violation query loose must have within");
        expect(40, "within names no site query \"missing\"");
        expect(40, "no_match must be a nonempty list");
        expect(50, "site query keyed must not have within");
        expect(60, "unknown field `fix`");
        expect(79, "query name twice is declared more than once");
        expect(70, "site query twice of requirements.rule matches nothing");
        assert!(
            !errors
                .iter()
                .any(|error| error.starts_with("md/requirements.md:79:")
                    && error.contains("matches nothing")),
            "{errors:#?}"
        );
        expect(88, "must contain exactly one fenced yaml code block");
        expect(93, "{sites} query outside must appear inside a {req} body");
        assert!(
            !errors.iter().any(|error| error.contains("literal")),
            "{errors:#?}"
        );
        // Only the first `twice` runs, and it selects nothing.
        assert!(sites["requirements.rule"].is_empty());
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn malformed_snippets_are_reported_for_both_fields_and_query_kinds() {
        for (query, field, snippet) in [
            ("checkers", "match", "fn check_one() {}"),
            ("checkers", "no_match", "fn other() {}"),
            ("panics", "match", "fn check_one() { panic!(); }"),
            ("panics", "no_match", "fn other() { panic!(); }"),
        ] {
            let chapter = RULE.replace(&format!("  - \"{snippet}\""), "  - \"fn\"");
            assert_ne!(chapter, RULE);
            let temp = project(&chapter, SOURCE);
            let (errors, _) = inspect(temp.path());
            assert!(
                errors
                    .iter()
                    .any(|error| error.contains(&format!("query {query} "))
                        && error.contains(&format!("{field}[0] snippet does not parse as rust"))),
                "{errors:#?}"
            );
        }
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn unsupported_query_languages_are_validation_errors() {
        for language in ["unknown", "plain-text"] {
            let chapter = RULE.replace("language: rust", &format!("language: {language}"));
            let temp = project(&chapter, SOURCE);
            let (errors, sites) = inspect(temp.path());
            for name in ["checkers", "panics"] {
                assert!(
                    errors.iter().any(|error| error.contains(name)
                        && error.contains(&format!(
                            "unsupported distributed-query language {language:?}"
                        ))),
                    "{errors:#?}"
                );
            }
            assert!(
                sites.get("requirements.rule").is_none_or(Vec::is_empty),
                "{sites:?}"
            );
        }
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn query_names_share_a_namespace_and_both_kinds_require_a_requirement() {
        for (chapter, expected) in [
            (
                RULE.replacen("{sites} checkers", "{sites}", 1),
                "single identifier segment",
            ),
            (
                RULE.replacen("{violations} panics", "{violations}   ", 1),
                "single identifier segment",
            ),
            (
                RULE.replacen("{sites} checkers", "{sites} bad name", 1),
                "single identifier segment",
            ),
            (
                RULE.replace("{violations} panics", "{violations} checkers"),
                "query name checkers is declared more than once",
            ),
        ] {
            let temp = project(&chapter, SOURCE);
            let (errors, _) = inspect(temp.path());
            assert!(
                errors.iter().any(|error| error.contains(expected)),
                "{errors:#?}"
            );
        }
        for kind in ["sites", "violations"] {
            let chapter = format!(
                ":::{{{kind}}} outside\n```yaml\nlanguage: rust\nrule: {{kind: function_item}}\n```\n:::\n"
            );
            let temp = project(&chapter, SOURCE);
            let (errors, _) = inspect(temp.path());
            let expected = format!("{{{kind}}} query outside must appear inside a {{req}} body");
            assert!(
                errors.iter().any(|error| error.contains(&expected)),
                "{errors:#?}"
            );
        }
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn query_matches_preserve_noncanonical_original_source_text() {
        let source = r#"fn   check_one ( ) { panic!  ( "x" ) ; }"#;
        let temp = project(RULE, source);
        let (_, sites) = inspect(temp.path());
        let site = &sites["requirements.rule"][0];
        assert_eq!(site.matches.len(), 2);
        assert_eq!(site.matches[0].text, source);
        assert_eq!(site.matches[1].text, r#"panic!  ( "x" )"#);
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn declared_queries_run_through_each_supported_language() {
        for (language, file, source, kind, selector) in [
            ("rust", "sample.rs", "fn f() {}", "function_item", "fn[f]"),
            (
                "python",
                "sample.py",
                "def f():\n    pass\n",
                "function_definition",
                "def[f]",
            ),
            (
                "typescript",
                "sample.ts",
                "function f() {}",
                "function_declaration",
                "function[f]",
            ),
            (
                "tsx",
                "sample.tsx",
                "function f() {}",
                "function_declaration",
                "function[f]",
            ),
            (
                "css",
                "sample.css",
                "a { color: red; }",
                "rule_set",
                "rule[a]",
            ),
            (
                "markdown",
                "sample.md",
                "# Heading\n",
                "atx_heading",
                "section[Heading]",
            ),
            (
                "toml",
                "sample.toml",
                "[group]\nvalue = 1\n",
                "table",
                "table[group]",
            ),
            (
                "yaml",
                "sample.yaml",
                "key: value\n",
                "block_mapping_pair",
                "pair[key]",
            ),
        ] {
            let (stem, extension) = file.rsplit_once('.').unwrap();
            for file in [
                file.to_owned(),
                format!("{stem}.{}", extension.to_ascii_uppercase()),
            ] {
                let query = json!({"language":language, "paths":[format!("src/{file}")], "rule":{"kind":kind}, "match":[source], "no_match":[""]});
                let chapter = format!(
                    "::::{{req}} rule\nSites hold.\n:::{{sites}} A_z-09\n```yaml\n{query}\n```\n:::\n::::\n"
                );
                let temp = project(&chapter, "");
                fs::write(temp.path().join("src").join(&file), source).unwrap();
                let (errors, sites) = inspect(temp.path());
                assert!(
                    !errors
                        .iter()
                        .any(|error| error.starts_with("md/") && error.contains("query")),
                    "{language}: {errors:#?}"
                );
                let found = &sites["requirements.rule"];
                assert_eq!(found.len(), 1, "{language}");
                assert_eq!(found[0].item, selector, "{language}");
                assert_eq!(found[0].file, format!("src/{file}"));
                assert_eq!(found[0].queries(), ["A_z-09"]);
                assert_eq!(found[0].matches.len(), 1);
                assert!(!found[0].matches[0].text.is_empty());
            }
        }
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn query_names_are_local_to_their_requirement() {
        let second = RULE.replace("{req} rule", "{req} rule_two");
        let temp = project(&format!("{RULE}\n{second}"), SOURCE);
        let (errors, sites) = inspect(temp.path());
        assert!(
            !errors
                .iter()
                .any(|error| error.starts_with("md/") && error.contains("query")),
            "{errors:#?}"
        );
        assert_eq!(sites["requirements.rule"].len(), 3);
        assert_eq!(sites["requirements.rule_two"].len(), 3);
        let second = second.replace("{sites} checkers", "{sites} local");
        fs::write(
            temp.path().join("md/requirements.md"),
            format!("{RULE}\n{second}"),
        )
        .unwrap();
        let (errors, _) = inspect(temp.path());
        assert!(
            errors.iter().any(
                |error| error.contains("query panics of requirements.rule_two")
                    && error.contains("within names no site query")
            ),
            "{errors:#?}"
        );
        fs::write(
            temp.path().join("md/requirements.md"),
            RULE.replace("{sites} checkers", "{sites} chéckers"),
        )
        .unwrap();
        let (errors, _) = inspect(temp.path());
        assert!(
            errors
                .iter()
                .any(|error| error.contains("single identifier segment")),
            "{errors:#?}"
        );
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn snippet_fields_require_nonempty_lists_of_source_snippets() {
        for field in ["match", "no_match"] {
            for invalid in [
                json!("fn run() {}"),
                json!({"snippet":"fn run() {}"}),
                json!([{}]),
                json!([]),
            ] {
                let mut query = json!({"language":"rust", "rule":{"kind":"function_item"}, "match":["fn run() {}"], "no_match":["struct S;"]});
                query[field] = invalid;
                let chapter = format!(
                    "::::{{req}} rule\nSites hold.\n:::{{sites}} q\n```yaml\n{query}\n```\n:::\n::::\n"
                );
                let temp = project(&chapter, "fn run() {}");
                let (errors, _) = inspect(temp.path());
                assert!(
                    errors
                        .iter()
                        .any(|error| error.starts_with("md/") && error.contains("query q")),
                    "{field}: {query}: {errors:#?}"
                );
            }
        }
    }

    // {test}`requirements.references.distributed`
    #[test]
    fn snippets_must_have_the_expected_matches_counting_violations_within_sites() {
        let chapter = RULE
            .replace(
                "  - \"fn other() { panic!(); }\"",
                "  - \"fn check_other() { panic!(); }\"",
            )
            .replace(
                "  - \"fn check_one() { panic!(); }\"",
                "  - \"fn one() { panic!(); }\"",
            );
        let temp = project(&chapter, SOURCE);
        let (errors, _) = inspect(temp.path());
        for text in [
            "query panics of requirements.rule: match[0] snippet contains no match of the query",
            "query panics of requirements.rule: no_match[0] snippet contains 1 matches of the query",
        ] {
            assert!(
                errors.iter().any(|error| error.contains(text)),
                "{text}: {errors:#?}"
            );
        }
    }

    // {test}`requirements.ci.errors`
    // {test}`requirements.references.distributed`
    #[test]
    fn a_violation_query_needs_a_site_query() {
        let chapter = ":::{req} rule\nText.\n\n::::{violations} only\n```yaml\nlanguage: rust\nwithin: only\nrule: { kind: function_item }\nmatch: [\"fn a() {}\"]\nno_match: [\"struct S;\"]\n```\n::::\n:::\n"
            .replace(":::{req}", ":::::{req}")
            .replace("\n:::\n", "\n:::::\n");
        let temp = project(&chapter, "fn run() {}\n");
        let (errors, _) = inspect(temp.path());
        assert!(
            errors.iter().any(|error| error.contains(
                "requirements.rule has a violation query, so it must also have a site query"
            )),
            "{errors:#?}"
        );
        let query_errors: Vec<_> = errors
            .iter()
            .filter(|error| error.contains("query only of"))
            .collect();
        assert_eq!(query_errors.len(), 1, "{query_errors:#?}");
        for within in ["within: only\n", ""] {
            let broken = chapter
                .replace("within: only\n", within)
                .replace("kind: function_item", "kind: not_a_rust_kind")
                .replace("match: [\"fn a() {}\"]", "match: []");
            let temp = project(&broken, "fn run() {}\n");
            let (errors, _) = inspect(temp.path());
            assert!(
                errors
                    .iter()
                    .any(|error| error.contains("invalid ast-grep rule")),
                "{errors:#?}"
            );
            assert!(
                errors
                    .iter()
                    .any(|error| error.contains("match must be a nonempty list")),
                "{errors:#?}"
            );
            assert_eq!(
                errors
                    .iter()
                    .any(|error| error.contains("must have within")),
                within.is_empty(),
                "{errors:#?}"
            );
            assert!(
                !errors
                    .iter()
                    .any(|error| error.contains("within names no site query")),
                "{errors:#?}"
            );
        }
    }

    // {test}`requirements.references.distributed`
    // {test}`requirements.ci.errors`
    #[test]
    fn within_cannot_name_another_violation_query() {
        let temp = project(&RULE.replace("within: checkers", "within: panics"), SOURCE);
        let (errors, _) = inspect(temp.path());
        let findings: Vec<_> = errors
            .iter()
            .filter(|error| error.contains("within names no site query \"panics\""))
            .collect();
        assert_eq!(findings.len(), 1, "{errors:#?}");
        assert!(
            !errors
                .iter()
                .any(|error| error.contains("must also have a site query")),
            "{errors:#?}"
        );
    }

    // {test}`requirements.ci.errors`
    // {test}`requirements.authoring.batch`
    #[test]
    fn failed_site_queries_do_not_repeat_errors_through_dependent_violations() {
        let site_start = RULE.find("::::{sites}").unwrap();
        let violation_start = RULE.find("::::{violations}").unwrap();
        let end = RULE.rfind("\n:::::\n").unwrap();
        let failing =
            RULE[site_start..violation_start].replace("paths: [src]", "paths: [src/missing.rs]");
        let violation = &RULE[violation_start..end];
        let independent = failing
            .replace("checkers", "independent")
            .replace("src/missing.rs", "src/lib.rs");
        for forward in [false, true] {
            let queries = if forward {
                format!("{violation}\n{failing}")
            } else {
                format!("{failing}\n{violation}")
            };
            let chapter = format!(
                "{}{}\n{}\n:::::\n",
                &RULE[..site_start],
                queries,
                independent
            );
            let temp = project(&chapter, SOURCE);
            let root = temp.path();
            let definitions = crate::evidence::load_definitions(root).unwrap();
            let files = [root.join("src/missing.rs"), root.join("src/lib.rs")];
            let mut errors = Vec::new();
            let mut incomplete = Vec::new();
            let sites = discover(
                root,
                &definitions,
                &files,
                &OutlineCache::default(),
                &mut errors,
                &mut incomplete,
            );
            assert_eq!(errors.len(), 1, "forward={forward}: {errors:#?}");
            assert!(
                errors[0].contains("query checkers of requirements.rule cannot run"),
                "{errors:#?}"
            );
            assert_eq!(incomplete, errors);
            let found = &sites["requirements.rule"];
            assert_eq!(found.len(), 3, "{found:#?}");
            assert!(found.iter().all(|site| site.queries() == ["independent"]));
        }
    }

    /// The inputs a current review of a site records: the site's outline
    /// node and the requirement's declaration.
    // {cite}`habeas:util`
    pub(crate) fn site_inputs(root: &Path, item: &str) -> Vec<Value> {
        let definitions = crate::evidence::load_definitions(root).unwrap();
        let outlines = OutlineCache::default();
        let selector = InputSelector::Requirements {
            requirements: "requirements.rule".to_owned(),
        };
        let resolved = selector.resolve(root, &definitions, &outlines).unwrap();
        vec![
            crate::inputs::outline_input(root, "src/lib.rs", item).unwrap(),
            selector.to_input(&resolved),
        ]
    }

    /// Writes a site review of `requirements.rule` for an item of
    /// `src/lib.rs`.
    // {cite}`habeas:util`
    pub(crate) fn write_review(root: &Path, item: &str, fields: Value) {
        let mut record = json!({
            "requirement": "requirements.rule",
            "file": "src/lib.rs",
            "item": item,
            "queries": ["checkers"],
            "applies": true,
            "fixmes": [],
            "determination": true,
            "rationale": "The site reports its problems.",
            "inputs": site_inputs(root, item),
        });
        for (key, value) in fields.as_object().unwrap() {
            record[key] = value.clone();
        }
        let path = root.join(review_path("requirements.rule", "src/lib.rs", item));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, record.to_string()).unwrap();
    }

    /// The validation errors of one site review.
    // {cite}`habeas:util`
    fn review_errors(errors: &[String], item: &str) -> Vec<String> {
        let prefix = format!("{}:", review_path("requirements.rule", "src/lib.rs", item));
        errors
            .iter()
            .filter(|error| error.starts_with(&prefix))
            .cloned()
            .collect()
    }

    // {test}`requirements.references.distributed`
    // {test}`requirements.references.site_review`
    #[test]
    fn reviewed_sites_need_no_implementation_or_test_reference() {
        let source = "fn check_two() {}";
        assert!(!source.contains("{impl}"));
        assert!(!source.contains("{test}"));
        let temp = project(RULE, source);
        let root = temp.path();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\n[workspace]\n",
        )
        .unwrap();
        let (config, content) = crate::execution_coverage::configure(root).unwrap();
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(config, content).unwrap();
        let definitions = crate::evidence::load_definitions(root).unwrap();
        let requirement = &definitions.get("requirements.rule").unwrap().text;
        fs::write(root.join("evidence/requirements.rule.json"),
            json!({"requirement":requirement, "determination":true, "rationale":"Fixture distributed rule.", "inputs":[]}).to_string()).unwrap();
        crate::evidence::tests::stamp_reference_sets(root);
        write_review(root, "fn[check_two]", json!({}));
        let (errors, sites) = inspect(root);
        assert_eq!(sites["requirements.rule"].len(), 1);
        assert!(
            errors.is_empty(),
            "reference-free reviewed site must be accepted: {errors:#?}"
        );
    }

    // {test}`requirements.references.distributed`
    // {test}`requirements.references.site_review`
    // {test}`requirements.ci.orphans`
    #[test]
    fn each_site_needs_a_current_accepted_review_and_orphans_are_reported() {
        let temp = project(RULE, SOURCE);
        let root = temp.path();
        write_review(root, "fn[check_two]", json!({}));
        write_review(
            root,
            "fn[check_one]",
            json!({"applies": false, "determination": false, "rationale": "It panics."}),
        );
        write_review(root, "mod[inner]/fn[check_three]", json!({"inputs": []}));
        write_review(root, "fn[other]", json!({}));
        let (errors, _) = inspect(root);
        assert_eq!(
            review_errors(&errors, "fn[check_two]"),
            Vec::<String>::new()
        );
        let one = review_errors(&errors, "fn[check_one]").join("\n");
        for text in [
            "queries changed for src/lib.rs fn[check_one]: recorded [\"checkers\"], now [\"checkers\",\"panics\"]",
            "applies is false, so the determination must be true",
            "determination is false: It panics.",
        ] {
            assert!(one.contains(text), "{text}: {one}");
        }
        let three = review_errors(&errors, "mod[inner]/fn[check_three]").join("\n");
        for text in [
            "inputs must select the site src/lib.rs mod[inner]/fn[check_three]",
            "inputs must include the declaration of requirements.rule",
        ] {
            assert!(three.contains(text), "{text}: {three}");
        }
        assert_eq!(
            review_errors(&errors, "fn[other]"),
            [format!(
                "{}: orphaned site review: its file and selector name no site of a distributed requirement",
                review_path("requirements.rule", "src/lib.rs", "fn[other]")
            )]
        );
        assert!(
            !errors
                .iter()
                .any(|error| error.contains("no matching requirement or example")
                    && error.starts_with("evidence/sites/")),
            "{errors:#?}"
        );
        // A changed site makes its review stale.
        fs::write(
            root.join("src/lib.rs"),
            SOURCE.replace("fn check_two() {}", "fn check_two() { let _ = 1; }"),
        )
        .unwrap();
        let (errors, _) = inspect(root);
        assert!(
            review_errors(&errors, "fn[check_two]")
                .iter()
                .any(|error| error.contains("hash")),
            "{errors:#?}"
        );
    }

    // {test}`requirements.authoring.progress`
    #[test]
    fn site_review_validation_reports_counted_progress() {
        let temp = project(RULE, SOURCE);
        let root = temp.path();
        write_review(root, "fn[other]", json!({}));
        let mut updates = Vec::new();
        let inspected =
            crate::evidence::inspect_repository_with_progress(root, |update| updates.push(update))
                .unwrap();
        assert_eq!(
            inspected.report.errors,
            crate::evidence::inspect_repository(root)
                .unwrap()
                .report
                .errors
        );
        let phase: Vec<_> = updates
            .iter()
            .filter(|update| update.stage == "site reviews")
            .map(|update| (update.completed, update.total))
            .collect();
        // Three sites, then one orphaned review file.
        assert_eq!(
            phase,
            [
                (0, Some(4)),
                (1, Some(4)),
                (2, Some(4)),
                (3, Some(4)),
                (4, Some(4))
            ]
        );
    }

    // {test}`requirements.references.site_review`
    // {test}`requirements.references.evidence_coverage`
    // {test}`requirements.ci.reference_set`
    #[test]
    fn a_fixme_inside_a_site_belongs_to_that_sites_review_only() {
        let fixme = |issue: &str| {
            format!(
                "    // :::{{fixme}} requirements.rule\n    // :github: o/r#{issue}\n    // Panics instead of reporting.\n    // :::\n"
            )
        };
        let source = SOURCE
            .replace(
                "fn check_two() {}",
                &format!("fn check_two() {{\n{}}}", fixme("1")),
            )
            .replace(
                "fn other() { panic!(\"y\"); }",
                &format!("fn other() {{\n{}}}", fixme("2")),
            );
        let temp = project(RULE, &source);
        let root = temp.path();
        let definitions = crate::evidence::load_definitions(root).unwrap();
        let requirement = &definitions.get("requirements.rule").unwrap().text;
        fs::write(
            root.join("evidence/requirements.rule.json"),
            json!({"requirement": requirement, "determination": true, "rationale": "Fine.", "inputs": []})
                .to_string(),
        )
        .unwrap();
        crate::evidence::tests::stamp_reference_sets(root);
        write_review(
            root,
            "fn[check_two]",
            json!({"determination": {"FIXME": ["o/r#1"]}}),
        );
        let (errors, _) = inspect(root);
        let coverage = errors
            .iter()
            .filter(|error| error.contains("no input covers {fixme}"))
            .collect::<Vec<_>>();
        assert!(coverage.is_empty(), "{errors:#?}");
        let two = review_errors(&errors, "fn[check_two]").join("\n");
        assert!(
            two.contains("{fixme} references to requirements.rule inside src/lib.rs fn[check_two] changed: recorded [], now [{\"item\":\"fn[check_two]\",\"commentary\":\":github: o/r#1\\n Panics instead of reporting.\"}]"),
            "{two}"
        );
        assert!(!two.contains("FIXME entry"), "{two}");

        // Editing the in-site `{fixme}` leaves the requirement's reference
        // set unchanged; editing the other changes it.
        let digest = crate::evidence::reference_set_digest_for(root, "requirements.rule").unwrap();
        for variant in [source.replace(&fixme("1"), ""), source.clone()] {
            fs::write(root.join("src/lib.rs"), variant).unwrap();
            assert_eq!(
                crate::evidence::reference_set_digest_for(root, "requirements.rule").unwrap(),
                digest
            );
            let (errors, _) = inspect(root);
            assert!(
                !errors
                    .iter()
                    .any(|error| error.starts_with("evidence/requirements.rule.json:")),
                "{errors:#?}"
            );
        }
        for kind in ["impl", "test"] {
            let marked = source.replace(
                "fn check_two() {",
                &format!("fn check_two() {{\n    // {{{kind}}}`requirements.rule`"),
            );
            fs::write(root.join("src/lib.rs"), marked).unwrap();
            assert_ne!(
                crate::evidence::reference_set_digest_for(root, "requirements.rule").unwrap(),
                digest
            );
            let (errors, _) = inspect(root);
            assert!(
                errors.iter().any(|error| error
                    .starts_with("evidence/requirements.rule.json: reference set changed")),
                "{errors:#?}"
            );
        }
        fs::write(
            root.join("src/lib.rs"),
            source.replacen("Panics instead", "Still panics instead", 1),
        )
        .unwrap();
        assert_eq!(
            crate::evidence::reference_set_digest_for(root, "requirements.rule").unwrap(),
            digest
        );
        fs::write(
            root.join("src/lib.rs"),
            source.replace(
                "// Panics instead of reporting.\n    // :::\n}\nmod",
                "// Edited.\n    // :::\n}\nmod",
            ),
        )
        .unwrap();
        assert_ne!(
            crate::evidence::reference_set_digest_for(root, "requirements.rule").unwrap(),
            digest
        );

        // A review recording the in-site `{fixme}` is current; reflowing its
        // body keeps it current, and changing its words makes it stale.
        fs::write(root.join("src/lib.rs"), &source).unwrap();
        crate::evidence::tests::stamp_reference_sets(root);
        write_review(
            root,
            "fn[check_two]",
            json!({
                "determination": {"FIXME": ["o/r#1"]},
                "fixmes": [{"item": "fn[check_two]", "commentary": ":github: o/r#1\n Panics instead of reporting."}],
            }),
        );
        let changed = |root: &Path| {
            let (errors, _) = inspect(root);
            review_errors(&errors, "fn[check_two]")
                .into_iter()
                .filter(|error| error.contains("{fixme} references"))
                .collect::<Vec<_>>()
        };
        assert_eq!(changed(root), Vec::<String>::new());
        fs::write(
            root.join("src/lib.rs"),
            source.replacen(
                "    // Panics instead of reporting.\n",
                "    // Panics instead\n    // of reporting.\n",
                1,
            ),
        )
        .unwrap();
        assert_eq!(changed(root), Vec::<String>::new());
        fs::write(
            root.join("src/lib.rs"),
            source.replacen("Panics instead", "Still panics instead", 1),
        )
        .unwrap();
        assert_eq!(changed(root).len(), 1);
    }

    // {test}`requirements.ci.outcomes`
    #[test]
    fn a_site_reviews_fixme_entries_count_only_fixmes_within_that_site() {
        let fixme = |issue: &str| {
            format!(
                "    // :::{{fixme}} requirements.rule\n    // :github: o/r#{issue}\n    // Panics instead of reporting.\n    // :::\n"
            )
        };
        let source = SOURCE
            .replace(
                "fn check_two() {}",
                &format!("fn check_two() {{\n{}}}", fixme("1")),
            )
            .replace(
                "fn other() { panic!(\"y\"); }",
                &format!("fn other() {{\n{}}}", fixme("2")),
            );
        let temp = project(RULE, &source);
        let root = temp.path();
        // A {fixme} inside the site acknowledges its gap; one outside every
        // site, or inside another site, does not.
        write_review(
            root,
            "fn[check_two]",
            json!({"determination": {"FIXME": ["o/r#1", "o/r#2"]}}),
        );
        write_review(
            root,
            "fn[check_one]",
            json!({"determination": {"FIXME": ["o/r#1"]}}),
        );
        let (errors, _) = inspect(root);
        let entry = |item: &str, issue: &str| {
            review_errors(&errors, item)
                .iter()
                .any(|error| error.contains(&format!("FIXME entry \"o/r#{issue}\" is neither")))
        };
        assert!(!entry("fn[check_two]", "1"), "{errors:#?}");
        assert!(entry("fn[check_two]", "2"), "{errors:#?}");
        assert!(entry("fn[check_one]", "1"), "{errors:#?}");
    }

    // {test}`requirements.references.site_review`
    #[test]
    fn status_and_info_report_site_reviews_by_requirement_file_and_selector() {
        let temp = project(RULE, SOURCE);
        let root = temp.path();
        write_review(
            root,
            "fn[check_two]",
            json!({"applies": false, "rationale": "A helper, not a checker."}),
        );
        write_review(
            root,
            "mod[inner]/fn[check_three]",
            json!({"queries": ["checkers", "panics"], "determination": false, "rationale": "It panics."}),
        );
        let status = crate::status_markdown(root, false).unwrap();
        for row in [
            "| `requirements.rule` | `src/lib.rs` | `fn[check_one]` | Missing |",
            "| `requirements.rule` | `src/lib.rs` | `mod[inner]/fn[check_three]` | Determination false |",
        ] {
            assert!(status.contains(row), "{row}\n{status}");
        }
        assert!(!status.contains("`fn[check_two]` | Valid"), "{status}");
        assert!(
            status.contains("### `sites:requirements.rule/src/lib.rs#mod[inner]/fn[check_three]`"),
            "{status}"
        );
        assert!(
            status.contains("determination is false: It panics."),
            "{status}"
        );
        let all = crate::status_markdown(root, true).unwrap();
        assert!(
            all.contains("| `requirements.rule` | `src/lib.rs` | `fn[check_two]` | Valid |"),
            "{all}"
        );

        let info = crate::info_markdown(root, "requirements.rule").unwrap();
        for text in [
            "## Sites\n\n3 sites; the requirement does not apply to 1 of them.",
            "| `src/lib.rs` | `fn[check_one]` | unknown | `none` | Missing |",
            "| `src/lib.rs` | `fn[check_two]` | no | `true` | Valid |",
            "| `src/lib.rs` | `mod[inner]/fn[check_three]` | yes | `false` | Determination false |",
        ] {
            assert!(info.contains(text), "{text}\n{info}");
        }
        write_review(root, "fn[check_two]", json!({"applies":"yes"}));
        let invalid = crate::status_markdown(root, false).unwrap();
        assert!(
            invalid.contains("| `requirements.rule` | `src/lib.rs` | `fn[check_two]` | Invalid |"),
            "{invalid}"
        );
        assert!(invalid.contains("applies must be a Boolean"), "{invalid}");
        write_review(root, "fn[check_two]", json!({}));
        fs::write(
            root.join("src/lib.rs"),
            SOURCE.replace("fn check_two() {}", "fn check_two() { let changed = 1; }"),
        )
        .unwrap();
        let stale = crate::status_markdown(root, false).unwrap();
        assert!(
            stale.contains("| `requirements.rule` | `src/lib.rs` | `fn[check_two]` | Invalid |"),
            "{stale}"
        );
        assert!(
            stale.contains("outline input changed: src/lib.rs fn[check_two]"),
            "{stale}"
        );
    }
}
