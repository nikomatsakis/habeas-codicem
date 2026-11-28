//! Internal parser machinery for [`crate::outline::OutlineContent`].
//! Bundled public language rules live in [`crate::outline::languages`].

mod hash;
#[doc(hidden)]
pub mod language;
pub(crate) use crate::outline::languages;
mod markdown;
pub(crate) mod plain;
#[doc(hidden)]
pub mod profile;
pub(crate) use crate::outline::OutlineError;
pub(crate) use crate::outline::selector;

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use tree_sitter::{Node, Tree};

#[cfg(test)]
use crate::outline::languages::rust::PROFILE as RUST_PROFILE;
use crate::redaction::Redaction;
use hash::Encoder;
#[doc(hidden)]
use profile::profile_for_path;
pub(crate) use profile::{LanguageProvider, Profile};
pub(crate) use selector::{HASH_DIGITS, Label, Segment, SelectorError, parse_selector};

/// One outline node. Line numbers are one-based and inclusive.
#[derive(Clone, Debug)]
// {impl}`requirements.references.outlines`
#[doc(hidden)]
pub struct OutlineNode {
    /// Short outline kind, such as `fn`; empty for the root.
    pub kind: &'static str,
    /// Name parts; `None` for an anonymous node. Most names have one part;
    /// a Rust trait impl has two, the self type and the trait.
    pub name: Option<Vec<String>>,
    pub(crate) name_span: Option<crate::outline::Span>,
    pub(crate) header_span: Option<crate::outline::Span>,
    pub(crate) trailer_span: Option<crate::outline::Span>,
    /// This node's selector segment; empty for the root.
    pub segment: String,
    /// Full selector from the root; empty for the root.
    pub selector: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// First line, including attached siblings and comments belonging here.
    pub line_start: usize,
    /// Last line, including comments belonging here.
    pub line_end: usize,
    /// Line containing the name, or the node's first line when anonymous.
    pub declaration_line: usize,
    /// Byte range of the grammar node itself, without attached siblings; for
    /// a profile with `trailing_comments_outside`, it ends at the node's last
    /// non-comment token.
    pub byte_start: usize,
    pub byte_end: usize,
    /// Start of the item's source including attached grammar siblings.
    pub source_start: usize,
    /// SHA-256 structural hash, lowercase hex.
    pub structural_hash: String,
    /// SHA-256 identity hash, lowercase hex; excludes outline descendants.
    pub identity_hash: String,
}

/// One comment and the outline node it belongs to.
#[derive(Clone, Debug)]
// {impl}`requirements.references.outline_comments`
pub(crate) struct OutlineComment {
    pub byte_start: usize,
    pub byte_end: usize,
    pub line_start: usize,
    pub line_end: usize,
    /// Index of the owning node in [`LegacyOutline::nodes`].
    pub owner: usize,
}

/// A parsed outline.
#[derive(Clone, Debug)]
// {impl}`requirements.references.outlines`
#[doc(hidden)]
pub struct LegacyOutline {
    pub(crate) diagnostic: Option<OutlineError>,
    pub profile: &'static Profile,
    /// Nodes in source pre-order; index 0 is the root.
    pub nodes: Vec<OutlineNode>,
    /// Comments in source order.
    pub(crate) comments: Vec<OutlineComment>,
    pub(crate) annotations: Vec<(usize, std::ops::Range<usize>)>,
}

/// A selector that does not resolve.
#[derive(Clone, Debug, PartialEq, Eq)]
// {cite}`habeas:util`
#[doc(hidden)]
pub enum ResolveError {
    Invalid(SelectorError),
    NotFound(String),
}

impl fmt::Display for ResolveError {
    // {impl}`requirements.references.outline_selectors`
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => error.fmt(formatter),
            Self::NotFound(selector) => write!(formatter, "no outline node matches {selector:?}"),
        }
    }
}

impl std::error::Error for ResolveError {}

