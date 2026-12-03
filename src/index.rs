use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use mdbook_preprocessor::book::{Book, BookItem, Chapter, SectionNumber};
use mdbook_preprocessor::config::Config;
use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};
use serde_json::Value;

use crate::evidence::{Declaration, SourceReference, collect_references, load_definitions};
use crate::inputs::{InputSelector, OutlineCache, ResolvedInput, SourceRange};
use crate::markdown::render_evidence_table;
use crate::{
    Definition, DefinitionKind, EvidenceReport, ReferenceKind, chapter_href, colon_fence,
    definition_blocks, escape_html, overlaps_protected, protected_ranges, shield_badge,
};

/// Where the requirements index and its generated evidence detail pages go.
pub(crate) struct DetailPlan {
    index_path: PathBuf,
    generated_index: bool,
    detail_paths: BTreeMap<String, PathBuf>,
    /// Definitions in book order, attached to the index chapter.
    chapters: Vec<(PathBuf, Vec<String>)>,
}

pub(crate) struct SourceLinks {
    blob_prefix: String,
}

pub(crate) struct RenderSources<'a> {
    /// CLI inspection compares input hashes; the book only displays source.
    pub(crate) check_hashes: bool,
    pub(crate) root: &'a Path,
    pub(crate) definitions: &'a BTreeMap<String, Declaration>,
    /// Current `{impl}`, `{cite}`, and `{test}` references in project sources.
    pub(crate) references: &'a [SourceReference],
    pub(crate) source_links: Option<&'a SourceLinks>,
    /// Parsed outlines, cached while rendering.
    pub(crate) outlines: &'a OutlineCache,
}

impl SourceLinks {
    fn from_config(config: &Config) -> io::Result<Option<Self>> {
        let html = if config.contains_key("output.habeas.html") {
            "output.habeas.html"
        } else {
            "output.html"
        };
        let repository = config
            .get::<String>(&format!("{html}.git-repository-url"))
            .map_err(io::Error::other)?;
        let edit_template = config
            .get::<String>(&format!("{html}.edit-url-template"))
            .map_err(io::Error::other)?;
        let (Some(repository), Some(edit_template)) = (repository, edit_template) else {
            return Ok(None);
        };
        let repository = repository.trim_end_matches('/');
        let Some(repository_path) = repository.strip_prefix("https://github.com/") else {
            return Ok(None);
        };
        let mut parts = repository_path.split('/');
        let (Some(owner), Some(project), None) = (parts.next(), parts.next(), parts.next()) else {
            return Ok(None);
        };
        if owner.is_empty()
            || project.is_empty()
            || !owner
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || !project
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return Ok(None);
        }
        let Some(branch) = edit_template
            .strip_prefix(&format!("{repository}/edit/"))
            .and_then(|suffix| suffix.strip_suffix("/{path}"))
            .filter(|branch| !branch.is_empty())
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            blob_prefix: format!("{repository}/blob/{branch}"),
        }))
    }

    fn input_url(&self, file: &str, start: u64, end: u64) -> Option<String> {
        if start == 0 || end < start {
            return None;
        }
        let mut segments = Vec::new();
        for component in Path::new(file).components() {
            match component {
                Component::Normal(segment) => segments.push(encode_url_segment(segment.to_str()?)),
                Component::CurDir => {}
                _ => return None,
            }
        }
        if segments.is_empty() {
            return None;
        }
        Some(format!(
            "{}/{}#L{start}-L{end}",
            self.blob_prefix,
            segments.join("/")
        ))
    }
}

fn encode_url_segment(segment: &str) -> String {
    let mut encoded = String::new();
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(byte))
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EvidenceState {
    Valid,
    Missing,
    DeterminationFalse,
    Fixme,
    Invalid,
    RecordedTrue,
    RecordedFalse,
    RecordedFixme,
    Unreadable,
}

pub(crate) struct LoadedDetailEvidence {
    state: EvidenceState,
    record: Option<String>,
    errors: Vec<String>,
    fixme_entries: Vec<String>,
}

struct DetailEvidence<'a> {
    state: EvidenceState,
    record: Option<&'a str>,
    errors: &'a [String],
    fixme_entries: &'a [String],
}

impl LoadedDetailEvidence {
    pub(crate) fn load(root: &Path, name: &str, report: &EvidenceReport) -> Self {
        Self::load_path(root, &format!("evidence/{name}.json"), report)
    }

    /// Loads the record at a project-relative path, with the validation
    /// errors reported for it, such as a citation review.
    pub(crate) fn load_path(root: &Path, relative: &str, report: &EvidenceReport) -> Self {
        let evidence_path = root.join(relative);
        let prefix = format!("{relative}:");
        let mut errors = report
            .errors
            .iter()
            .filter(|error| error.starts_with(&prefix))
            .cloned()
            .collect::<Vec<_>>();
        let record = match fs::read_to_string(&evidence_path) {
            Ok(record) => Some(record),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                // Validation usually reported the same failure already.
                let failure = format!("{prefix} cannot read evidence:");
                if !errors.iter().any(|reported| reported.starts_with(&failure)) {
                    errors.push(format!("{failure} {error}"));
                }
                None
            }
        };
        let judgment = record
            .as_deref()
            .and_then(|record| serde_json::from_str::<Value>(record).ok())
            .and_then(|record| {
                record
                    .get("determination")
                    .and_then(|value| crate::judgment::Judgment::from_value(value).ok())
            });
        let fixme_entries = judgment
            .as_ref()
            .map(|judgment| judgment.fixme_entries().to_vec())
            .unwrap_or_default();
        let state = if record.is_none() && !evidence_path.exists() {
            EvidenceState::Missing
        } else if errors.is_empty() {
            match judgment {
                Some(crate::judgment::Judgment::True) => EvidenceState::Valid,
                Some(crate::judgment::Judgment::False) => EvidenceState::DeterminationFalse,
                Some(crate::judgment::Judgment::Fixme(_)) => EvidenceState::Fixme,
                None => EvidenceState::Invalid,
            }
        } else if errors
            .iter()
            .all(|error| error.starts_with(&format!("{prefix} determination is false")))
        {
            EvidenceState::DeterminationFalse
        } else {
            EvidenceState::Invalid
        };
        Self {
            state,
            record,
            errors,
            fixme_entries,
        }
    }

    /// Summarize validation causes without including diffs or rationale.
    pub(crate) fn stale_summary(&self, primary: &[crate::inputs::InputSelector]) -> String {
        use crate::inputs::InputSelector;
        let record = self
            .record
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok());
        let mut requirement = false;
        let mut changed_primary = std::collections::BTreeSet::new();
        let mut secondary = std::collections::BTreeSet::new();
        let mut other = false;
        for error in &self.errors {
            if error.contains(": determination is false") {
                continue;
            }
            if error.contains(": requirement text changed")
                || error.contains(": example text changed")
            {
                requirement = true;
                continue;
            }
            let input = error
                .split_once(": inputs[")
                .and_then(|(_, rest)| rest.split_once(']'))
                .and_then(|(index, _)| index.parse::<usize>().ok())
                .and_then(|i| record.as_ref()?.get("inputs")?.get(i))
                .and_then(InputSelector::from_input);
            if let Some(input) =
                input.filter(|_| error.contains("changed") || error.contains("no longer"))
            {
                let label = match &input {
                    InputSelector::Outline { file, item } => {
                        if item.is_empty() {
                            file.clone()
                        } else {
                            format!("{file}#{item}")
                        }
                    }
                    InputSelector::Definition { definition } => definition.clone(),
                    InputSelector::Requirements { requirements } => requirements.clone(),
                };
                if primary.contains(&input) {
                    changed_primary.insert(label);
                } else {
                    secondary.insert(label);
                }
            } else {
                other = true;
            }
        }
        let mut reasons = Vec::new();
        if requirement {
            reasons.push("requirement changed".to_owned());
        }
        for (kind, inputs) in [("primary", changed_primary), ("secondary", secondary)] {
            if !inputs.is_empty() {
                reasons.push(format!(
                    "{kind} inputs ({}) changed",
                    inputs.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        if other || reasons.is_empty() {
            reasons.push("other".to_owned());
        }
        reasons.join("; ").replace(['\n', '\r'], " ")
    }

    pub(crate) fn load_record_path(root: &Path, relative: &str) -> Self {
        let mut errors = Vec::new();
        let record = match fs::read_to_string(root.join(relative)) {
            Ok(record) => Some(record),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Self {
                    state: EvidenceState::Missing,
                    record: None,
                    errors,
                    fixme_entries: Vec::new(),
                };
            }
            Err(error) => {
                errors.push(format!("{relative}: cannot read evidence: {error}"));
                None
            }
        };
        let judgment = record.as_deref().and_then(|record| {
            let parsed: Value = match serde_json::from_str(record) {
                Ok(parsed) => parsed,
                Err(error) => {
                    errors.push(format!("{relative}: invalid JSON: {error}"));
                    return None;
                }
            };
            match parsed
                .get("determination")
                .ok_or_else(|| "missing determination".to_owned())
                .and_then(crate::judgment::Judgment::from_value)
            {
                Ok(judgment) => Some(judgment),
                Err(error) => {
                    errors.push(format!("{relative}: unreadable determination: {error}"));
                    None
                }
            }
        });
        let fixme_entries = judgment
            .as_ref()
            .map(|judgment| judgment.fixme_entries().to_vec())
            .unwrap_or_default();
        let state = match judgment {
            Some(crate::judgment::Judgment::True) => EvidenceState::RecordedTrue,
            Some(crate::judgment::Judgment::False) => EvidenceState::RecordedFalse,
            Some(crate::judgment::Judgment::Fixme(_)) => EvidenceState::RecordedFixme,
            None => EvidenceState::Unreadable,
        };
        Self {
            state,
            record,
            errors,
            fixme_entries,
        }
    }

    // {cite}`habeas:util`
    pub(crate) fn rationale(&self) -> Option<String> {
        serde_json::from_str::<Value>(self.record.as_deref()?)
            .ok()?
            .get("rationale")?
            .as_str()
            .map(str::to_owned)
    }

    // {cite}`habeas:util`
    pub(crate) fn state(&self) -> EvidenceState {
        self.state
    }

    /// Prioritize recorded failures when grouping or filtering evidence.
    pub(crate) fn category_state(&self) -> EvidenceState {
        let recorded_false = self
            .record
            .as_deref()
            .and_then(|record| serde_json::from_str::<Value>(record).ok())
            .is_some_and(|record| record.get("determination") == Some(&Value::Bool(false)));
        if recorded_false {
            EvidenceState::DeterminationFalse
        } else {
            self.state
        }
    }

    pub(crate) fn errors(&self) -> &[String] {
        &self.errors
    }

    // {cite}`habeas:util`
    /// The recorded determination's kind, when the record has a valid
    /// determination, and whether its rationale states that its assessments
    /// disagreed under the `confirm` policy.
    pub(crate) fn disagreement(&self) -> Option<&'static str> {
        let record = serde_json::from_str::<Value>(self.record.as_deref()?).ok()?;
        let rationale = record.get("rationale")?.as_str()?;
        if !rationale.contains(crate::authoring::DISAGREEMENT_NOTE) {
            return None;
        }
        let judgment = crate::judgment::Judgment::from_value(record.get("determination")?).ok()?;
        Some(judgment.kind())
    }

    pub(crate) fn fixme_entries(&self) -> &[String] {
        &self.fixme_entries
    }

    fn borrowed(&self) -> DetailEvidence<'_> {
        DetailEvidence {
            state: self.state,
            record: self.record.as_deref(),
            errors: &self.errors,
            fixme_entries: &self.fixme_entries,
        }
    }
}

impl EvidenceState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Valid => "Valid",
            Self::Missing => "Missing",
            Self::DeterminationFalse => "Determination false",
            Self::Fixme => "FIXME",
            Self::Invalid => "Invalid",
            Self::RecordedTrue => "Recorded true",
            Self::RecordedFalse => "Recorded false",
            Self::RecordedFixme => "Recorded FIXME",
            Self::Unreadable => "Unreadable",
        }
    }

    fn color(self) -> &'static str {
        match self {
            Self::Valid | Self::RecordedTrue => "237346",
            Self::Missing => "5f6670",
            Self::DeterminationFalse | Self::RecordedFalse => "ae5d14",
            Self::Fixme | Self::RecordedFixme => "ae5d14",
            Self::Invalid | Self::Unreadable => "ad3028",
        }
    }
}