/// Parses a source with the profile its path selects. Hashes use the
/// source's redacted text pieces; the outline itself is built from the
/// original source.
// {impl}`requirements.references.outlines`
// {impl}`requirements.authoring.redaction`
#[doc(hidden)]
pub fn parse(path: &std::path::Path, source: &str) -> Result<LegacyOutline, OutlineError> {
    parse_redacted(profile_for_path(path), source, &Redaction::of_text(source))
}

/// Parses a source with a given profile, redacting by `secretshape` rules.
// {impl}`requirements.references.outlines`
// {impl}`requirements.authoring.redaction`
pub(crate) fn parse_with(
    profile: &'static Profile,
    source: &str,
) -> Result<LegacyOutline, OutlineError> {
    parse_redacted(profile, source, &Redaction::of_text(source))
}

/// Parses the original source with a given profile, hashing each text piece
/// that overlaps a redacted region in its redacted form.
// {impl}`requirements.references.structural_hash`
fn parse_redacted(
    profile: &'static Profile,
    source: &str,
    redaction: &Redaction,
) -> Result<LegacyOutline, OutlineError> {
    parse_grammar(profile, profile.language, source, redaction)
}

fn parse_grammar(
    profile: &'static Profile,
    grammar: tree_sitter_language::LanguageFn,
    source: &str,
    redaction: &Redaction,
) -> Result<LegacyOutline, OutlineError> {
    let tree = crate::structural::parse_tree(grammar, source)?;
    let mut outline = outline_tree_redacted(profile, source, redaction, &tree)?;
    merge_diagnostic(&mut outline.diagnostic, &tree, source);
    Ok(outline)
}

// {impl}`requirements.sdk.outlines.language_provider.parsing`
pub(crate) fn outline_tree(
    profile: &'static Profile,
    source: &str,
    tree: &Tree,
) -> Result<LegacyOutline, OutlineError> {
    outline_tree_redacted(profile, source, &Redaction::of_text(source), tree)
}

fn outline_tree_redacted(
    profile: &'static Profile,
    source: &str,
    redaction: &Redaction,
    tree: &Tree,
) -> Result<LegacyOutline, OutlineError> {
    let lines = LineIndex::new(source);
    if profile.name == "plain-text" {
        return Ok(plain_text(profile, source, redaction, &lines, tree));
    }
    if profile.name == "markdown" {
        return markdown::parse(profile, profile.language, source, redaction, &lines, tree);
    }
    Ok(Builder::new(profile, source, redaction, tree).finish(&lines, None))
}

// {impl}`requirements.sdk.outlines.language_provider.recovery`
pub(crate) fn merge_diagnostic(diagnostic: &mut Option<OutlineError>, tree: &Tree, source: &str) {
    if let Some(error) = syntax_diagnostic(tree, |byte| {
        source[..byte].bytes().filter(|b| *b == b'\n').count() + 1
    }) && diagnostic
        .as_ref()
        .is_none_or(|other| error.line <= other.line)
    {
        *diagnostic = Some(error);
    }
}

// {cite}`habeas:util`
fn parse_tree(
    _profile: &'static Profile,
    language: tree_sitter_language::LanguageFn,
    source: &str,
) -> Result<Tree, OutlineError> {
    crate::structural::parse_tree(language, source)
}

/// Reports the first syntax error using the caller's source coordinates.
fn syntax_diagnostic(tree: &Tree, line: impl Fn(usize) -> usize) -> Option<OutlineError> {
    let root = tree.root_node();
    if !root.has_error() {
        return None;
    }
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            return Some(OutlineError {
                line: line(node.start_byte()),
                message: if node.is_missing() {
                    format!("syntax error: missing {}", node.kind())
                } else {
                    "syntax error".to_owned()
                },
            });
        }
        let mut cursor = node.walk();
        let children = node
            .children(&mut cursor)
            .filter(|node| node.has_error() || node.is_missing())
            .collect::<Vec<_>>();
        stack.extend(children.into_iter().rev());
    }
    Some(OutlineError {
        line: line(root.start_byte()),
        message: "syntax error".to_owned(),
    })
}

/// Byte offsets of line starts.
// {cite}`habeas:util`
struct LineIndex {
    starts: Vec<usize>,
    count: usize,
}

impl LineIndex {
    // {cite}`habeas:util`
    fn new(source: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(
            source
                .bytes()
                .enumerate()
                .filter(|(_, byte)| *byte == b'\n')
                .map(|(index, _)| index + 1),
        );
        let count = if source.is_empty() {
            1
        } else if source.ends_with('\n') {
            starts.len() - 1
        } else {
            starts.len()
        };
        Self { starts, count }
    }

    /// One-based line containing a byte offset.
    // {cite}`habeas:util`
    fn line(&self, byte: usize) -> usize {
        self.starts.partition_point(|start| *start <= byte).max(1)
    }

    /// Inclusive line range of a byte range.
    // {cite}`habeas:util`
    fn range(&self, start: usize, end: usize) -> (usize, usize) {
        (
            self.line(start),
            self.line(end.saturating_sub(1).max(start)),
        )
    }
}

/// The plain-text profile: one anonymous `line` node per non-blank line.
// {impl}`requirements.references.outline_selectors`
// {impl}`requirements.sdk.sources.plain-text.attachments`
fn plain_text(
    profile: &'static Profile,
    source: &str,
    redaction: &Redaction,
    lines: &LineIndex,
    tree: &Tree,
) -> LegacyOutline {
    let mut root_hash = Encoder::new();
    let mut nodes = vec![root_node(source, lines, String::new(), String::new())];
    for node in tree.root_node().named_children(&mut tree.walk()) {
        if node.kind() != "line" {
            continue;
        }
        let start = node.start_byte();
        let end = node.end_byte();
        let index = node.start_position().row;
        let redacted = redaction.slice(source, start..end);
        let line = redacted.trim();
        root_hash.kind("line");
        root_hash.words(line);
        root_hash.end();
        let hash = hash::line(line);
        let segment = Segment::base("line", &Label::Hash(hash[..HASH_DIGITS].to_owned()));
        let node = nodes.len();
        nodes[0].children.push(node);
        nodes.push(OutlineNode {
            kind: "line",
            name: None,
            name_span: None,
            header_span: None,
            trailer_span: None,
            selector: segment.clone(),
            segment,
            parent: Some(0),
            children: Vec::new(),
            line_start: index + 1,
            line_end: index + 1,
            declaration_line: index + 1,
            byte_start: start,
            byte_end: end,
            source_start: start,
            structural_hash: hash.clone(),
            identity_hash: hash,
        });
    }
    nodes[0].structural_hash = root_hash.finish();
    nodes[0].identity_hash = Encoder::new().finish();
    LegacyOutline {
        diagnostic: None,
        profile,
        nodes,
        comments: Vec::new(),
        annotations: Vec::new(),
    }
}

/// The root node for the whole file; its segment and selector are empty.
// {cite}`habeas:util`
fn root_node(
    source: &str,
    lines: &LineIndex,
    structural_hash: String,
    identity_hash: String,
) -> OutlineNode {
    OutlineNode {
        kind: "",
        name: None,
        name_span: None,
        header_span: None,
        trailer_span: None,
        segment: String::new(),
        selector: String::new(),
        parent: None,
        children: Vec::new(),
        line_start: 1,
        line_end: lines.count,
        declaration_line: 1,
        byte_start: 0,
        byte_end: source.len(),
        source_start: 0,
        structural_hash,
        identity_hash,
    }
}

// {impl}`requirements.sdk.graph.search.declaration_spans`
fn declaration_spans(
    language: &str,
    node: Node<'_>,
) -> (Option<crate::outline::Span>, Option<crate::outline::Span>) {
    use crate::outline::Span;
    if language != "rust" {
        return (None, None);
    }
    match node.kind() {
        "function_item" | "impl_item" => {
            let Some(body) = node.child_by_field_name("body") else {
                return (None, None);
            };
            let open = body.child(0).filter(|n| n.kind() == "{" && !n.is_missing());
            let close = body
                .child_count()
                .checked_sub(1)
                .and_then(|i| body.child(i))
                .filter(|n| n.kind() == "}" && !n.is_missing());
            (
                open.map(|n| Span::new(node.start_byte(), n.end_byte())),
                close.map(|n| Span::new(n.start_byte(), n.end_byte())),
            )
        }
        "const_item" | "static_item" => {
            let equal = node
                .children(&mut node.walk())
                .find(|n| n.kind() == "=" && !n.is_missing());
            (
                equal.map(|n| Span::new(node.start_byte(), n.end_byte())),
                None,
            )
        }
        _ => (None, None),
    }
}