impl DetailPlan {
    pub(crate) fn find(
        book: &Book,
        definitions: &BTreeMap<String, Definition>,
        order: &[String],
    ) -> io::Result<Self> {
        let mut index_path = None;
        for chapter in book.chapters() {
            for _ in marker_ranges(&chapter.content)? {
                if index_path.is_some() {
                    return Err(invalid_index(
                        "a book may contain only one {requirements-index} directive",
                    ));
                }
                index_path = chapter.path.clone();
            }
        }
        let generated_index = index_path.is_none();
        let index_path = index_path.unwrap_or_else(|| PathBuf::from("requirements-index.md"));
        let names = order
            .iter()
            .filter(|name| definitions.contains_key(*name))
            .cloned()
            .collect::<Vec<_>>();
        let mut detail_paths = BTreeMap::new();
        for name in &names {
            detail_paths.insert(name.clone(), detail_path(&index_path, name));
        }
        let chapters = vec![(index_path.clone(), names)];
        let existing_paths = book
            .chapters()
            .filter_map(|chapter| chapter.path.as_ref())
            .collect::<BTreeSet<_>>();
        if generated_index && existing_paths.contains(&index_path) {
            return Err(invalid_index(&format!(
                "generated requirements index {} conflicts with a book chapter",
                index_path.display()
            )));
        }
        let mut generated = BTreeSet::new();
        for path in detail_paths.values() {
            if existing_paths.contains(path) || !generated.insert(path) {
                return Err(invalid_index(&format!(
                    "generated evidence page {} conflicts with a book chapter",
                    path.display()
                )));
            }
        }
        Ok(Self {
            index_path,
            generated_index,
            detail_paths,
            chapters,
        })
    }

    pub(crate) fn index_path(&self) -> &Path {
        &self.index_path
    }

    pub(crate) fn detail_path(&self, name: &str) -> Option<&Path> {
        self.detail_paths.get(name).map(PathBuf::as_path)
    }

    pub(crate) fn is_detail_path(&self, path: &Path) -> bool {
        self.detail_paths.values().any(|detail| detail == path)
    }

    // {impl}`requirements.cli.shared_status_rendering`
    pub(crate) fn populate(
        &self,
        book: &mut Book,
        root: &Path,
        definitions: &BTreeMap<String, Definition>,
    ) -> io::Result<()> {
        let config = Config::from_disk(root.join("book.toml")).map_err(io::Error::other)?;
        let source_links = SourceLinks::from_config(&config)?;
        let mut diagnostics = Vec::new();
        let declarations = load_definitions(root).unwrap_or_else(|error| {
            diagnostics.push(error.to_string());
            BTreeMap::new()
        });
        let references = collect_references(root, &mut diagnostics);
        let outlines = OutlineCache::default();
        let sources = RenderSources {
            check_hashes: false,
            root,
            definitions: &declarations,
            references: &references,
            source_links: source_links.as_ref(),
            outlines: &outlines,
        };
        let mut rows = Vec::new();
        let mut pages = BTreeMap::new();
        for (name, detail_path) in &self.detail_paths {
            let evidence_path = root.join("evidence").join(format!("{name}.json"));
            let mut evidence =
                LoadedDetailEvidence::load_record_path(root, &format!("evidence/{name}.json"));
            evidence.errors.extend(diagnostics.iter().cloned());
            let definition = definitions
                .get(name)
                .expect("every detail page has a definition");
            let detail_href = chapter_href(&self.index_path, detail_path, None);
            rows.push((
                format!("[`{name}`]({detail_href}) ({})", definition.kind.noun()),
                evidence.state().label(),
            ));
            let content = render_detail_page(
                name,
                detail_path,
                Some(&self.index_path),
                definition,
                evidence.borrowed(),
                &sources,
            );
            let source_path = if evidence_path.exists() {
                evidence_edit_path(&config.book.src, name)
            } else {
                definition.path.clone()
            };
            pages.insert(name.clone(), (detail_path.clone(), content, source_path));
        }

        let rows = render_evidence_table(&rows);

        if self.generated_index {
            let number = book
                .items
                .iter()
                .filter_map(|item| match item {
                    BookItem::Chapter(chapter) => chapter.number.as_ref()?.first().copied(),
                    _ => None,
                })
                .max()
                .unwrap_or(0)
                + 1;
            let mut chapter = Chapter::new(
                "Requirements index",
                "# Requirements index\n\n:::{requirements-index}\n:::\n".to_owned(),
                &self.index_path,
                Vec::new(),
            );
            chapter.source_path = None;
            chapter.number = Some(SectionNumber::new(vec![number]));
            book.push_item(chapter);
        }

        let mut index_found = false;
        let mut chapters_found = 0;
        book.for_each_chapter_mut(|chapter| {
            let Some(path) = chapter.path.clone() else {
                return;
            };
            if self.index_path == path {
                index_found = true;
                let ranges = marker_ranges(&chapter.content)
                    .expect("the index directive was checked before the book was changed");
                let range = ranges
                    .into_iter()
                    .next()
                    .expect("the planned index directive is still present");
                chapter.content.replace_range(range, &rows);
            }
            let Some((_, names)) = self.chapters.iter().find(|(chapter, _)| *chapter == path)
            else {
                return;
            };
            chapters_found += 1;
            let mut parent_names = chapter.parent_names.clone();
            parent_names.push(chapter.name.clone());
            let first_number = chapter
                .sub_items
                .iter()
                .filter_map(|item| match item {
                    BookItem::Chapter(child) => child.number.as_ref()?.last().copied(),
                    _ => None,
                })
                .max()
                .unwrap_or(0)
                + 1;
            for (offset, name) in names.iter().enumerate() {
                let (path, content, source_path) = &pages[name];
                let mut page = Chapter::new(name, content.clone(), path, parent_names.clone());
                page.source_path = Some(source_path.clone());
                page.number = chapter.number.as_ref().map(|number| {
                    let mut number = number.to_vec();
                    number.push(first_number + offset as u32);
                    SectionNumber::new(number)
                });
                chapter.sub_items.push(BookItem::Chapter(page));
            }
        });
        if !index_found {
            return Err(invalid_index("the requirements index chapter disappeared"));
        }
        if chapters_found != self.chapters.len() {
            return Err(invalid_index("the requirements index chapter disappeared"));
        }
        Ok(())
    }
}

/// The generated page for `name`, in a directory named after its chapter.
fn detail_path(chapter: &Path, name: &str) -> PathBuf {
    chapter.with_extension("").join(format!("{name}.md"))
}

fn evidence_edit_path(book_src: &Path, name: &str) -> PathBuf {
    let mut path = PathBuf::new();
    for component in book_src.components() {
        if matches!(component, Component::Normal(_)) {
            path.push("..");
        }
    }
    path.push("evidence");
    path.push(format!("{name}.json"));
    path
}

/// Escape HTML tokens while retaining the surrounding Markdown source.
fn literal_rationale_html(rationale: &str) -> String {
    let mut markdown = rationale.to_owned();
    loop {
        let mut markup = Vec::new();
        for (event, range) in Parser::new(&markdown).into_offset_iter() {
            match event {
                Event::InlineHtml(_) => markup.push(range),
                Event::Start(Tag::HtmlBlock) => {
                    // Reveal the block's Markdown by escaping its opening token
                    // first. Escaping the entire block would also change code
                    // and autolinks within its body.
                    let start = range.start + markdown[range.clone()].find('<').unwrap();
                    let inline = format!("x{}", &markdown[start..range.end]);
                    let length =
                        Parser::new(&inline)
                            .into_offset_iter()
                            .find_map(|(event, token)| match event {
                                Event::InlineHtml(_) if token.start == 1 => Some(token.end - 1),
                                _ => None,
                            });
                    markup.push(start..length.map_or(range.end, |length| start + length));
                }
                _ => {}
            }
        }
        if markup.is_empty() {
            return markdown;
        }
        for range in markup.into_iter().rev() {
            let mut literal = String::new();
            let mut previous = None;
            for character in markdown[range.clone()].chars() {
                // Protect Markdown-looking attribute values too. Entities keep
                // their ampersand, semicolon, and optional numeric prefix.
                let entity_punctuation =
                    matches!(character, '&' | ';') || (character == '#' && previous == Some('&'));
                if character.is_ascii_punctuation() && !entity_punctuation {
                    literal.push('\\');
                }
                literal.push(character);
                previous = Some(character);
            }
            markdown.replace_range(range, &literal);
        }
    }
}

fn render_detail_page(
    name: &str,
    detail_path: &Path,
    index_path: Option<&Path>,
    definition: &Definition,
    detail_evidence: DetailEvidence<'_>,
    sources: &RenderSources<'_>,
) -> String {
    let definition_path = if definition
        .path
        .file_name()
        .is_some_and(|name| name == "README.md")
    {
        definition.path.with_file_name("index.md")
    } else {
        definition.path.clone()
    };
    let definition_href = chapter_href(
        detail_path,
        &definition_path,
        Some(&definition.kind.anchor(name)),
    );
    let mut header = format!("# `{name}`\n\n");
    if let Some(index_path) = index_path {
        let index_href = chapter_href(detail_path, index_path, None);
        header.push_str(&format!("[Requirements index]({index_href}) · "));
    }
    header.push_str(&format!("[View definition]({definition_href})\n\n"));
    let text = rebase_markdown_destinations(&definition.text, &definition_path, detail_path);
    render_detail_sections(
        header,
        name,
        &text,
        definition.kind,
        detail_evidence,
        sources,
    )
}

fn rebase_markdown_destinations(markdown: &str, source: &Path, destination: &Path) -> String {
    let parser = Parser::new(markdown);
    let mut replacements = BTreeMap::new();
    for (_, definition) in parser.reference_definitions().iter() {
        let bytes = markdown.as_bytes();
        let mut position = definition.span.start;
        while position + 1 < definition.span.end {
            if bytes[position] == b'\\' {
                position += 2;
            } else if &bytes[position..position + 2] == b"]:" {
                let range = markdown_destination(markdown, position + 2, definition.span.end);
                let url = rebase_destination(&markdown[range.clone()], source, destination);
                replacements.insert(range.start, (range, url));
                break;
            } else {
                position += 1;
            }
        }
    }
    // Children identify the end of each label, including nested images and code.
    // Changing only destination spans preserves the rest of the author's Markdown.
    let mut links = Vec::new();
    for (event, range) in parser.into_offset_iter() {
        if matches!(event, Event::End(TagEnd::Link | TagEnd::Image)) {
            let (span, label_end, inline): (Range<usize>, usize, bool) =
                links.pop().expect("link end follows its start");
            if inline && let Some(closing) = markdown[label_end..span.end].find("](") {
                let url_range = markdown_destination(markdown, label_end + closing + 2, span.end);
                let url = rebase_destination(&markdown[url_range.clone()], source, destination);
                replacements.insert(url_range.start, (url_range, url));
            }
        }
        for (_, label_end, _) in &mut links {
            *label_end = range.end;
        }
        match event {
            Event::Start(Tag::Link { link_type, .. } | Tag::Image { link_type, .. }) => {
                let label_start = range.start + 1;
                links.push((range, label_start, link_type == LinkType::Inline));
            }
            _ => {}
        }
    }
    let mut rebased = markdown.to_owned();
    for (_, (range, url)) in replacements.into_iter().rev() {
        rebased.replace_range(range, &url);
    }
    rebased
}

fn markdown_destination(markdown: &str, mut start: usize, end: usize) -> Range<usize> {
    let bytes = markdown.as_bytes();
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let angled = start < end && bytes[start] == b'<';
    start += usize::from(angled);
    let mut cursor = start;
    let mut parentheses = 0;
    while cursor < end {
        match bytes[cursor] {
            b'\\' => cursor = (cursor + 2).min(end),
            b'>' if angled => break,
            b'(' if !angled => {
                parentheses += 1;
                cursor += 1;
            }
            b')' if !angled && parentheses == 0 => break,
            b')' if !angled => {
                parentheses -= 1;
                cursor += 1;
            }
            byte if !angled && byte.is_ascii_whitespace() => break,
            _ => cursor += 1,
        }
    }
    start..cursor
}

fn rebase_destination(url: &str, source: &Path, destination: &Path) -> String {
    let path_end = url.find(['?', '#']).unwrap_or(url.len());
    let path = &url[..path_end];
    if url.is_empty()
        || url.starts_with('/')
        || path
            .split('/')
            .next()
            .is_some_and(|part| part.contains(':'))
    {
        return url.to_owned();
    }
    let mut target = Vec::new();
    let source_path = if path.is_empty() {
        source
    } else {
        source.parent().unwrap_or(Path::new(""))
    };
    for component in source_path.components() {
        match component {
            Component::Normal(part) => target.push(part.to_string_lossy().into_owned()),
            Component::ParentDir if target.last().is_some_and(|part| part != "..") => {
                target.pop();
            }
            Component::ParentDir => target.push("..".into()),
            _ => {}
        }
    }
    // URL separators are always '/', even on Windows. A backslash in the
    // raw destination can be a Markdown escape and must remain intact.
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." if target.last().is_some_and(|part| part != "..") => {
                target.pop();
            }
            ".." => target.push("..".into()),
            part => target.push(part.into()),
        }
    }
    let current = destination
        .parent()
        .unwrap_or(Path::new(""))
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let shared = current
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    format!(
        "{}{}{}",
        "../".repeat(current.len() - shared),
        target[shared..].join("/"),
        &url[path_end..]
    )
}

// {cite}`habeas:util`
pub(crate) fn render_cli_detail_page(
    name: &str,
    source: &str,
    text: &str,
    kind: DefinitionKind,
    evidence: &LoadedDetailEvidence,
    sources: &RenderSources<'_>,
) -> String {
    render_detail_sections(
        format!("# `{name}`\n\nDefinition: `{source}`\n\n"),
        name,
        text,
        kind,
        evidence.borrowed(),
        sources,
    )
}

/// The groups detail pages sort inputs into, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum InputGroup {
    Implementation,
    Tests,
    ReferencedDefinitions,
    OtherSources,
}

impl InputGroup {
    const ALL: [Self; 4] = [
        Self::Implementation,
        Self::Tests,
        Self::ReferencedDefinitions,
        Self::OtherSources,
    ];

    fn heading(self) -> &'static str {
        match self {
            Self::Implementation => "Implementation",
            Self::Tests => "Tests",
            Self::ReferencedDefinitions => "Referenced definitions",
            Self::OtherSources => "Other sources",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Implementation => "habeas-inputs-implementation",
            Self::Tests => "habeas-inputs-tests",
            Self::ReferencedDefinitions => "habeas-inputs-referenced-definitions",
            Self::OtherSources => "habeas-inputs-other-sources",
        }
    }
}

/// Current edges from one definition, used to group its evidence inputs.
#[derive(Default)]
struct DefinitionEdges {
    /// `{impl}` and `{test}` reference sites as canonical file and line.
    sites: Vec<(ReferenceKind, PathBuf, usize)>,
    /// Anchored nodes as canonical paths and current line ranges.
    anchors: Vec<(ReferenceKind, PathBuf, usize, usize)>,
    /// Definitions the subject cites with `{cite}`.
    cited: BTreeSet<String>,
}

impl DefinitionEdges {
    fn current(name: &str, sources: &RenderSources<'_>) -> Self {
        let mut edges = Self::default();
        for reference in sources.references {
            if reference.name == name
                && matches!(reference.kind, ReferenceKind::Impl | ReferenceKind::Test)
            {
                let file = fs::canonicalize(&reference.file).unwrap_or(reference.file.clone());
                edges.sites.push((reference.kind, file, reference.line));
            }
        }
        if let Some(declaration) = sources.definitions.get(name) {
            for anchor in &declaration.anchors {
                if let Ok(target) = anchor.resolve(sources.root, sources.outlines) {
                    edges.anchors.push((
                        anchor.kind,
                        target.path,
                        target.line_start,
                        target.line_end,
                    ));
                }
            }
            edges.cited = crate::text_references(&declaration.text, true)
                .into_iter()
                .filter(|(kind, _)| *kind == ReferenceKind::Cite)
                .map(|(_, name)| name)
                .collect();
        }
        edges
    }

    fn group(
        &self,
        root: &Path,
        selector: Option<&InputSelector>,
        ranges: &[SourceRange],
    ) -> InputGroup {
        let all_cited = !ranges.is_empty()
            && ranges.iter().all(|range| {
                range
                    .name
                    .as_ref()
                    .is_some_and(|name| self.cited.contains(name))
            });
        let ranges = ranges
            .iter()
            .map(|range| {
                let file = root.join(&range.file);
                (
                    fs::canonicalize(&file).unwrap_or(file),
                    range.line_start,
                    range.line_end,
                )
            })
            .collect::<Vec<_>>();
        for (group, kind) in [
            (InputGroup::Implementation, ReferenceKind::Impl),
            (InputGroup::Tests, ReferenceKind::Test),
        ] {
            let site = self.sites.iter().any(|(site_kind, file, line)| {
                *site_kind == kind
                    && ranges
                        .iter()
                        .any(|(path, start, end)| path == file && start <= line && line <= end)
            });
            let anchored =
                self.anchors
                    .iter()
                    .any(|(anchor_kind, file, anchor_start, anchor_end)| {
                        *anchor_kind == kind
                            && ranges.iter().any(|(path, start, end)| {
                                path == file && start <= anchor_end && anchor_start <= end
                            })
                    });
            if site || anchored {
                return group;
            }
        }
        match selector {
            Some(InputSelector::Definition { .. }) => InputGroup::ReferencedDefinitions,
            Some(InputSelector::Requirements { .. }) if all_cited => {
                InputGroup::ReferencedDefinitions
            }
            _ => InputGroup::OtherSources,
        }
    }
}

fn render_detail_sections(
    mut content: String,
    name: &str,
    definition_text: &str,
    kind: DefinitionKind,
    detail_evidence: DetailEvidence<'_>,
    sources: &RenderSources<'_>,
) -> String {
    content.push_str(&shield_badge(
        "evidence",
        detail_evidence.state.label(),
        detail_evidence.state.color(),
    ));
    content.push_str(&format!(
        "\n\n## {}\n\n",
        if kind == DefinitionKind::Example {
            "Example"
        } else {
            "Requirement"
        }
    ));
    for line in crate::redaction::redact_text(definition_text).lines() {
        content.push_str("> ");
        content.push_str(line);
        content.push('\n');
    }

    if !detail_evidence.errors.is_empty() {
        content.push_str(if sources.check_hashes {
            "\n## Validation findings\n\n<pre><code>"
        } else {
            "\n## Rendering diagnostics\n\n<pre><code>"
        });
        content.push_str(&escape_html(&crate::redaction::redact_text(
            &detail_evidence.errors.join("\n\n"),
        )));
        content.push_str("</code></pre>\n");
    }

    let parsed = detail_evidence
        .record
        .and_then(|record| serde_json::from_str::<Value>(record).ok());
    let evidence = parsed.as_ref().and_then(Value::as_object);
    content.push_str("\n## Rationale\n\n");
    match evidence
        .and_then(|evidence| evidence.get("rationale"))
        .and_then(Value::as_str)
    {
        Some(rationale) if !rationale.trim().is_empty() => {
            content.push_str(&literal_rationale_html(rationale.trim()));
        }
        _ => content.push_str("No rationale recorded."),
    }
    if !detail_evidence.fixme_entries.is_empty() {
        content.push_str("\n\n## FIXME references\n\n<pre><code>");
        content.push_str(&escape_html(&detail_evidence.fixme_entries.join("\n")));
        content.push_str("</code></pre>\n");
    }
    content.push_str("\n\n## Inputs\n\n");
    match evidence
        .and_then(|evidence| evidence.get("inputs"))
        .and_then(Value::as_array)
    {
        Some(inputs) if !inputs.is_empty() => {
            let edges = DefinitionEdges::current(name, sources);
            let mut grouped: BTreeMap<InputGroup, Vec<(usize, &Value, InputLocation)>> =
                BTreeMap::new();
            for (index, input) in inputs.iter().enumerate() {
                let location = InputLocation::resolve(input, sources);
                let group = edges.group(
                    sources.root,
                    location.selector.as_ref(),
                    match &location.ranges {
                        Some(Ok(ranges)) => ranges,
                        _ => &[],
                    },
                );
                grouped
                    .entry(group)
                    .or_default()
                    .push((index + 1, input, location));
            }
            for group in InputGroup::ALL {
                let Some(inputs) = grouped.get(&group) else {
                    continue;
                };
                content.push_str(&format!(
                    "<details class=\"habeas-input-group\" open>\n<summary><h3 id=\"{}\" style=\"display: inline\">{}</h3></summary>\n\n",
                    group.id(),
                    group.heading()
                ));
                for (index, input, location) in inputs {
                    render_input(&mut content, *index, input, location, sources);
                }
                content.push_str("</details>\n\n");
            }
        }
        _ => content.push_str("No inputs recorded.\n"),
    }
    if evidence.is_none()
        && let Some(record) = detail_evidence.record
    {
        content.push_str("\n## Unreadable evidence record\n\n");
        push_code_block(&mut content, &crate::redaction::redact_text(record), "json");
    }
    content
}

/// An input's selector and what it currently resolves to.
struct InputLocation {
    selector: Option<InputSelector>,
    resolved: Option<Result<ResolvedInput, String>>,
    ranges: Option<Result<Vec<SourceRange>, String>>,
}

impl InputLocation {
    fn resolve(input: &Value, sources: &RenderSources<'_>) -> Self {
        let selector = InputSelector::from_input(input);
        let resolved = selector
            .as_ref()
            .map(|selector| selector.resolve(sources.root, sources.definitions, sources.outlines));
        let ranges = resolved.as_ref().map(|resolved| match resolved {
            Ok(resolved) => Ok(resolved.ranges.clone()),
            Err(error) => Err(error.clone()),
        });
        Self {
            selector,
            resolved,
            ranges,
        }
    }
}

fn render_input(
    content: &mut String,
    index: usize,
    input: &Value,
    location: &InputLocation,
    sources: &RenderSources<'_>,
) {
    content.push_str(&format!(
        "<details class=\"habeas-input\">\n<summary id=\"habeas-input-{index}\"><strong>Input {index}</strong>"
    ));
    if let Some(selector) = &location.selector {
        let label = match selector {
            InputSelector::Outline { file, item } if item.is_empty() => {
                format!("outline {file} (whole file)")
            }
            InputSelector::Outline { file, item } => format!("outline {file} {item}"),
            InputSelector::Definition { definition } => format!("definition {definition}"),
            InputSelector::Requirements { requirements } => {
                format!("requirements selection {requirements}")
            }
        };
        content.push_str(": <code>");
        content.push_str(&escape_html(&label));
        content.push_str("</code>");
    }
    content.push_str("</summary>\n\n");
    match &location.resolved {
        Some(Ok(resolved)) => {
            if let (Some(InputSelector::Outline { file, item }), Some(node)) =
                (&location.selector, &resolved.node)
            {
                content.push_str(&format!(
                    "- File: <code>{}</code>\n- Selector: <code>{}</code>\n- Kind: <code>{}</code>\n",
                    escape_html(file),
                    escape_html(if item.is_empty() { "(root)" } else { item }),
                    escape_html(&node.kind)
                ));
            }
            for range in &resolved.ranges {
                render_source_location(content, range, sources.source_links);
            }
            content.push('\n');
            if let Some(node) = &resolved.node {
                if sources.check_hashes
                    && input.get("hash").and_then(Value::as_str) != Some(node.hash.as_str())
                {
                    content.push_str(
                        "**The recorded hash no longer matches this source; the input is stale.**\n\n",
                    );
                }
                let file = match &location.selector {
                    Some(InputSelector::Outline { file, .. }) => Some(file.as_str()),
                    _ => None,
                };
                push_code_block(content, &resolved.text.join("\n"), code_language(file));
                content.push_str("\n</details>\n\n");
                return;
            }
        }
        Some(Err(error)) => {
            content.push_str(&format!("Unresolved selector: {}\n\n", escape_html(error)));
        }
        None => {}
    }

    if let Some(lines) = input
        .get("text")
        .and_then(Value::as_array)
        .and_then(|lines| lines.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
    {
        let file = match &location.selector {
            Some(InputSelector::Requirements { .. } | InputSelector::Definition { .. }) => {
                Some("requirements.md")
            }
            _ => None,
        };
        let text = crate::redaction::redact_text(&lines.join("\n")).into_owned();
        push_code_block(content, &text, code_language(file));
    } else {
        let raw = serde_json::to_string_pretty(input).expect("JSON values can be serialized");
        push_code_block(content, &crate::redaction::redact_text(&raw), "json");
    }
    content.push_str("\n</details>\n\n");
}

fn render_source_location(
    content: &mut String,
    range: &SourceRange,
    source_links: Option<&SourceLinks>,
) {
    let location = format!("{}:{}–{}", range.file, range.line_start, range.line_end);
    let url = source_links.and_then(|links| {
        links.input_url(&range.file, range.line_start as u64, range.line_end as u64)
    });
    content.push_str("- ");
    if let Some(name) = &range.name {
        content.push_str("<code>");
        content.push_str(&escape_html(name));
        content.push_str("</code>: ");
    }
    if let Some(url) = url {
        content.push_str("<a href=\"");
        content.push_str(&escape_html(&url));
        content.push_str("\"><code>");
        content.push_str(&escape_html(&location));
        content.push_str("</code></a>\n");
    } else {
        content.push_str("<code>");
        content.push_str(&escape_html(&location));
        content.push_str("</code>\n");
    }
}

fn push_code_block(content: &mut String, text: &str, language: &str) {
    let longest = text
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    content.push_str(&fence);
    content.push_str(language);
    content.push('\n');
    content.push_str(text);
    content.push('\n');
    content.push_str(&fence);
    content.push('\n');
}

fn code_language(file: Option<&str>) -> &'static str {
    match file
        .and_then(|file| Path::new(file).extension())
        .and_then(|extension| extension.to_str())
    {
        Some("rs") => "rust,noplayground",
        Some("md") => "markdown",
        Some("json") => "json",
        Some("toml") => "ini",
        Some("java") => "java",
        Some("js" | "jsx" | "mjs" | "cjs") => "javascript",
        Some("ts" | "tsx" | "mts" | "cts") => "typescript",
        Some("py") => "python",
        _ => "plaintext",
    }
}