/// An outline node before hashing and selector assignment.
// {cite}`habeas:util`
struct Draft<'tree> {
    kind: &'static str,
    name: Option<Vec<String>>,
    name_span: Option<crate::outline::Span>,
    parent: Option<usize>,
    core: Node<'tree>,
    attached: Vec<Node<'tree>>,
}

/// A comment before ownership is assigned.
// {cite}`habeas:util`
struct DraftComment {
    byte_start: usize,
    byte_end: usize,
    binds_to_container: bool,
}

/// Walks a grammar tree into outline drafts.
// {cite}`habeas:util`
struct Builder<'tree, 'source> {
    profile: &'static Profile,
    source: &'source str,
    redaction: &'source Redaction,
    drafts: Vec<Draft<'tree>>,
    comments: Vec<DraftComment>,
    annotations: Vec<(usize, std::ops::Range<usize>)>,
    /// Grammar node id of each draft's core and attached siblings.
    owners: HashMap<usize, usize>,
}

impl<'tree, 'source> Builder<'tree, 'source> {
    // {cite}`habeas:util`
    fn new(
        profile: &'static Profile,
        source: &'source str,
        redaction: &'source Redaction,
        tree: &'tree Tree,
    ) -> Self {
        let root = tree.root_node();
        let mut builder = Self {
            profile,
            source,
            redaction,
            drafts: vec![Draft {
                kind: "",
                name: None,
                name_span: None,
                parent: None,
                core: root,
                attached: Vec::new(),
            }],
            comments: Vec::new(),
            annotations: Vec::new(),
            owners: HashMap::from([(root.id(), 0)]),
        };
        builder.walk(root, 0);
        builder
    }

    // {cite}`habeas:util`
    fn is_comment(&self, node: Node<'_>) -> bool {
        (self.profile.is_comment)(node, self.source)
    }

    /// Whether a grammar node maps to an outline node.
    // {cite}`habeas:util`
    fn maps(&self, node: Node<'_>) -> bool {
        !self.is_comment(node) && self.profile.rule(node).is_some()
    }

    // {cite}`habeas:util`
    fn record_comment(&mut self, node: Node<'_>) {
        self.comments.push(DraftComment {
            byte_start: node.start_byte(),
            byte_end: node.end_byte(),
            binds_to_container: (self.profile.comment_binds_to_container)(node, self.source),
        });
    }

    // {cite}`habeas:util`
    // {impl}`requirements.sdk.sources.typescript.attachments.decorators.span`
    fn walk(&mut self, node: Node<'tree>, parent: usize) {
        let mut cursor = node.walk();
        let children = node.children(&mut cursor).collect::<Vec<_>>();
        let mut attached_to = vec![None; children.len()];
        let mut following_item = None;
        for (index, child) in children.iter().copied().enumerate().rev() {
            match (self.profile.attachment_target)(child) {
                Some(language::AttachmentTarget::FollowingItem) => {
                    attached_to[index] = following_item
                }
                Some(language::AttachmentTarget::Parent) => {
                    // The core already includes this annotation in its span and hash.
                    if self.drafts[parent].core == node {
                        self.annotations.push((parent, child.byte_range()));
                    }
                }
                Some(language::AttachmentTarget::SiblingField(field)) => {
                    attached_to[index] = node
                        .child_by_field_name(field)
                        .filter(|owner| self.maps(*owner))
                        .map(|owner| owner.id());
                }
                None if !self.is_comment(child) => {
                    following_item = self.profile.rule(child).map(|_| child.id());
                }
                None => {}
            }
        }
        for (index, child) in children.iter().copied().enumerate() {
            if self.is_comment(child) {
                self.record_comment(child);
                continue;
            }
            if attached_to[index].is_some() {
                // Walk this attachment when its owning draft exists.
                continue;
            }
            if let Some(rule) = self.profile.rule(child) {
                let (name, name_span) = rule
                    .name
                    .resolve(child, self.source)
                    .map(|(parts, range)| (parts, crate::outline::Span::from_range(range)))
                    .unzip();
                let attached = children
                    .iter()
                    .zip(&attached_to)
                    .filter(|(_, target)| **target == Some(child.id()))
                    .map(|(sibling, _)| *sibling)
                    .collect::<Vec<_>>();
                let draft = self.push(rule.kind, name, name_span, parent, child, attached);
                for i in 0..self.drafts[draft].attached.len() {
                    let attachment = self.drafts[draft].attached[i];
                    if !self.is_comment(attachment) {
                        self.walk(attachment, draft);
                    }
                }
                self.walk(child, draft);
            } else {
                // Unmapped grammar nodes are transparent; source in no mapped
                // node belongs to the nearest outline ancestor, ultimately
                // the root.
                self.walk(child, parent);
            }
        }
    }

    // {cite}`habeas:util`
    // {impl}`requirements.sdk.sources.typescript.attachments.decorators.span`
    fn push(
        &mut self,
        kind: &'static str,
        name: Option<Vec<String>>,
        name_span: Option<crate::outline::Span>,
        parent: usize,
        core: Node<'tree>,
        attached: Vec<Node<'tree>>,
    ) -> usize {
        let index = self.drafts.len();
        self.owners.insert(core.id(), index);
        for sibling in &attached {
            if !self.is_comment(*sibling) {
                self.annotations.push((index, sibling.byte_range()));
            }
            self.owners.insert(sibling.id(), index);
        }
        self.drafts.push(Draft {
            kind,
            name,
            name_span,
            parent: Some(parent),
            core,
            attached,
        });
        index
    }

    /// Computes a draft's structural or identity hash.
    // {cite}`habeas:util`
    fn hash(&self, index: usize, identity: bool) -> String {
        let draft = &self.drafts[index];
        let mut encoder = Encoder::new();
        for node in draft.attached.iter().chain([&draft.core]) {
            self.encode(&mut encoder, *node, index, identity);
        }
        encoder.finish()
    }

    // {impl}`requirements.sdk.outlines.attachments.fingerprint`
    fn encode(&self, encoder: &mut Encoder, node: Node<'_>, index: usize, identity: bool) {
        if identity
            && self
                .owners
                .get(&node.id())
                .is_some_and(|owner| *owner != index)
        {
            return;
        }
        if self.is_comment(node) {
            if (self.profile.hashes_comment)(node, self.source) {
                let body = self.piece(node.start_byte(), node.end_byte());
                let (group, prose) = (self.profile.comment_prose)(node, &body);
                encoder.prose(group, &prose);
            }
            return;
        }
        if node.is_named() {
            encoder.kind(node.kind());
        }
        if node.child_count() == 0 {
            encoder.words(&self.piece(node.start_byte(), node.end_byte()));
        } else {
            // Text inside a node that no child token covers, such as TOML
            // string contents, YAML block scalars, or Markdown inline text,
            // is a text piece of its own.
            let mut position = node.start_byte();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if position <= child.start_byte() {
                    encoder.words(&self.piece(position, child.start_byte()));
                }
                self.encode(encoder, child, index, identity);
                position = position.max(child.end_byte());
            }
            if position <= node.end_byte() {
                encoder.words(&self.piece(position, node.end_byte()));
            }
        }
        if node.is_named() {
            encoder.end();
        }
    }

    /// A text piece of the source in its redacted form.
    // {cite}`habeas:util`
    fn piece(&self, start: usize, end: usize) -> std::borrow::Cow<'source, str> {
        self.redaction.slice(self.source, start..end)
    }

    /// Builds the root and outline nodes, linking parents and children, and
    /// assigns hashes, selectors, line ranges including attached siblings,
    /// and comment owners.
    // {impl}`requirements.references.outline_selectors`
    fn finish(self, lines: &LineIndex, diagnostic: Option<OutlineError>) -> LegacyOutline {
        let mut nodes = Vec::with_capacity(self.drafts.len());
        nodes.push(root_node(
            self.source,
            lines,
            self.hash(0, false),
            self.hash(0, true),
        ));
        for (index, draft) in self.drafts.iter().enumerate().skip(1) {
            let identity_hash = self.hash(index, true);
            let label = match &draft.name {
                Some(parts) => Label::Named(parts.clone()),
                None => Label::Hash(identity_hash[..HASH_DIGITS].to_owned()),
            };
            let start = draft
                .attached
                .iter()
                .map(Node::start_byte)
                .chain([draft.core.start_byte()])
                .min()
                .unwrap_or(0);
            let (line_start, _) = lines.range(start, draft.core.end_byte());
            let (_, line_end) = lines.range(draft.core.start_byte(), draft.core.end_byte());
            let parent = draft.parent.unwrap_or(0);
            nodes[parent].children.push(index);
            let (header_span, trailer_span) = declaration_spans(self.profile.name, draft.core);
            nodes.push(OutlineNode {
                header_span,
                trailer_span,
                kind: draft.kind,
                name: draft.name.clone(),
                name_span: draft.name_span,
                segment: Segment::base(draft.kind, &label),
                selector: String::new(),
                parent: Some(parent),
                children: Vec::new(),
                line_start,
                line_end,
                declaration_line: lines.line(
                    draft
                        .name_span
                        .map_or(draft.core.start_byte(), |span| span.start),
                ),
                byte_start: draft.core.start_byte(),
                source_start: start,
                byte_end: if self.profile.trailing_comments_outside {
                    content_end(draft.core)
                } else {
                    draft.core.end_byte()
                },
                structural_hash: self.hash(index, false),
                identity_hash,
            });
        }
        disambiguate(&mut nodes);
        let comments = assign_comments(&mut nodes, self.comments, self.source, lines);
        LegacyOutline {
            diagnostic,
            profile: self.profile,
            nodes,
            comments,
            annotations: self.annotations,
        }
    }
}