fn marker_ranges(content: &str) -> io::Result<Vec<Range<usize>>> {
    let protected = protected_ranges(content);
    let definitions = definition_blocks(content);
    let mut lines = Vec::new();
    let mut position = 0;
    for segment in content.split_inclusive('\n') {
        let end = position + segment.len();
        lines.push((
            position,
            end,
            segment.trim_end_matches('\n').trim_end_matches('\r'),
        ));
        position = end;
    }

    let mut ranges = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let (start, body_start, line) = lines[index];
        let Some((suffix, fence_length)) = colon_fence(line) else {
            index += 1;
            continue;
        };
        if suffix.trim_end() != "{requirements-index}"
            || overlaps_protected(start, body_start, &protected)
            || definitions
                .iter()
                .any(|block| block.start <= start && start < block.end)
        {
            index += 1;
            continue;
        }
        let Some(close) = (index + 1..lines.len()).find(|&candidate| {
            !overlaps_protected(lines[candidate].0, lines[candidate].1, &protected)
                && colon_fence(lines[candidate].2).is_some_and(|(suffix, count)| {
                    count >= fence_length && suffix.trim().is_empty()
                })
        }) else {
            return Err(invalid_index(
                "{requirements-index} is missing a closing colon fence",
            ));
        };
        if !content[body_start..lines[close].0].trim().is_empty() {
            return Err(invalid_index(
                "{requirements-index} must have an empty body",
            ));
        }
        ranges.push(start..lines[close].1);
        index = close + 1;
    }
    Ok(ranges)
}

fn invalid_index(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use mdbook_preprocessor::book::{Book, BookItem, Chapter, SectionNumber};
    use mdbook_preprocessor::config::Config;
    use serde_json::json;
    use tempfile::TempDir;

    use super::{
        DetailEvidence, DetailPlan, EvidenceState, RenderSources, SourceLinks, code_language,
        evidence_edit_path, marker_ranges, render_detail_page,
    };
    use crate::{Definition, DefinitionKind, preprocess_book};

    // {test}`requirements.index.chapter`
    #[test]
    fn marker_accepts_long_fences_and_ignores_examples() {
        let content = "```text\n:::{requirements-index}\n:::\n```\n\n::::{req} example\n:::{requirements-index}\n:::\n::::\n\n::::{requirements-index}\n::::\n";
        let ranges = marker_ranges(content).unwrap();
        assert_eq!(ranges.len(), 1);
        assert_eq!(
            &content[ranges[0].clone()],
            "::::{requirements-index}\n::::\n"
        );
        assert!(marker_ranges(":::{requirements-index}\n").is_err());
        assert!(marker_ranges(":::{requirements-index}\nUnexpected.\n:::").is_err());
        assert!(marker_ranges("::::{requirements-index}\n:::\n").is_err());
        assert!(
            marker_ranges("::{requirements-index}\n::\n")
                .unwrap()
                .is_empty()
        );
        assert!(
            marker_ranges("Inline :::{requirements-index}\n:::\n")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            marker_ranges("::::{requirements-index}\n:::::\n")
                .unwrap()
                .len(),
            1
        );
    }

    // {test}`requirements.test-coverage.index.navigation`
    // {test}`requirements.index.chapter`
    // {test}`requirements.index.state`
    // {test}`requirements.index.navigation`
    // {test}`requirements.index.source_links`
    // {test}`requirements.cli.shared_status_rendering`
    // {test}`requirements.index.detail_format`
    // {test}`requirements.index.invalid_detail`
    // {test}`requirements.test-coverage.index`
    // {test}`requirements.index.detail_pages`
    #[test]
    fn index_shows_evidence_states_and_links_generated_chapters() {
        let temp = TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("md/requirements")).unwrap();
        fs::create_dir_all(temp.path().join("evidence")).unwrap();
        fs::create_dir_all(temp.path().join("src")).unwrap();
        fs::write(temp.path().join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
        let requirements = [
            ("ready", "Ready MUST work."),
            ("pending", "Pending MUST work."),
            ("changed", "Changed MUST work."),
            ("absent", "Absent MUST work."),
            ("uncovered", "Uncovered MUST work."),
        ];
        let mut source = String::from("# Requirements\n\n");
        for (name, body) in requirements {
            source.push_str(&format!(":::{{req}} {name}\n{body}\n:::\n\n"));
        }
        fs::write(temp.path().join("md/requirements/core.md"), &source).unwrap();
        fs::write(
            temp.path().join("src/main.rs"),
            "// {test}`requirements.core.uncovered`\n",
        )
        .unwrap();
        for (name, body, determination) in [
            ("ready", "Ready MUST work.", true),
            ("pending", "Pending MUST work.", false),
            ("changed", "Old requirement.", true),
            ("uncovered", "Uncovered MUST work.", true),
        ] {
            fs::write(
                temp.path()
                    .join(format!("evidence/requirements.core.{name}.json")),
                json!({
                    "requirement": body,
                    "determination": determination,
                    "rationale": "The fixture records the evidence state.",
                    "inputs": []
                })
                .to_string(),
            )
            .unwrap();
        }

        let mut book = Book::new();
        let mut definition_chapter =
            Chapter::new("Requirements", source, "requirements/core.md", Vec::new());
        definition_chapter.number = Some(SectionNumber::new(vec![3]));
        book.push_item(definition_chapter);
        let mut index_chapter = Chapter::new(
            "Requirements index",
            "# Requirements index\n\n:::{requirements-index}\n:::\n".to_owned(),
            "appendix/requirements-index.md",
            Vec::new(),
        );
        index_chapter.number = Some(SectionNumber::new(vec![4]));
        book.push_item(index_chapter);
        crate::evidence::tests::stamp_reference_sets(temp.path());
        preprocess_book(&mut book, temp.path()).unwrap();

        let definition = book.chapters().next().unwrap();
        assert!(definition.content.contains(
            "id=\"habeas-req-requirements.core.ready\" href=\"#habeas-req-requirements.core.ready\""
        ));
        let index = book
            .chapters()
            .find(|chapter| chapter.name == "Requirements index")
            .unwrap();
        assert!(!index.content.contains("{requirements-index}"));
        for (name, state) in [
            ("ready", "Recorded true"),
            ("pending", "Recorded false"),
            ("changed", "Recorded true"),
            ("absent", "Missing"),
            ("uncovered", "Recorded true"),
        ] {
            let link = format!(
                "| [`requirements.core.{name}`](requirements-index/requirements.core.{name}.html)"
            );
            let row = index
                .content
                .lines()
                .find(|line| line.starts_with(&link))
                .unwrap_or_else(|| panic!("missing {link} in:\n{}", index.content));
            assert_eq!(row.split('|').nth(2).unwrap().trim(), state);
        }
        let table = index
            .content
            .lines()
            .skip_while(|line| !line.starts_with("| "))
            .take_while(|line| line.starts_with("| "))
            .collect::<Vec<_>>();
        let pipes = table[0]
            .match_indices('|')
            .map(|(position, _)| position)
            .collect::<Vec<_>>();
        assert_eq!(pipes.len(), 3);
        assert!(table.iter().all(|line| {
            line.match_indices('|')
                .map(|(position, _)| position)
                .collect::<Vec<_>>()
                == pipes
        }));
        for column in 0..2 {
            let widest = table
                .iter()
                .map(|line| line.split('|').nth(column + 1).unwrap().trim().len())
                .max()
                .unwrap();
            assert_eq!(pipes[column + 1] - pipes[column] - 3, widest);
        }
        assert!(definition.sub_items.is_empty());
        assert_eq!(index.sub_items.len(), 6);
        let coverage = index
            .sub_items
            .iter()
            .filter_map(|item| match item {
                BookItem::Chapter(chapter) if chapter.name == "Documented coverage gaps" => {
                    Some(chapter)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(coverage.len(), 1);
        assert_eq!(
            coverage[0].path.as_deref(),
            Some(Path::new("appendix/requirements-index/coverage.md"))
        );
        assert_eq!(coverage[0].parent_names, ["Requirements index"]);
        assert!(
            index
                .content
                .contains("[Documented coverage gaps](requirements-index/coverage.html)")
        );
        let ready = index
            .sub_items
            .iter()
            .find_map(|item| match item {
                BookItem::Chapter(chapter) if chapter.name == "requirements.core.ready" => {
                    Some(chapter)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(
            ready.source_path.as_deref(),
            Some(Path::new("../evidence/requirements.core.ready.json"))
        );
        assert_eq!(
            ready.number.as_deref().map(Vec::as_slice),
            Some(&[4, 2][..])
        );
        assert_eq!(
            ready.path.as_deref(),
            Some(Path::new(
                "appendix/requirements-index/requirements.core.ready.md"
            ))
        );
        assert!(ready.content.contains(
            "[View definition](../../requirements/core.html#habeas-req-requirements.core.ready)"
        ));
        assert!(
            ready
                .content
                .contains("[Requirements index](../requirements-index.html) · [View definition]")
        );
        assert!(
            ready
                .content
                .contains("img.shields.io/badge/evidence-Recorded_true-237346")
        );
        assert!(ready.content.contains("> Ready MUST work."));
        assert!(!ready.content.contains("## Evidence record"));
        let changed = index
            .sub_items
            .iter()
            .find_map(|item| match item {
                BookItem::Chapter(chapter) if chapter.name == "requirements.core.changed" => {
                    Some(chapter)
                }
                _ => None,
            })
            .unwrap();
        assert!(!changed.content.contains("requirement text changed"));
        assert!(changed.content.contains("Recorded true"));
        let absent = index
            .sub_items
            .iter()
            .find_map(|item| match item {
                BookItem::Chapter(chapter) if chapter.name == "requirements.core.absent" => {
                    Some(chapter)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(
            absent.source_path.as_deref(),
            Some(Path::new("requirements/core.md"))
        );
    }

    // {test}`requirements.ci.errors`
    // {test}`requirements.index.invalid_detail`
    #[test]
    fn an_unreadable_record_is_reported_once() {
        let temp = tempfile::tempdir().unwrap();
        // A directory where the record belongs cannot be read as one.
        fs::create_dir_all(temp.path().join("evidence/requirements.ready.json")).unwrap();
        let reading = |reported: Vec<String>| {
            let report = crate::EvidenceReport {
                requirements: 1,
                examples: 0,
                evidence_files: 1,
                errors: reported,
            };
            let loaded =
                super::LoadedDetailEvidence::load(temp.path(), "requirements.ready", &report);
            assert!(loaded.state == EvidenceState::Invalid);
            loaded
                .errors
                .iter()
                .filter(|error| error.contains("cannot read evidence"))
                .count()
        };
        assert_eq!(reading(Vec::new()), 1);
        // Validation already reported it.
        assert_eq!(
            reading(vec![
                "evidence/requirements.ready.json: cannot read evidence: Is a directory".into()
            ]),
            1
        );
    }

    // {test}`requirements.index.rustdocs`
    // {test}`requirements.index.detail_format`
    // {test}`requirements.index.navigation`
    #[test]
    fn detail_pages_rebase_markdown_links_and_images_from_the_definition() {
        use pulldown_cmark::{Event, Parser, Tag};

        let text = r##"Read [**typed**](../../../rustdocs/trust_but_verify/graph/trait.Criterion.html?view=all#associatedtype.Ok "Typed API").

[![diagram](../../assets/diagram.svg?theme=dark#node)](../validation.md#criterion)
[Reference][sdk] and ![Reference diagram][picture].
[Local](#criterion) [Query](?view=all#criterion)
[Spaces](<../../assets/my diagram.svg> "Image title")
[Nested parentheses](../../assets/a(b\)c).svg)
[Web](https://example.test/api?query=1#answer) [Mail](mailto:user@example.test)
[Absolute](/shared/api.html) [Empty]() [Site](//example.test/api)

[sdk]: ../../../rustdocs/trust_but_verify/domain/trait.Domain.html#associatedtype.NodeId "Reference API"
[picture]: <../../assets/picture.svg> "Reference picture"

`[Literal](../../../rustdocs/not-a-link.html)`

```markdown
[Fenced](../../../rustdocs/not-a-link.html)
[unused]: ../../../rustdocs/not-a-link.html
```
"##;
        let definition = Definition {
            path: Path::new("requirements/sdk/graph/agent-harness.md").to_owned(),
            text: text.to_owned(),
            kind: DefinitionKind::Requirement,
        };
        let temp = tempfile::tempdir().unwrap();
        let definitions = BTreeMap::new();
        let outlines = crate::inputs::OutlineCache::default();
        let sources = RenderSources {
            check_hashes: false,
            root: temp.path(),
            definitions: &definitions,
            references: &[],
            source_links: None,
            outlines: &outlines,
        };
        let page = render_detail_page(
            "requirements.agent",
            Path::new("appendix/requirements-index/requirements.agent.md"),
            None,
            &definition,
            DetailEvidence {
                state: EvidenceState::Missing,
                record: None,
                errors: &[],
                fixme_entries: &[],
            },
            &sources,
        );
        let destinations = Parser::new(&page)
            .filter_map(|event| match event {
                Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                    Some(dest_url.into_string())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for expected in [
            "../../rustdocs/trust_but_verify/graph/trait.Criterion.html?view=all#associatedtype.Ok",
            "../../requirements/assets/diagram.svg?theme=dark#node",
            "../../requirements/sdk/validation.md#criterion",
            "../../rustdocs/trust_but_verify/domain/trait.Domain.html#associatedtype.NodeId",
            "../../requirements/assets/picture.svg",
            "../../requirements/sdk/graph/agent-harness.md#criterion",
            "../../requirements/sdk/graph/agent-harness.md?view=all#criterion",
            "../../requirements/assets/my diagram.svg",
            "../../requirements/assets/a(b)c).svg",
            "https://example.test/api?query=1#answer",
            "mailto:user@example.test",
            "/shared/api.html",
            "",
            "//example.test/api",
        ] {
            assert!(
                destinations.iter().any(|actual| actual == expected),
                "{expected}: {destinations:?}"
            );
        }
        assert!(page.contains("\"Typed API\""));
        assert!(page.contains("\"Reference API\""));
        assert!(page.contains("`[Literal](../../../rustdocs/not-a-link.html)`"));
        assert!(page.contains("> [Fenced](../../../rustdocs/not-a-link.html)"));
        assert!(page.contains("> [unused]: ../../../rustdocs/not-a-link.html"));
        assert!(!destinations.iter().any(|url| url.contains("not-a-link")));
        let cli = super::render_cli_detail_page(
            "requirements.agent",
            "requirements/sdk/graph/agent-harness.md",
            text,
            DefinitionKind::Requirement,
            &super::LoadedDetailEvidence::load_record_path(
                temp.path(),
                "evidence/requirements.agent.json",
            ),
            &sources,
        );
        assert!(cli.contains("../../../rustdocs/trust_but_verify/graph/trait.Criterion.html"));
    }

    // {test}`requirements.index.navigation`
    #[test]
    fn detail_pages_link_to_readme_chapters_at_their_index_output() {
        let definition = Definition {
            path: Path::new("requirements/index/README.md").to_owned(),
            text: "See [the import](#import).".into(),
            kind: DefinitionKind::Requirement,
        };
        let temp = tempfile::tempdir().unwrap();
        let page = render_detail_page(
            "requirements.index.ready",
            Path::new("requirements-index/requirements.index.ready.md"),
            None,
            &definition,
            DetailEvidence {
                state: EvidenceState::Missing,
                record: None,
                errors: &[],
                fixme_entries: &[],
            },
            &RenderSources {
                check_hashes: false,
                root: temp.path(),
                definitions: &BTreeMap::new(),
                references: &[],
                source_links: None,
                outlines: &crate::inputs::OutlineCache::default(),
            },
        );
        assert!(page.contains(
            "[View definition](../requirements/index/index.html#habeas-req-requirements.index.ready)"
        ));
        assert!(page.contains("[the import](../requirements/index/index.md#import)"));
    }

    // {test}`requirements.authoring.redaction`
    // {test}`requirements.index.detail_format`
    // {test}`requirements.cli.info`
    #[test]
    fn detail_pages_and_info_display_redacted_source() {
        let token = crate::redaction::tests::github_token();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("md")).unwrap();
        fs::create_dir_all(root.join("evidence")).unwrap();
        fs::write(root.join("book.toml"), "[book]\nsrc = 'md'\n").unwrap();
        fs::write(
            root.join("md/requirements.md"),
            format!(":::{{req}} ready\nTokens such as {token} MUST be hidden.\n:::\n"),
        )
        .unwrap();
        fs::write(
            root.join("src/main.rs"),
            format!("fn main() {{\n    println!(\"{token}\");\n}}\n"),
        )
        .unwrap();
        fs::write(
            root.join("habeas.toml"),
            "version = 1\n[authoring.configs.local]\nbackend = 'ollama'\nmodel = 'm'\napi_key = 'plain ollama key'\n",
        )
        .unwrap();
        let record = json!({
            "requirement": format!("Tokens such as {token} MUST be hidden."),
            "determination": true,
            "rationale": "Checked.",
            "inputs": [
                crate::inputs::outline_input(root, "src/main.rs", "fn[main]").unwrap(),
                crate::inputs::outline_input(root, "habeas.toml", "").unwrap(),
                {"requirements": "requirements.ready", "matches": ["requirements.ready"], "text": [format!("Tokens such as {token} MUST be hidden.")]},
            ]
        });
        fs::write(
            root.join("evidence/requirements.ready.json"),
            record.to_string(),
        )
        .unwrap();
        let definition = Definition {
            path: Path::new("requirements.md").to_path_buf(),
            text: format!("Tokens such as {token} MUST be hidden."),
            kind: DefinitionKind::Requirement,
        };
        let record = record.to_string();
        let page = render_detail_page(
            "requirements.ready",
            Path::new("appendix/requirements-index/requirements.ready.md"),
            None,
            &definition,
            DetailEvidence {
                state: EvidenceState::Valid,
                record: Some(&record),
                errors: &[],
                fixme_entries: &[],
            },
            &RenderSources {
                check_hashes: true,
                root,
                definitions: &BTreeMap::new(),
                references: &[],
                source_links: None,
                outlines: &crate::inputs::OutlineCache::default(),
            },
        );
        let info = crate::commands::info_markdown(root, "requirements.ready").unwrap();
        for page in [page, info] {
            assert!(!page.contains(&token), "{page}");
            assert!(
                page.contains("Tokens such as [REDACTED:GitHub Token] MUST be hidden."),
                "{page}"
            );
            assert!(
                page.contains("    println!(\"[REDACTED:GitHub Token]\");"),
                "{page}"
            );
            assert!(page.contains("api_key = 'plain ollama key'"), "{page}");
        }

        // Validation findings, an unresolved input shown as raw JSON, and an
        // unreadable record are redacted too.
        let unresolved = json!({
            "requirement": "Ready.",
            "determination": true,
            "rationale": "Checked.",
            "inputs": [{"file": "src/gone.rs", "item": "fn[gone]", "hash": token}],
        })
        .to_string();
        let unreadable = format!("{{broken {token}");
        let errors = [format!("evidence/requirements.ready.json: saw {token}")];
        for (record, shown) in [
            (&unresolved, "\"hash\": \"[REDACTED:GitHub Token]\""),
            (&unreadable, "{broken [REDACTED:GitHub Token]"),
        ] {
            let page = render_detail_page(
                "requirements.ready",
                Path::new("appendix/requirements-index/requirements.ready.md"),
                None,
                &definition,
                DetailEvidence {
                    state: EvidenceState::Invalid,
                    record: Some(record),
                    errors: &errors,
                    fixme_entries: &[],
                },
                &RenderSources {
                    check_hashes: true,
                    root,
                    definitions: &BTreeMap::new(),
                    references: &[],
                    source_links: None,
                    outlines: &crate::inputs::OutlineCache::default(),
                },
            );
            assert!(!page.contains(&token), "{page}");
            assert!(page.contains("saw [REDACTED:GitHub Token]"), "{page}");
            assert!(page.contains(shown), "{page}");
        }
    }

    // {test}`requirements.index.detail_format`
    #[test]
    fn detail_page_renders_markdown_and_highlighted_input_sections() {
        let definition = Definition {
            path: Path::new("requirements/core.md").to_path_buf(),
            text: "Ready MUST work.\n\n## Example\n\nUse the CLI.".to_owned(),
            kind: DefinitionKind::Requirement,
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("md")).unwrap();
        fs::write(
            root.join("src/main.rs"),
            "// lead\nfn main() {\n    println!(\"ready\");\n}\n",
        )
        .unwrap();
        fs::write(root.join("md/notes.md"), "```rust\nfn x() {}\n```\n").unwrap();
        fs::write(root.join("book.toml"), "[book]\n").unwrap();
        let record = json!({
            "requirement": "Stale text.",
            "determination": true,
            "rationale": "**Checked** against the source.\n\n- First check\n- Second check",
            "inputs": [
                crate::inputs::outline_input(root, "src/main.rs", "fn[main]").unwrap(),
                crate::inputs::outline_input(root, "md/notes.md", "").unwrap(),
                crate::inputs::outline_input(root, "book.toml", "").unwrap(),
            ]
        })
        .to_string();
        // The page shows the current source, flagging a changed hash.
        fs::write(
            root.join("src/main.rs"),
            "// lead\nfn main() {\n    println!(\"changed\");\n}\n",
        )
        .unwrap();
        let page = render_detail_page(
            "requirements.core.ready",
            Path::new("appendix/requirements-index/requirements.core.ready.md"),
            Some(Path::new("appendix/requirements-index.md")),
            &definition,
            DetailEvidence {
                state: EvidenceState::Valid,
                record: Some(&record),
                errors: &[],
                fixme_entries: &[],
            },
            &RenderSources {
                check_hashes: true,
                root,
                definitions: &BTreeMap::new(),
                references: &[],
                source_links: None,
                outlines: &crate::inputs::OutlineCache::default(),
            },
        );
        assert!(page.contains("img.shields.io/badge/evidence-Valid-237346"));
        assert!(page.contains("## Requirement\n\n> Ready MUST work.\n> \n> ## Example"));
        assert!(page.contains("## Rationale\n\n**Checked** against the source."));
        assert!(page.contains(
            "<summary id=\"habeas-input-1\"><strong>Input 1</strong>: <code>outline src/main.rs fn[main]</code></summary>"
        ));
        assert!(page.contains(
            "- File: <code>src/main.rs</code>\n- Selector: <code>fn[main]</code>\n- Kind: <code>fn</code>\n- <code>src/main.rs:1–4</code>\n"
        ), "{page}");
        assert!(
            page.contains(
                "```rust,noplayground\n// lead\nfn main() {\n    println!(\"changed\");\n}\n```"
            ),
            "{page}"
        );
        assert_eq!(
            page.matches("The recorded hash no longer matches").count(),
            1,
            "{page}"
        );
        assert!(
            page.contains("<code>outline md/notes.md (whole file)</code>"),
            "{page}"
        );
        assert!(page.contains("- Kind: <code>file</code>"), "{page}");
        assert!(
            page.contains("````markdown\n```rust\nfn x() {}\n```\n````"),
            "{page}"
        );
        assert!(page.contains("```ini\n[book]\n```"), "{page}");
        assert!(!page.contains("Stale text."));
    }

    // {test}`requirements.index.detail_format.rationale_html`
    #[test]
    fn detail_rationales_render_html_literally_and_preserve_markdown() {
        use pulldown_cmark::{Event, Parser, html};

        let definition = Definition {
            path: Path::new("requirements/core.md").to_path_buf(),
            text: "Ready.".into(),
            kind: DefinitionKind::Requirement,
        };
        let temp = TempDir::new().unwrap();
        let body = r##"## Checks

**Checked** *carefully*.

- missing at <chapter>:<line>
- outline <file> <selector> (lines <range>)
- mapping <old>=<new>, searches <ids>, and [REDACTED:<kind>]
- [source](https://example.test/source)
- <https://example.test/auto>
- <reviewer@example.test>

<file>

> Quoted <line>.

Inline code: `<code> &amp;`.

```text
<selector> &amp;
```

Entities: &lt;entity&gt; &amp; &#x3c;numeric&#62;.

<span title="**bold** `code` [link](https://example.test/attribute) &amp; &#35;literal">span text</span>

<!-- **comment** -->
"##;
        let cases = [
            body.to_owned(),
            format!("<div>\n{body}</div>"),
            format!("<script>\n{body}</script>"),
            format!("<style>\n{body}</style>"),
            format!("<pre>\n{body}</pre>"),
            format!("<div\n title=\"# Heading **literal**\">\n{body}</div>"),
            format!("{body}\n<!-- unterminated **literal** &amp;"),
        ];
        for rationale in cases {
            let record = json!({
                "determination": true,
                "rationale": rationale,
                "inputs": [],
            })
            .to_string();
            let page = render_detail_page(
                "requirements.core.ready",
                Path::new("requirements-index/requirements.core.ready.md"),
                None,
                &definition,
                DetailEvidence {
                    state: EvidenceState::Valid,
                    record: Some(&record),
                    errors: &[],
                    fixme_entries: &[],
                },
                &RenderSources {
                    check_hashes: false,
                    root: temp.path(),
                    definitions: &BTreeMap::new(),
                    references: &[],
                    source_links: None,
                    outlines: &crate::inputs::OutlineCache::default(),
                },
            );
            let rationale_markdown = page
                .split_once("\n## Rationale\n\n")
                .unwrap()
                .1
                .split_once("\n\n## Inputs\n\n")
                .unwrap()
                .0;
            let events = Parser::new(rationale_markdown).collect::<Vec<_>>();
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, Event::Html(_) | Event::InlineHtml(_))),
                "{rationale_markdown}"
            );
            let text = events
                .iter()
                .filter_map(|event| match event {
                    Event::Text(text) | Event::Code(text) => Some(text.as_ref()),
                    _ => None,
                })
                .collect::<String>();
            for literal in [
                "missing at <chapter>:<line>",
                "outline <file> <selector> (lines <range>)",
                "mapping <old>=<new>, searches <ids>, and [REDACTED:<kind>]",
                "Quoted <line>.",
                "Entities: <entity> & <numeric>.",
                r#"<span title="**bold** `code` [link](https://example.test/attribute) & #literal">"#,
                "<!-- **comment** -->",
            ] {
                assert!(text.contains(literal), "{literal:?} missing from {text:?}");
            }
            if rationale.starts_with("<div\n") {
                assert!(text.contains("title=\"# Heading **literal**\""), "{text}");
            }
            if rationale.contains("unterminated") {
                assert!(text.contains("<!-- unterminated **literal** &"), "{text}");
            }
            let mut rendered = String::new();
            html::push_html(&mut rendered, events.into_iter());
            for formatted in [
                "<h2>Checks</h2>",
                "<strong>Checked</strong> <em>carefully</em>",
                "<ul>",
                "<blockquote>",
                "<p>&lt;file&gt;</p>",
                r#"<a href="https://example.test/source">source</a>"#,
                r#"<a href="https://example.test/auto">https://example.test/auto</a>"#,
                r#"<a href="mailto:reviewer@example.test">reviewer@example.test</a>"#,
                "<code>&lt;code&gt; &amp;amp;</code>",
                "<pre><code class=\"language-text\">&lt;selector&gt; &amp;amp;\n</code></pre>",
            ] {
                assert!(
                    rendered.contains(formatted),
                    "{formatted:?} missing from {rendered}"
                );
            }
            assert!(!rendered.contains("href=\"https://example.test/attribute\""));
        }
    }

    // {test}`requirements.index.source_links`
    #[test]
    fn source_links_use_configured_repository_and_branch() {
        let config: Config = "[output.html]\ngit-repository-url = \"https://github.com/example/project\"\nedit-url-template = \"https://github.com/example/project/edit/release/{path}\"\n"
            .parse()
            .unwrap();
        let links = SourceLinks::from_config(&config).unwrap().unwrap();
        let mut wrapped = Config::default();
        wrapped
            .set(
                "output.habeas.html",
                config
                    .get::<serde_json::Value>("output.html")
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(
            SourceLinks::from_config(&wrapped)
                .unwrap()
                .unwrap()
                .input_url("src/evidence.rs", 26, 37),
            links.input_url("src/evidence.rs", 26, 37)
        );
        assert_eq!(
            links.input_url("src/evidence.rs", 26, 37).as_deref(),
            Some("https://github.com/example/project/blob/release/src/evidence.rs#L26-L37")
        );
        assert_eq!(
            links.input_url("src/a b#c.rs", 1, 1).as_deref(),
            Some("https://github.com/example/project/blob/release/src/a%20b%23c.rs#L1-L1")
        );
        assert!(links.input_url("../outside.rs", 1, 2).is_none());
        assert!(links.input_url("src/main.rs", 0, 2).is_none());
        assert_eq!(
            evidence_edit_path(Path::new("docs/md"), "requirements.core.ready"),
            Path::new("../../evidence/requirements.core.ready.json")
        );

        let definition = Definition {
            path: Path::new("requirements/core.md").to_path_buf(),
            text: "Ready MUST work.".to_owned(),
            kind: DefinitionKind::Requirement,
        };
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("src")).unwrap();
        fs::write(
            temp.path().join("src/evidence.rs"),
            format!(
                "{}pub fn validate_repository() {{\n{}}}\n",
                "\n".repeat(25),
                "    let _ = ();\n".repeat(10)
            ),
        )
        .unwrap();
        let record = json!({
            "rationale": "Checked.",
            "inputs": [crate::inputs::outline_input(temp.path(), "src/evidence.rs", "fn[validate_repository]").unwrap()]
        })
        .to_string();
        let page = render_detail_page(
            "requirements.core.ready",
            Path::new("appendix/requirements-index/requirements.core.ready.md"),
            Some(Path::new("appendix/requirements-index.md")),
            &definition,
            DetailEvidence {
                state: EvidenceState::Valid,
                record: Some(&record),
                errors: &[],
                fixme_entries: &[],
            },
            &RenderSources {
                check_hashes: true,
                root: temp.path(),
                definitions: &BTreeMap::new(),
                references: &[],
                source_links: Some(&links),
                outlines: &crate::inputs::OutlineCache::default(),
            },
        );
        assert!(page.contains(
            "<a href=\"https://github.com/example/project/blob/release/src/evidence.rs#L26-L37\"><code>src/evidence.rs:26–37</code></a>"
        ));

        let other_config: Config = "[output.html]\ngit-repository-url = \"https://github.com/example/project\"\nedit-url-template = \"https://github.com/other/project/edit/main/{path}\"\n"
            .parse()
            .unwrap();
        assert!(SourceLinks::from_config(&other_config).unwrap().is_none());
        let unsafe_config: Config = "[output.html]\ngit-repository-url = \"javascript:alert(1)\"\nedit-url-template = \"javascript:alert(1)/edit/main/{path}\"\n"
            .parse()
            .unwrap();
        assert!(SourceLinks::from_config(&unsafe_config).unwrap().is_none());
    }

    // {test}`requirements.index.detail_format`
    #[test]
    fn common_input_extensions_select_highlighting_languages() {
        for (file, expected) in [
            ("readme.md", "markdown"),
            ("record.json", "json"),
            ("book.toml", "ini"),
            ("Main.java", "java"),
            ("app.js", "javascript"),
            ("app.ts", "typescript"),
            ("script.py", "python"),
            ("notes.txt", "plaintext"),
        ] {
            assert_eq!(code_language(Some(file)), expected, "{file}");
        }
    }

    // {test}`requirements.index.chapter`
    #[test]
    fn repeated_index_markers_fail_with_a_clear_error() {
        let mut book = Book::new();
        for path in ["one.md", "two.md"] {
            book.push_item(Chapter::new(
                "Index",
                ":::{requirements-index}\n:::\n".to_owned(),
                path,
                Vec::new(),
            ));
        }
        let error = preprocess_book(&mut book, Path::new(".")).unwrap_err();
        assert!(error.to_string().contains("only one"));
        let mut book = Book::new();
        book.push_item(Chapter::new(
            "Index",
            ":::{requirements-index}\n:::\n\n:::{requirements-index}\n:::\n".to_owned(),
            "one.md",
            Vec::new(),
        ));
        assert!(
            preprocess_book(&mut book, Path::new("."))
                .unwrap_err()
                .to_string()
                .contains("only one")
        );
    }

    // {test}`requirements.index.path_conflicts`
    #[test]
    fn generated_detail_path_cannot_replace_a_chapter() {
        for with_marker in [false, true] {
            let mut book = Book::new();
            if with_marker {
                book.push_item(Chapter::new(
                    "Index",
                    ":::{requirements-index}\n:::\n".to_owned(),
                    "requirements-index.md",
                    Vec::new(),
                ));
            }
            book.push_item(Chapter::new(
                "Existing",
                String::new(),
                "requirements-index/requirements.ready.md",
                Vec::new(),
            ));
            let definitions = BTreeMap::from([(
                "requirements.ready".to_owned(),
                Definition {
                    path: Path::new("requirements.md").to_path_buf(),
                    text: "Ready MUST work.".to_owned(),
                    kind: DefinitionKind::Requirement,
                },
            )]);
            let error =
                match DetailPlan::find(&book, &definitions, &["requirements.ready".to_owned()]) {
                    Err(error) => error,
                    Ok(_) => panic!("a generated detail page replaced a chapter"),
                };
            assert!(error.to_string().contains("conflicts with a book chapter"));
        }
    }

    // {test}`requirements.index.path_conflicts`
    #[test]
    fn default_index_path_cannot_replace_an_existing_chapter() {
        let mut book = Book::new();
        book.push_item(Chapter::new(
            "Existing",
            "Existing content.".into(),
            "requirements-index.md",
            vec![],
        ));
        let error = preprocess_book(&mut book, Path::new(".")).unwrap_err();
        assert!(error.to_string().contains(
            "generated requirements index requirements-index.md conflicts with a book chapter"
        ));
        assert_eq!(book.items.len(), 1);
        assert_eq!(book.chapters().next().unwrap().content, "Existing content.");
    }

    // {test}`requirements.index.invalid_detail`
    #[test]
    fn invalid_evidence_detail_remains_readable() {
        let definition = Definition {
            path: Path::new("requirements.md").to_path_buf(),
            text: "Ready MUST work.".to_owned(),
            kind: DefinitionKind::Requirement,
        };
        let detail = Path::new("requirements-index/requirements.ready.md");
        let index = Path::new("requirements-index.md");
        let findings = ["evidence/requirements.ready.json: invalid JSON"];
        let page = render_detail_page(
            "requirements.ready",
            detail,
            Some(index),
            &definition,
            DetailEvidence {
                state: EvidenceState::Invalid,
                record: Some("{broken"),
                errors: &findings.map(str::to_owned),
                fixme_entries: &[],
            },
            &RenderSources {
                check_hashes: true,
                root: Path::new("."),
                definitions: &BTreeMap::new(),
                references: &[],
                source_links: None,
                outlines: &crate::inputs::OutlineCache::default(),
            },
        );
        assert!(page.contains("> Ready MUST work."));
        assert!(page.contains("## Validation findings"));
        assert!(page.contains("invalid JSON"));
        assert!(page.contains("No rationale recorded."));
        assert!(page.contains("No inputs recorded."));
        assert!(page.contains("## Unreadable evidence record"));
        assert!(page.contains("```json\n{broken\n```"));

        let missing = render_detail_page(
            "requirements.ready",
            detail,
            Some(index),
            &definition,
            DetailEvidence {
                state: EvidenceState::Missing,
                record: None,
                errors: &[],
                fixme_entries: &[],
            },
            &RenderSources {
                check_hashes: true,
                root: Path::new("."),
                definitions: &BTreeMap::new(),
                references: &[],
                source_links: None,
                outlines: &crate::inputs::OutlineCache::default(),
            },
        );
        assert!(missing.contains("> Ready MUST work."));
        assert!(missing.contains("No rationale recorded."));
        assert!(missing.contains("No inputs recorded."));
        for record in ["{}", r#"{"rationale":"  ","inputs":[]}"#] {
            let page = render_detail_page(
                "requirements.ready",
                detail,
                Some(index),
                &definition,
                DetailEvidence {
                    state: EvidenceState::Invalid,
                    record: Some(record),
                    errors: &findings.map(str::to_owned),
                    fixme_entries: &[],
                },
                &RenderSources {
                    check_hashes: true,
                    root: Path::new("."),
                    definitions: &BTreeMap::new(),
                    references: &[],
                    source_links: None,
                    outlines: &crate::inputs::OutlineCache::default(),
                },
            );
            assert!(page.contains("> Ready MUST work."), "{page}");
            assert!(page.contains("## Validation findings"), "{page}");
            assert!(page.contains("invalid JSON"), "{page}");
            assert!(page.contains("No rationale recorded."), "{page}");
            assert!(page.contains("No inputs recorded."), "{page}");
        }
    }

    // {test}`requirements.index.state`
    #[test]
    // {test}`requirements.cli.shared_status_rendering`
    fn book_records_false_and_fixme_without_auditing_dependencies() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        for dir in ["md", "evidence", "src"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
        let names = [
            "false_clean",
            "false_stale",
            "false_malformed",
            "false_uncovered",
            "fixme_clean",
            "fixme_stale",
        ];
        let mut source = String::new();
        for name in names {
            source.push_str(&format!(":::{{req}} {name}\nThe {name} rule.\n:::\n\n"));
        }
        fs::write(root.join("md/rules.md"), &source).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "// {test}`rules.false_uncovered`\nfn uncovered() {}\n\n// :::{fixme} rules.fixme_clean\n// :github: example/rules#9\n// The gap.\n// :::\nfn gap() {}\n",
        )
        .unwrap();
        let gap = crate::inputs::outline_input(root, "src/lib.rs", "fn[gap]").unwrap();
        for name in names {
            let determination = if name.starts_with("fixme") {
                json!({"FIXME": ["example/rules#9"]})
            } else {
                json!(false)
            };
            let text = if name.ends_with("stale") {
                "An older rule.".to_owned()
            } else {
                format!("The {name} rule.")
            };
            let mut record = json!({
                "requirement": text,
                "determination": determination,
                "rationale": format!("The {name} fixture."),
                "inputs": if name == "fixme_clean" { json!([gap]) } else { json!([]) },
            });
            if name == "false_malformed" {
                record["unexpected"] = json!(true);
            }
            fs::write(
                root.join(format!("evidence/rules.{name}.json")),
                record.to_string(),
            )
            .unwrap();
        }

        let mut book = Book::new();
        book.push_item(Chapter::new("Rules", source, "rules.md", Vec::new()));
        book.push_item(Chapter::new(
            "Index",
            ":::{requirements-index}\n:::\n".to_owned(),
            "requirements-index.md",
            Vec::new(),
        ));
        crate::evidence::tests::stamp_reference_sets(root);
        preprocess_book(&mut book, root).unwrap();
        let index = book
            .chapters()
            .find(|chapter| chapter.name == "Index")
            .unwrap();
        for (name, state) in [
            ("false_clean", "Recorded false"),
            ("false_stale", "Recorded false"),
            ("false_malformed", "Recorded false"),
            ("false_uncovered", "Recorded false"),
            ("fixme_clean", "Recorded FIXME"),
            ("fixme_stale", "Recorded FIXME"),
        ] {
            let link = format!("| [`rules.{name}`](requirements-index/rules.{name}.html)");
            let row = index
                .content
                .lines()
                .find(|line| line.starts_with(&link))
                .unwrap_or_else(|| panic!("missing {link} in:\n{}", index.content));
            assert_eq!(row.split('|').nth(2).unwrap().trim(), state, "{row}");
            let page = index
                .sub_items
                .iter()
                .find_map(|item| match item {
                    BookItem::Chapter(chapter) if chapter.name == format!("rules.{name}") => {
                        Some(chapter)
                    }
                    _ => None,
                })
                .unwrap();
            assert!(page.content.contains(&format!("alt=\"evidence {state}\"")));
            // Rendering does not report repository validation findings.
            assert_eq!(
                page.content.contains("Validation findings"),
                false,
                "{name}: {}",
                page.content
            );
        }
    }

    // {test}`requirements.index.state`
    // {test}`requirements.examples.index`
    // {test}`requirements.cli.shared_status_rendering`
    #[test]
    fn index_and_detail_pages_show_each_example_evidence_state() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        for dir in ["md", "evidence", "src"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
        let body = |name: &str| format!("The {name} case. {{cite}}`rules.ready`");
        let names = ["valid", "pending", "fixme", "changed", "missing"];
        let mut source = ":::{req} ready\nReady.\n:::\n".to_owned();
        for name in names {
            source.push_str(&format!("\n:::{{example}} {name}\n{}\n:::\n", body(name)));
        }
        fs::write(root.join("md/rules.md"), &source).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "// {test}`rules.valid`\nfn valid_case() {}\n\n// :::{fixme} rules.fixme\n// :github: example/rules#7\n// The case is untested.\n// :::\nfn fixme_case() {}\n",
        )
        .unwrap();
        let test_input =
            crate::inputs::outline_input(root, "src/lib.rs", "fn[valid_case]").unwrap();
        let fixme_input =
            crate::inputs::outline_input(root, "src/lib.rs", "fn[fixme_case]").unwrap();
        for (name, determination, text, inputs) in [
            ("valid", json!(true), body("valid"), json!([test_input])),
            ("pending", json!(false), body("pending"), json!([])),
            (
                "fixme",
                json!({"FIXME": ["example/rules#7"]}),
                body("fixme"),
                json!([fixme_input]),
            ),
            (
                "changed",
                json!(true),
                "An older case text.".to_owned(),
                json!([]),
            ),
        ] {
            fs::write(
                root.join(format!("evidence/rules.{name}.json")),
                json!({
                    "example": text,
                    "determination": determination,
                    "rationale": format!("The {name} fixture."),
                    "inputs": inputs,
                })
                .to_string(),
            )
            .unwrap();
        }

        let mut book = Book::new();
        book.push_item(Chapter::new("Rules", source, "rules.md", Vec::new()));
        book.push_item(Chapter::new(
            "Index",
            ":::{requirements-index}\n:::\n".to_owned(),
            "requirements-index.md",
            Vec::new(),
        ));
        crate::evidence::tests::stamp_reference_sets(root);
        preprocess_book(&mut book, root).unwrap();
        let index = book
            .chapters()
            .find(|chapter| chapter.name == "Index")
            .unwrap();
        for (name, state) in [
            ("valid", "Recorded true"),
            ("pending", "Recorded false"),
            ("fixme", "Recorded FIXME"),
            ("changed", "Recorded true"),
            ("missing", "Missing"),
        ] {
            let link =
                format!("| [`rules.{name}`](requirements-index/rules.{name}.html) (example)");
            let row = index
                .content
                .lines()
                .find(|line| line.starts_with(&link))
                .unwrap_or_else(|| panic!("missing {link} in:\n{}", index.content));
            assert_eq!(row.split('|').nth(2).unwrap().trim(), state, "{row}");
            let page = index
                .sub_items
                .iter()
                .find_map(|item| match item {
                    BookItem::Chapter(chapter) if chapter.name == format!("rules.{name}") => {
                        Some(chapter)
                    }
                    _ => None,
                })
                .unwrap();
            assert!(
                page.content.contains(&format!("alt=\"evidence {state}\"")),
                "{name}: {}",
                page.content
            );
        }
    }

    // {test}`requirements.examples.index`
    // {test}`requirements.index.detail_format`
    // {test}`requirements.index.invalid_detail`
    // {test}`requirements.cli.shared_status_rendering`
    #[test]
    fn index_lists_examples_and_links_their_detail_pages() {
        let temp = TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("md")).unwrap();
        fs::create_dir_all(temp.path().join("evidence")).unwrap();
        fs::write(temp.path().join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
        let source = ":::{req} ready\nReady.\n:::\n\n:::{example} pending_long_example\nPending case. {cite}`rules.ready`\n:::\n\n:::{example} missing\nMissing case. {cite}`rules.ready`\n:::\n";
        fs::write(temp.path().join("md/rules.md"), source).unwrap();
        fs::write(
            temp.path().join("evidence/rules.pending_long_example.json"),
            json!({
                "example": "Pending case. {cite}`rules.ready`",
                "determination": false,
                "rationale": "The case still needs a test.",
                "inputs": []
            })
            .to_string(),
        )
        .unwrap();

        let mut book = Book::new();
        book.push_item(Chapter::new(
            "Rules",
            source.to_owned(),
            "rules.md",
            Vec::new(),
        ));
        book.push_item(Chapter::new(
            "Index",
            ":::{requirements-index}\n:::\n".to_owned(),
            "requirements-index.md",
            Vec::new(),
        ));
        preprocess_book(&mut book, temp.path()).unwrap();

        let rules = book.chapters().next().unwrap();
        assert!(rules.content.contains(
            "id=\"habeas-example-rules.pending_long_example\" href=\"#habeas-example-rules.pending_long_example\""
        ));
        let index = book
            .chapters()
            .find(|chapter| chapter.name == "Index")
            .unwrap();
        assert!(
            index
                .content
                .contains("| [`rules.pending_long_example`](requirements-index/rules.pending_long_example.html) (example)")
        );
        assert!(
            index
                .content
                .contains("| [`rules.missing`](requirements-index/rules.missing.html) (example)")
        );
        // The requirement's row is identified as one too.
        assert!(
            index
                .content
                .contains("| [`rules.ready`](requirements-index/rules.ready.html) (requirement)"),
            "{}",
            index.content
        );
        let rows = index
            .content
            .lines()
            .filter(|line| line.starts_with("| "))
            .collect::<Vec<_>>();
        assert!(rows.len() >= 5);
        let boundaries = rows[0]
            .match_indices('|')
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        for row in &rows {
            assert_eq!(
                row.match_indices('|').map(|(i, _)| i).collect::<Vec<_>>(),
                boundaries
            );
        }
        for column in 0..2 {
            let width = rows
                .iter()
                .map(|row| row.split('|').nth(column + 1).unwrap().trim().len())
                .max()
                .unwrap();
            assert_eq!(boundaries[column + 1] - boundaries[column] - 3, width);
        }
        let widest = rows
            .iter()
            .max_by_key(|row| row.split('|').nth(1).unwrap().trim().len())
            .unwrap();
        assert!(widest.contains("pending_long_example") && widest.contains("(example)"));
        let pending_long_example = index
            .sub_items
            .iter()
            .find_map(|item| match item {
                BookItem::Chapter(chapter) if chapter.name == "rules.pending_long_example" => {
                    Some(chapter)
                }
                _ => None,
            })
            .unwrap();
        assert!(
            pending_long_example
                .content
                .contains("## Example\n\n> Pending case.")
        );
        assert!(pending_long_example.content.contains(
            "[View definition](../rules.html#habeas-example-rules.pending_long_example)"
        ));
        assert!(
            pending_long_example
                .content
                .contains("The case still needs a test.")
        );

        let missing = index
            .sub_items
            .iter()
            .find_map(|item| match item {
                BookItem::Chapter(chapter) if chapter.name == "rules.missing" => Some(chapter),
                _ => None,
            })
            .unwrap();
        assert!(missing.content.contains("## Example\n\n> Missing case."));
        assert!(!missing.content.contains("## Validation findings"));
        assert!(missing.content.contains("alt=\"evidence Missing\""));
        assert!(missing.content.contains("No rationale recorded."));
    }

    // {test}`requirements.index.detail_format`
    // {test}`requirements.references.anchors`
    #[test]
    fn detail_inputs_are_grouped_by_current_edges_in_disclosures() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        for dir in ["md", "evidence", "src", "skills"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
        let source = ":::{req} ready\n:impl: skills/ready.md\n:test: skills/test.md\nReady relies on {cite}`rules.base`.\n:::\n\n:::{req} base\nBase.\n:::\n\n:::{example} case\nA case. {test}`rules.ready`\n:::\n\n:::{req} blank\nUncited definition.\n:::\n".to_owned();
        fs::write(root.join("md/rules.md"), &source).unwrap();
        fs::write(root.join("skills/ready.md"), "# Skill\n").unwrap();
        fs::write(root.join("skills/test.md"), "# Test\n").unwrap();
        fs::write(root.join("notes.txt"), "Notes.\n").unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "// {impl}`rules.ready`\nfn run() {}\n\n// {test}`rules.ready`\nfn check() {}\n",
        )
        .unwrap();
        let outline =
            |file: &str, item: &str| crate::inputs::outline_input(root, file, item).unwrap();
        let inputs = json!([
            {"requirements": "rules.ready", "matches": ["rules.ready"], "text": ["ready"]},
            outline("src/lib.rs", "fn[check]"),
            outline("notes.txt", ""),
            {"requirements": "rules.base", "matches": ["rules.base"], "text": ["base"]},
            outline("skills/ready.md", "section[Skill]"),
            {"requirements": "rules.case", "matches": ["rules.case"], "text": ["case"]},
            outline("src/lib.rs", "fn[run]"),
            outline("skills/test.md", ""),
            {"requirements": "rules.b*", "matches": ["rules.base", "rules.blank"], "text": ["mixed citations"]},
        ]);
        fs::write(
            root.join("evidence/rules.ready.json"),
            json!({
                "requirement": "Ready relies on {cite}`rules.base`.",
                "determination": true,
                "rationale": "Checked.",
                "inputs": inputs,
            })
            .to_string(),
        )
        .unwrap();

        let mut book = Book::new();
        book.push_item(Chapter::new("Rules", source, "rules.md", Vec::new()));
        book.push_item(Chapter::new(
            "Index",
            ":::{requirements-index}\n:::\n".into(),
            "requirements-index.md",
            Vec::new(),
        ));
        preprocess_book(&mut book, root).unwrap();
        let page = book
            .chapters()
            .find(|chapter| chapter.name == "rules.ready")
            .unwrap();
        let content = &page.content;
        let position = |needle: &str| {
            content
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{content}"))
        };
        let groups = [
            ("Implementation", [5, 7].as_slice()),
            ("Tests", &[2, 6, 8]),
            ("Referenced definitions", &[4]),
            ("Other sources", &[1, 3, 9]),
        ];
        let starts = groups
            .iter()
            .map(|(heading, _)| position(&format!("style=\"display: inline\">{heading}</h3>")))
            .collect::<Vec<_>>();
        assert!(starts.windows(2).all(|pair| pair[0] < pair[1]), "{content}");
        for (group, (_, inputs)) in groups.iter().enumerate() {
            let end = starts.get(group + 1).copied().unwrap_or(content.len());
            for input in *inputs {
                let at = position(&format!("<summary id=\"habeas-input-{input}\">"));
                assert!(starts[group] < at && at < end, "input {input}:\n{content}");
            }
        }
        assert_eq!(
            content
                .matches("<details class=\"habeas-input-group\" open>")
                .count(),
            4
        );
        assert_eq!(
            content.matches("<details class=\"habeas-input\">").count(),
            9
        );
        assert_eq!(content.matches("</details>").count(), 13);
        assert!(content.contains("<code>requirements selection rules.base</code>"));
        assert!(content.contains("[Requirements index](../requirements-index.html)"));
    }

    // {test}`requirements.index.detail_format`
    // {test}`requirements.definitions.inputs`
    // {test}`requirements.ci.requirements_inputs`
    // {test}`requirements.index.source_links`
    #[test]
    fn detail_page_shows_recorded_text_locations_and_first_matching_group() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        for dir in ["md", "evidence", "src"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("book.toml"), "[book]\nsrc = \"md\"\n").unwrap();
        let source = ":::{req} ready\nReady uses {term}`rules.term`.\n:::\n\n:::{req} base\nBase.\n:::\n\n:::{definition} term\n:phrase: term\n\nA term.\n:::\n".to_owned();
        fs::write(root.join("md/rules.md"), &source).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "// {impl}`rules.ready`\n// {test}`rules.ready`\nfn both() {}\n",
        )
        .unwrap();
        let inputs = json!([
            {"requirements": "rules.*", "matches": ["rules.base", "rules.ready"], "text": ["recorded base", "", "recorded ready"]},
            {"definition": "rules.term", "text": ["recorded term"]},
            {"requirements": "missing.*", "matches": ["missing.x"], "text": ["recorded missing"]},
            crate::inputs::outline_input(root, "src/lib.rs", "fn[both]").unwrap(),
        ]);
        fs::write(
            root.join("evidence/rules.ready.json"),
            json!({
                "requirement": "Ready uses {term}`rules.term`.",
                "determination": true,
                "rationale": "Checked.",
                "inputs": inputs,
            })
            .to_string(),
        )
        .unwrap();

        let mut book = Book::new();
        book.push_item(Chapter::new("Rules", source, "rules.md", Vec::new()));
        book.push_item(Chapter::new(
            "Index",
            ":::{requirements-index}\n:::\n".into(),
            "requirements-index.md",
            Vec::new(),
        ));
        preprocess_book(&mut book, root).unwrap();
        let page = book
            .chapters()
            .find(|chapter| chapter.name == "rules.ready")
            .unwrap();
        let content = &page.content;
        let position = |needle: &str| {
            content
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{content}"))
        };

        // The state badge has alt text naming the state.
        let badge =
            position("<img class=\"habeas-shield\" src=\"https://img.shields.io/badge/evidence-");
        assert!(
            content[badge..].contains("alt=\"evidence Recorded true\""),
            "{content}"
        );

        // A requirements input lists each match's name, file, and inclusive
        // range, then its recorded text.
        let selection = position("<code>requirements selection rules.*</code>");
        let base = position("- <code>rules.base</code>: <code>md/rules.md:5–7</code>\n");
        let ready = position("- <code>rules.ready</code>: <code>md/rules.md:1–3</code>\n");
        let recorded = position("```markdown\nrecorded base\n\nrecorded ready\n```");
        assert!(
            selection < base && base < ready && ready < recorded,
            "{content}"
        );

        // A definition input shows its name, location, and recorded text.
        let definition = position("<code>definition rules.term</code>");
        let location = position("- <code>rules.term</code>: <code>md/rules.md:9–13</code>\n");
        let text = position("```markdown\nrecorded term\n```");
        assert!(definition < location && location < text, "{content}");
        let referenced = position("style=\"display: inline\">Referenced definitions</h3>");
        let other = position("style=\"display: inline\">Other sources</h3>");
        assert!(referenced < definition && definition < other, "{content}");

        // An unresolved selector is reported and its recorded text kept.
        let unresolved = position("Unresolved selector: ");
        let missing = position("```markdown\nrecorded missing\n```");
        assert!(unresolved < missing, "{content}");

        // A source reached by both an implementation and a test edge appears
        // once, in the first group that applies.
        let implementation = position("style=\"display: inline\">Implementation</h3>");
        let both = position("<code>outline src/lib.rs fn[both]</code>");
        assert!(implementation < both, "{content}");
        assert!(
            !content.contains("style=\"display: inline\">Tests</h3>"),
            "{content}"
        );
        assert_eq!(
            content.matches("outline src/lib.rs fn[both]").count(),
            1,
            "{content}"
        );
    }
    // {test}`requirements.index.render_only`
    #[test]
    fn book_does_not_assess_missing_or_malformed_citation_and_site_reviews() {
        let source = format!(
            "// {{cite}}`requirements.rule`\n{}",
            crate::sites::tests::SOURCE
        );
        let chapter = crate::sites::tests::RULE;
        let temp = crate::sites::tests::project(chapter, &source);
        let root = temp.path();
        fs::write(
            root.join("evidence/requirements.rule.json"),
            json!({"determination": true, "rationale": "Recorded assessment."}).to_string(),
        )
        .unwrap();
        let citation = crate::citations::review_path("src/lib.rs", "fn[check_one]");
        let site = crate::sites::review_path("requirements.rule", "src/lib.rs", "fn[check_one]");
        let absent = crate::evidence::validate_repository(root).unwrap();
        assert!(
            absent
                .errors
                .iter()
                .any(|error| error.contains("missing citation review"))
        );
        assert!(
            absent
                .errors
                .iter()
                .any(|error| error.contains("missing site review"))
        );
        let render = || {
            let mut book = Book::new();
            book.push_item(Chapter::new(
                "Rules",
                chapter.into(),
                "requirements.md",
                vec![],
            ));
            preprocess_book(&mut book, root).unwrap();
            let detail = book
                .chapters()
                .find(|chapter| chapter.name == "requirements.rule")
                .unwrap();
            assert!(detail.content.contains("Recorded true"));
            assert!(detail.content.contains("Recorded assessment."));
            for omitted in [
                "Validation findings",
                "missing citation review",
                "missing site review",
                "invalid JSON",
            ] {
                assert!(!detail.content.contains(omitted), "{}", detail.content);
            }
            serde_json::to_value(&book).unwrap()
        };
        let missing = render();
        assert!(!root.join(&citation).exists());
        assert!(!root.join(&site).exists());
        for review in [&citation, &site] {
            let path = root.join(review);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "not JSON").unwrap();
        }
        let malformed = crate::evidence::validate_repository(root).unwrap();
        for review in [&citation, &site] {
            assert!(
                malformed
                    .errors
                    .iter()
                    .any(|error| { error.starts_with(review) && error.contains("invalid JSON") }),
                "{:?}",
                malformed.errors
            );
        }
        assert_eq!(render(), missing);
        for review in [&citation, &site] {
            assert_eq!(fs::read_to_string(root.join(review)).unwrap(), "not JSON");
        }
        assert!(!root.join("target").exists());
    }

    // {test}`requirements.index.render_only`
    // {test}`requirements.index.state`
    // {test}`requirements.index.detail_format`
    #[test]
    fn book_keeps_recorded_assessments_and_displays_current_source_without_hash_checks() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        for dir in ["md", "evidence", "src"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("book.toml"), "[book]\nsrc='md'\n").unwrap();
        let requirements = ":::{req} ready\nA current requirement.\n:::\n";
        fs::write(root.join("md/rules.md"), requirements).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "// {impl}`rules.ready`\nfn work() { let current = 42; }\n",
        )
        .unwrap();
        let record = json!({
            "requirement": "An old requirement.", "determination": true,
            "rationale": "An old assessment.", "format_version": 99,
            "review_version": "unknown version", "dependencies": "not a dependency list",
            "inputs": [{"file": "src/lib.rs", "item": "fn[work]", "hash": "old hash"}]
        });
        let path = root.join("evidence/rules.ready.json");
        fs::write(&path, record.to_string()).unwrap();
        let before = fs::read(&path).unwrap();
        let mut book = Book::new();
        book.push_item(Chapter::new(
            "Rules",
            requirements.into(),
            "rules.md",
            vec![],
        ));
        preprocess_book(&mut book, root).unwrap();
        let detail = book
            .chapters()
            .find(|chapter| chapter.name == "rules.ready")
            .unwrap();
        for text in [
            "Recorded true",
            "A current requirement.",
            "An old assessment.",
            "let current = 42;",
        ] {
            assert!(detail.content.contains(text), "{text}: {}", detail.content);
        }
        for absent in [
            "input is stale",
            "recorded hash no longer matches",
            "Validation findings",
            "invalid evidence format",
        ] {
            assert!(!detail.content.contains(absent), "{absent}");
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(
            !crate::evidence::validate_repository(root)
                .unwrap()
                .errors
                .is_empty()
        );
    }

    // {test}`requirements.index.render_only`
    // {test}`requirements.index.state`
    // {test}`requirements.index.invalid_detail`
    #[test]
    fn stored_records_distinguish_missing_and_unreadable_without_validating_dependencies() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let missing = super::LoadedDetailEvidence::load_record_path(root, "absent.json");
        assert_eq!(missing.state().label(), "Missing");
        for (record, diagnostic) in [
            ("invalid JSON", "invalid JSON"),
            ("{}", "missing determination"),
            ("{\"determination\": 42}", "unreadable determination"),
        ] {
            fs::write(root.join("record.json"), record).unwrap();
            let loaded = super::LoadedDetailEvidence::load_record_path(root, "record.json");
            assert_eq!(loaded.state().label(), "Unreadable");
            assert!(
                loaded
                    .errors()
                    .iter()
                    .any(|error| error.contains(diagnostic))
            );
            assert_eq!(loaded.record.as_deref(), Some(record));
        }
        fs::create_dir(root.join("unreadable.json")).unwrap();
        let unreadable = super::LoadedDetailEvidence::load_record_path(root, "unreadable.json");
        assert_eq!(unreadable.state().label(), "Unreadable");
        assert!(
            unreadable
                .errors()
                .iter()
                .any(|error| error.contains("cannot read evidence"))
        );
    }
    // {test}`requirements.index.invalid_detail`
    // {test}`requirements.index.render_only`
    #[test]
    fn broken_source_inputs_leave_the_recorded_review_and_other_inputs_browsable() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        for dir in ["md", "evidence", "src", "src/directory.rs"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("book.toml"), "[book]\nsrc='md'\n").unwrap();
        let source = ":::{req} ready\nCurrent requirement.\n:::\n";
        fs::write(root.join("md/rules.md"), source).unwrap();
        fs::write(
            root.join("src/good.rs"),
            "fn good() { let visible = 42; }\n",
        )
        .unwrap();
        fs::write(root.join("src/broken.rs"), "fn broken( {").unwrap();
        let inputs = serde_json::json!([
            {"file":"src/missing.rs","item":"fn[missing]","hash":"old"},
            {"file":"src/directory.rs","item":"","hash":"old"},
            {"file":"src/broken.rs","item":"fn[broken]","hash":"old"},
            {"file":"src/good.rs","item":"fn[missing]","hash":"old"},
            {"file":"src/good.rs","item":"fn[good]","hash":"old"}
        ]);
        fs::write(root.join("evidence/rules.ready.json"), serde_json::json!({"determination":true,"rationale":"Recorded rationale survives.","inputs":inputs}).to_string()).unwrap();
        let mut book = Book::new();
        book.push_item(Chapter::new("Rules", source.into(), "rules.md", vec![]));
        preprocess_book(&mut book, root).unwrap();
        let page = book
            .chapters()
            .find(|chapter| chapter.name == "rules.ready")
            .unwrap();
        assert!(page.content.contains("Current requirement."));
        assert!(page.content.contains("Recorded rationale survives."));
        assert!(page.content.contains("let visible = 42;"));
        assert_eq!(page.content.matches("Unresolved selector:").count(), 4);
        for (input, diagnostic) in [
            (1, "src/missing.rs"),
            (2, "src/directory.rs"),
            (3, "syntax error"),
            (4, "no outline node matches"),
        ] {
            let detail = page
                .content
                .split(&format!("id=\"habeas-input-{input}\""))
                .nth(1)
                .unwrap()
                .split("</details>")
                .next()
                .unwrap();
            assert!(detail.contains(diagnostic), "Input {input}: {detail}");
        }
        assert!(!page.content.contains("Validation findings"));
        assert!(!page.content.contains("input is stale"));
    }

    // {test}`requirements.index.state`
    // {test}`requirements.index.invalid_detail`
    // {test}`requirements.index.render_only`
    #[test]
    // {test}`requirements.cli.shared_status_rendering`
    fn unreadable_record_states_reach_the_index_badges_and_rendering_diagnostics() {
        for (record, diagnostic) in [
            (Some("not JSON"), "invalid JSON"),
            (Some("{\"determination\":42}"), "unreadable determination"),
            (None, "cannot read evidence"),
        ] {
            let temp = TempDir::new().unwrap();
            let root = temp.path();
            for dir in ["md", "evidence"] {
                fs::create_dir_all(root.join(dir)).unwrap();
            }
            fs::write(root.join("book.toml"), "[book]\nsrc='md'\n").unwrap();
            let source = ":::{req} ready\nCurrent requirement.\n:::\n";
            fs::write(root.join("md/rules.md"), source).unwrap();
            let path = root.join("evidence/rules.ready.json");
            if let Some(record) = record {
                fs::write(&path, record).unwrap();
            } else {
                fs::create_dir(&path).unwrap();
            }
            let mut book = Book::new();
            book.push_item(Chapter::new("Rules", source.into(), "rules.md", vec![]));
            preprocess_book(&mut book, root).unwrap();
            let index = book
                .chapters()
                .find(|chapter| chapter.name == "Requirements index")
                .unwrap();
            let row = index
                .content
                .lines()
                .find(|line| line.contains("[`rules.ready`]"))
                .unwrap();
            assert_eq!(row.split('|').nth(2).unwrap().trim(), "Unreadable");
            let page = book
                .chapters()
                .find(|chapter| chapter.name == "rules.ready")
                .unwrap();
            assert!(page.content.contains("alt=\"evidence Unreadable\""));
            assert!(page.content.contains("Current requirement."));
            assert!(page.content.contains("## Rendering diagnostics"));
            assert!(page.content.contains(diagnostic));
            assert!(page.content.contains("No rationale recorded."));
            assert!(page.content.contains("No inputs recorded."));
            assert!(!page.content.contains("Validation findings"));
            if record == Some("not JSON") {
                assert!(page.content.contains("```json\nnot JSON\n```"));
            }
        }
    }
}