/// Adds `#N` to sibling segments that would otherwise be identical, except
/// `line` nodes, and builds full selectors.
// {cite}`habeas:util`
fn disambiguate(nodes: &mut [OutlineNode]) {
    for parent in 0..nodes.len() {
        let mut groups = BTreeMap::<String, Vec<usize>>::new();
        for child in &nodes[parent].children {
            groups
                .entry(nodes[*child].segment.clone())
                .or_default()
                .push(*child);
        }
        for group in groups.values().filter(|group| group.len() > 1) {
            for (ordinal, child) in group.iter().enumerate() {
                if nodes[*child].kind != "line" {
                    nodes[*child].segment = format!("{}#{}", nodes[*child].segment, ordinal + 1);
                }
            }
        }
    }
    for index in 1..nodes.len() {
        let parent = nodes[index].parent.unwrap_or(0);
        nodes[index].selector = if parent == 0 {
            nodes[index].segment.clone()
        } else {
            format!("{}/{}", nodes[parent].selector, nodes[index].segment)
        };
    }
}

/// Groups comments into runs, assigns each run's owner under the comment
/// rules, and widens owners' line ranges to cover their comments.
// {cite}`habeas:util`
fn assign_comments(
    nodes: &mut [OutlineNode],
    mut drafts: Vec<DraftComment>,
    source: &str,
    lines: &LineIndex,
) -> Vec<OutlineComment> {
    drafts.sort_by_key(|comment| comment.byte_start);
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for (index, comment) in drafts.iter().enumerate() {
        let joins = runs.last().and_then(|run| run.last()).is_some_and(|last| {
            let previous = &drafts[*last];
            previous.binds_to_container == comment.binds_to_container
                && !trails_code(source, previous.byte_start)
                && !trails_code(source, comment.byte_start)
                && source
                    .get(previous.byte_end..comment.byte_start)
                    .is_some_and(|gap| gap.trim().is_empty())
                && lines.line(comment.byte_start)
                    <= lines.range(previous.byte_start, previous.byte_end).1 + 1
        });
        if joins {
            runs.last_mut().expect("run exists").push(index);
        } else {
            runs.push(vec![index]);
        }
    }
    let base = nodes
        .iter()
        .map(|node| (node.line_start, node.line_end))
        .collect::<Vec<_>>();
    let mut owners = vec![0; drafts.len()];
    for run in &runs {
        let first = &drafts[run[0]];
        let last = &drafts[*run.last().expect("nonempty run")];
        let (start, _) = lines.range(first.byte_start, first.byte_end);
        let (_, end) = lines.range(last.byte_start, last.byte_end);
        let owner = if trails_code(source, first.byte_start) {
            trailing_owner(nodes, &base, start, first.byte_start)
        } else {
            run_owner(
                nodes,
                (first.byte_start, last.byte_end),
                first.binds_to_container,
            )
        };
        for index in run {
            owners[*index] = owner;
        }
        if owner != 0 {
            nodes[owner].line_start = nodes[owner].line_start.min(start);
            nodes[owner].line_end = nodes[owner].line_end.max(end);
        }
    }
    drafts
        .into_iter()
        .zip(owners)
        .map(|(comment, owner)| {
            let (line_start, line_end) = lines.range(comment.byte_start, comment.byte_end);
            OutlineComment {
                byte_start: comment.byte_start,
                byte_end: comment.byte_end,
                line_start,
                line_end,
                owner,
            }
        })
        .collect()
}

/// Whether a comment follows code on its first line.
// {cite}`habeas:util`
fn trails_code(source: &str, byte: usize) -> bool {
    let line_start = source[..byte].rfind('\n').map_or(0, |index| index + 1);
    !source[line_start..byte].trim().is_empty()
}

/// The owner of a comment that follows code on `line`: the innermost node
/// containing that line, by the line ranges in `base`. When several sibling
/// nodes share the line, the last one starting before the comment wins.
// {cite}`habeas:util`
fn trailing_owner(
    nodes: &[OutlineNode],
    base: &[(usize, usize)],
    line: usize,
    byte: usize,
) -> usize {
    let covers = |index: usize| base[index].0 <= line && line <= base[index].1;
    let mut current = 0;
    loop {
        let next = nodes[current]
            .children
            .iter()
            .copied()
            .rev()
            .find(|child| covers(*child) && nodes[*child].byte_start < byte);
        match next {
            Some(child) => current = child,
            None => return current,
        }
    }
}

/// The end of a node's last non-comment token, so trailing comments that a
/// grammar folds into the node do not count as inside it.
// {cite}`habeas:util`
fn content_end(node: Node<'_>) -> usize {
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
    children
        .iter()
        .rev()
        .find(|child| !child.is_extra())
        .map_or(node.end_byte(), |child| content_end(*child))
}

/// The owner of a comment run spanning `bytes` that does not follow code on
/// its line: the next child starting after it within the smallest node
/// containing it, else that container. A run that binds to its container,
/// such as a Rust inner doc comment, always belongs to the container.
// {cite}`habeas:util`
fn run_owner(nodes: &[OutlineNode], bytes: (usize, usize), binds_to_container: bool) -> usize {
    let mut container = 0;
    while let Some(child) = nodes[container]
        .children
        .iter()
        .copied()
        .find(|child| nodes[*child].byte_start <= bytes.0 && bytes.1 <= nodes[*child].byte_end)
    {
        container = child;
    }
    if binds_to_container {
        return container;
    }
    nodes[container]
        .children
        .iter()
        .copied()
        .find(|child| nodes[*child].byte_start >= bytes.1)
        .unwrap_or(container)
}

impl LegacyOutline {
    /// Resolves a selector to a node index; the empty selector is the root.
    /// A `line` segment resolves to the first line with that content.
    // {impl}`requirements.references.outline_selectors`
    pub fn resolve(&self, selector: &str) -> Result<usize, ResolveError> {
        let segments = parse_selector(selector).map_err(ResolveError::Invalid)?;
        let mut current = 0;
        for segment in segments {
            let wanted = segment.to_string();
            current = self.nodes[current]
                .children
                .iter()
                .copied()
                .find(|child| self.nodes[*child].segment == wanted)
                .ok_or_else(|| ResolveError::NotFound(selector.to_owned()))?;
        }
        Ok(current)
    }

    /// The innermost nodes whose line ranges cover a line: covering nodes
    /// none of whose children cover it. Several siblings can share a line.
    // {impl}`requirements.references.outlines`
    pub fn innermost_at_line(&self, line: usize) -> Vec<usize> {
        let covers = |index: usize| {
            self.nodes[index].line_start <= line && line <= self.nodes[index].line_end
        };
        if !covers(0) {
            return Vec::new();
        }
        let mut found = Vec::new();
        let mut stack = vec![0];
        while let Some(index) = stack.pop() {
            let covering = self.nodes[index]
                .children
                .iter()
                .copied()
                .filter(|child| covers(*child))
                .collect::<Vec<_>>();
            if covering.is_empty() {
                found.push(index);
            } else {
                stack.extend(covering.into_iter().rev());
            }
        }
        found
    }

    /// The owners of comments touching a line.
    // {cite}`habeas:util`
    fn comment_owners_at_line(&self, line: usize) -> Vec<usize> {
        let mut owners = self
            .comments
            .iter()
            .filter(|comment| comment.line_start <= line && line <= comment.line_end)
            .map(|comment| comment.owner)
            .collect::<Vec<_>>();
        owners.dedup();
        owners
    }

    /// The smallest node a line's source belongs to: the owner of a comment
    /// on that line, otherwise the smallest innermost node covering it, and
    /// the root when no other node covers it.
    // {cite}`habeas:util`
    pub fn owner_at_line(&self, line: usize) -> usize {
        if let Some(owner) = self.comment_owners_at_line(line).first() {
            return *owner;
        }
        self.innermost_at_line(line)
            .into_iter()
            .min_by_key(|index| {
                let node = &self.nodes[*index];
                (
                    node.line_end - node.line_start,
                    node.byte_end - node.byte_start,
                )
            })
            .unwrap_or(0)
    }

    /// The innermost nodes for a set of lines, without nodes whose ancestor
    /// is also selected, in source order. With `comments`, a line in a
    /// comment belongs to the comment's owner.
    // {cite}`habeas:util`
    pub fn nodes_for_lines(
        &self,
        lines: impl IntoIterator<Item = usize>,
        comments: bool,
    ) -> Vec<usize> {
        let mut selected = Vec::new();
        for line in lines {
            let owners = if comments {
                self.comment_owners_at_line(line)
            } else {
                Vec::new()
            };
            if owners.is_empty() {
                selected.extend(self.innermost_at_line(line));
            } else {
                selected.extend(owners);
            }
        }
        selected.sort_unstable();
        selected.dedup();
        let chosen = selected.clone();
        selected.retain(|index| {
            let mut ancestor = self.nodes[*index].parent;
            while let Some(parent) = ancestor {
                if chosen.binary_search(&parent).is_ok() {
                    return false;
                }
                ancestor = self.nodes[parent].parent;
            }
            true
        });
        selected
    }

    /// A node's source lines, over its full line range, without line endings.
    // {impl}`requirements.references.outlines`
    pub fn node_lines(&self, source: &str, index: usize) -> Vec<String> {
        let node = &self.nodes[index];
        source
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .skip(node.line_start - 1)
            .take(node.line_end + 1 - node.line_start)
            .map(str::to_owned)
            .collect()
    }
}

#[cfg(test)]
mod markdown_tests;
#[cfg(test)]
mod redaction_tests;
#[cfg(test)]
mod tests;

/// Parse a resolved text snapshot using an explicitly selected provider. The
/// resource may be local, remote, or generated; spans refer to `source`.
// {cite}`habeas:util`
#[doc(hidden)]
pub fn parse_provider(
    provider: &'static dyn LanguageProvider,
    source: &str,
) -> Result<LegacyOutline, OutlineError> {
    parse_grammar(
        provider.profile(),
        provider.grammar(),
        source,
        &Redaction::of_text(source),
    )
}
