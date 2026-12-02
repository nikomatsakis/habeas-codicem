# Source outlines

Use an outline to select a function, requirement, configuration entry, or other
item from a file.
`OutlineData`
identifies the item;
[`OutlineContent`](../../rustdocs/trust_but_verify/outline/struct.OutlineContent.html) loads its
contents and supplies the text and structural fingerprint used in a review.
The filename selects an
[`OutlineLang`](../../rustdocs/trust_but_verify/outline/trait.OutlineLang.html), or the
caller supplies one explicitly.

:::{req} independent
The `trust-but-verify` crate's `outline` module provides language selection,
source outlining, selector resolution, and source structural hashes.
Applications can use these operations directly on files and supplied source
snapshots.
:::

## Identify a file and item

:::{definition} outline
:phrase: source outline

A *source outline* is a tree of selectable items within one source snapshot.
Its root represents the whole file. Each item has a selector, a source span,
and a structural hash. The language determines which source constructs become
items and how they are named and nested.
:::

:::{definition} selector
:phrase: item selector

An *item selector* identifies an item within a
{term}`requirements.sdk.outlines.outline`, such as `mod[auth]/fn[check_token]`.
The empty selector identifies the file root.
`OutlineData` pairs the
selector with the file's path.
:::

:::{req} address_identity
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`OutlineData` identifies a file and an item within it. Its path and selector
alone determine its identity; equivalent addresses compare equally when
reconstructed in another process. Constructing an address performs no file read. `root(path)` selects the whole
file. Both `new(path, selector)` and the `selector` builder validate the selector
and return an error for invalid syntax.
Selectors follow {cite}`requirements.sdk.outlines.selector_syntax`.

```rust,ignore
#[non_exhaustive]
pub struct OutlineData {
    pub path: PathBuf,
    pub selector: String,
}

impl OutlineData {
    pub fn root(path: impl Into<PathBuf>) -> Self;
    pub fn selector(self, selector: String) -> Result<Self, OutlineError>;
    pub fn new(
        path: impl Into<PathBuf>,
        selector: String,
    ) -> Result<Self, OutlineError>;
}
```

Trait implementations

```rust,ignore
impl Clone for OutlineData;
impl Debug for OutlineData;
impl<'de> Deserialize<'de> for OutlineData;
impl PartialEq for OutlineData;
impl Serialize for OutlineData;
impl Eq for OutlineData;
impl Hash for OutlineData;
```
:::

```rust,ignore
let function_id = OutlineData::root("src/auth.rs").selector("mod[auth]/fn[check_token]".into())?;
```

## Parse an outline selector

:::{req} selector_syntax
An outline selector MUST be a `/`-separated path of segments from the file's
root node to an outline node; the empty selector MUST select the root node.
Segments follow {cite}`requirements.sdk.outlines.selector_syntax.named`,
{cite}`requirements.sdk.outlines.selector_syntax.anonymous`, and
{cite}`requirements.sdk.outlines.selector_syntax.ordinals`. Names follow
{cite}`requirements.sdk.outlines.selector_syntax.encoding` and
{cite}`requirements.sdk.outlines.selector_syntax.multipart`. Position independence
follows {cite}`requirements.sdk.outlines.selector_syntax.positions`.
:::

:::{req} selector_syntax.named
A named node's segment MUST be `kind[name]`.
:::

:::{req} selector_syntax.anonymous
An anonymous node's segment MUST be `kind@hash`, where `hash` is the first twelve
hexadecimal digits of its identity hash under
{cite}`requirements.references.structural_hash`.
:::

:::{req} selector_syntax.ordinals
Siblings whose segments would otherwise be identical MUST be disambiguated by
`#N`, their one-based position among those siblings in source order. The exception
for `line` nodes follows {cite}`requirements.sdk.outlines.selector_syntax.lines`.
:::

:::{req} selector_syntax.lines
Identical `line` nodes are interchangeable: a `line` selector MUST resolve when
any line with that content exists in the file.
:::

:::{req} selector_syntax.encoding
In names, `%`, `[`, `]`, `/`, `#`, `@`, and whitespace MUST be percent-encoded as
UTF-8 bytes, so selectors are reversible.
:::

:::{req} selector_syntax.multipart
In a multipart label such as `impl[Thing/Trait]`, `/` separates name parts.
A slash within one part is encoded as `%2F`.
:::

:::{req} selector_syntax.positions
Line numbers MUST NOT form part of a selector.
:::

:::{req} selector_parser
`trust_but_verify::outline::selector::parse_selector` checks syntax without
reading a file and returns the result under
{cite}`requirements.sdk.outlines.parse_selector`. Each `Segment` exposes `kind`,
`label`, and the optional one-based `ordinal` under
{cite}`requirements.sdk.outlines.Segment`.

For `impl[Thing/Trait]/fn[run]#2`, the first label is `Label::Named` with the
decoded parts `Thing` and `Trait`. The second segment has kind `fn`, label
`run`, and ordinal `Some(2)`. `Label::Hash` holds an anonymous item's
`HASH_DIGITS` hexadecimal digits (12), normalized to lowercase. `SelectorError`
carries the offending `selector` and a diagnostic `message`.
:::

:::{req} parse_selector
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Parses the selector into segments in root-to-item order. An empty selector yields an empty vector. Invalid syntax returns a diagnostic.

```rust,ignore
pub fn parse_selector(selector: &str) -> Result<Vec<Segment>, SelectorError>;
```
:::

:::{req} Segment
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Describes one step from a selector’s root. `base` formats the kind and label. The optional one-based ordinal disambiguates siblings with the same base.

```rust,ignore
#[non_exhaustive]
pub struct Segment {
    pub kind: String,
    pub label: Label,
    pub ordinal: Option<usize>,
}

impl Segment {
    pub fn new(kind: String, label: Label) -> Self;
    pub fn ordinal(self, ordinal: usize) -> Self;
    pub fn base(kind: &str, label: &Label) -> String;
}
```

Trait implementations

```rust,ignore
impl Clone for Segment;
impl Debug for Segment;
impl Display for Segment;
impl PartialEq for Segment;
impl Eq for Segment;
```
:::

:::{req} Label
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

A named label carries decoded name parts. An anonymous label carries the hexadecimal identity hash.

```rust,ignore
pub enum Label {
    Named(Vec<String>),
    Hash(String),
}
```

Trait implementations

```rust,ignore
impl Clone for Label;
impl Debug for Label;
impl PartialEq for Label;
impl Eq for Label;
```
:::

:::{req} HASH_DIGITS
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Number of hexadecimal digits in the identity hash of an anonymous selector segment.

```rust,ignore
pub const HASH_DIGITS: usize = 12;
```
:::

:::{req} SelectorError
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Preserves the selector and a diagnostic explaining the syntax error.

```rust,ignore
#[non_exhaustive]
pub struct SelectorError {
    pub selector: String,
    pub message: String,
}

impl SelectorError {
    pub fn new(selector: &str, message: impl Into<String>) -> Self;
}
```

Trait implementations

```rust,ignore
impl Clone for SelectorError;
impl Debug for SelectorError;
impl Display for SelectorError;
impl Error for SelectorError;
impl PartialEq for SelectorError;
impl Eq for SelectorError;
```
:::

## Load outline contents

:::{definition} content
:phrase: outline contents

*Outline contents* are the prepared contents of one selected outline item,
represented by
[`OutlineContent`](../../rustdocs/trust_but_verify/outline/struct.OutlineContent.html).
The value retains its source snapshot and the
language's fingerprinting rules, so its text and fingerprint describe the same
observation.
:::

:::{req} parser
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`OutlineContent` owns the selected contents of a file snapshot. File loading
follows {cite}`requirements.sdk.outlines.outline_file` and
{cite}`requirements.sdk.outlines.parser.from_id`; supplied-text construction
follows {cite}`requirements.sdk.outlines.parser.supplied_source`. Explicit
language selection follows {cite}`requirements.sdk.outlines.additional_languages`.

```rust,ignore
pub struct OutlineContent { /* private fields */ }
```

Trait implementations

```rust,ignore
impl Clone for OutlineContent;
impl Debug for OutlineContent;
impl NodeContents for OutlineContent;
```
:::

:::{req} parser.from_id
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`OutlineContent::from_id` uses the supplied validation cache's file snapshot and
selects the addressed item. It infers the language from the filename under
{cite}`requirements.sdk.outlines.defaults`.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn from_id(
        cache: &ValidationCache<impl Domain>,
        id: &OutlineData,
    ) -> Result<Self, OutlineError>;

    // ...
}
```
:::

```rust,ignore
let cache = ValidationCache::<AppDomain>::new();
let file = OutlineContent::from_path(&cache, "src/auth.rs")?;
let function = OutlineContent::from_id(&cache, &function_id)?;
```

:::{req} parser.supplied_source
A caller that already has a file snapshot can construct its root
`OutlineContent` from the filename and supplied text. This constructor uses
only that text; the filename selects the language under
{cite}`requirements.sdk.outlines.defaults`.

```rust,ignore
impl OutlineContent {
    // ...

    /// Outline supplied text without reading the named file.
    pub fn from_source(
        cache: &ValidationCache<impl Domain>,
        filename: impl AsRef<Path>,
        source: Arc<str>,
    ) -> Result<Self, OutlineError>;

    // ...
}
```
:::

:::{req} errors
`OutlineContent` operations report failures through `OutlineError`. File reads and
selections follow {cite}`requirements.sdk.outlines.errors.file_read` and
{cite}`requirements.sdk.outlines.errors.selection`. Parsing follows
{cite}`requirements.sdk.outlines.language_provider.parsing`,
{cite}`requirements.sdk.outlines.language_provider.parsing.abi`, and
{cite}`requirements.sdk.outlines.language_provider.parsing.failure`; empty input
follows {cite}`requirements.sdk.outlines.language_provider.parsing.empty`.
Recovery and extraction errors follow
{cite}`requirements.sdk.outlines.language_provider.recovery` and
{cite}`requirements.sdk.outlines.language_provider.recovery.extraction_error`.
:::

:::{req} errors.file_read
File-read failures return an error, distinct from successful contents for an
empty file.
:::

:::{req} errors.selection
A malformed selector, a missing item, or an ambiguity not permitted by
{cite}`requirements.sdk.outlines.selector_syntax` returns an error.
:::

:::{req} OutlineError
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Carries a diagnostic and the line reported by the outline operation.

```rust,ignore
#[non_exhaustive]
pub struct OutlineError {
    pub line: usize,
    pub message: String,
}

impl OutlineError {
    pub fn new(line: usize, message: String) -> Self;
}
```

Trait implementations

```rust,ignore
impl Clone for OutlineError;
impl Debug for OutlineError;
impl Display for OutlineError;
impl Error for OutlineError;
impl PartialEq for OutlineError;
impl Eq for OutlineError;
```
:::

## Cache file outlines

:::{req} outline_file
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`OutlineContent::from_path(cache, path)` obtains the file's root outline
through the supplied cache. On the first lookup it reads the file and applies
the default language selection under {cite}`requirements.sdk.outlines.defaults`
and recovery under {cite}`requirements.sdk.outlines.language_provider.recovery`.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn from_path(
        cache: &ValidationCache<impl Domain>,
        path: impl AsRef<Path>,
    ) -> Result<Self, OutlineError>;

    // ...
}
```
:::

:::{req} outline_cache

After the first successful lookup of a path, calls through the same cache or
one of its clones return the retained snapshot without checking the file.
:::

:::{req} outline_cache.fresh

A newly constructed validation cache reads the current file on its first lookup.
:::

:::{req} outline_cache.retry

If the lookup fails, a later call for the same path retries it.
:::

:::{req} outline_file.lifetime

The returned `OutlineContent` and its clones remain usable after the cache
has been dropped. They share the snapshot described in
{cite}`requirements.sdk.outlines.snapshot`.
:::

## Select another item from the same snapshot

:::{req} selection
`OutlineContent::select` resolves a selector from the file's root against the
retained outline. It returns another owned `OutlineContent` for that item,
sharing the original source snapshot and fingerprinting rules. Selection
performs no additional file read and remains usable after the original handle
is dropped. Resolution follows
{cite}`requirements.sdk.outlines.selector_syntax`, including its rule that
identical plain-text lines are interchangeable. Invalid, missing, or ambiguous
selections return an error under {cite}`requirements.sdk.outlines.errors`.
The selected address and original text are available under
{cite}`requirements.sdk.outlines.selection.id` and
{cite}`requirements.sdk.outlines.selection.text`.

```rust,ignore
impl OutlineContent {
    // ...

    /// Select an item from this retained file snapshot.
    pub fn select(&self, selector: &str) -> Result<Self, OutlineError>;

    // ...
}
```
:::

:::{req} selection.id
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`id()` returns the address of the selected item.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn id(&self) -> &OutlineData;

    // ...
}
```
:::

:::{req} selection.text
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`text()` returns the original selected bytes, including attached source, before
redaction.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn text(&self) -> &str;

    // ...
}
```
:::

```rust,ignore
let file = OutlineContent::from_path(cache, "src/auth.rs")?;
let function = file.select("mod[auth]/fn[check_token]")?;
let module = file.select("mod[auth]")?;
```

:::{req} snapshot
An `OutlineContent` retains the source text, outline, and selected language's
fingerprinting scheme describing that same snapshot. Its item spans, selected
text, and structural hashes are derived from those bytes. A cached value keeps
these parts together; later file edits do not change the loaded value.
:::

:::{req} source_spans
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`source_span` returns the original text at a file-relative `Span`, including when
called on a selected item. Redacted access follows
{cite}`requirements.sdk.outlines.source_spans.redacted`. Invalid and empty spans follow
{cite}`requirements.sdk.outlines.source_spans.invalid` and
{cite}`requirements.sdk.outlines.source_spans.empty`.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn source_span(&self, span: Span) -> Option<&str>;

    // ...
}
```
:::

:::{req} source_spans.redacted
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`source_span_redacted` accepts the file-relative coordinates of
{cite}`requirements.sdk.outlines.source_spans` and applies
{cite}`requirements.sdk.sources.redaction` using the whole snapshot. Redacted
span composition follows {cite}`requirements.sdk.outlines.source_spans.composition`.
Invalid and empty spans follow {cite}`requirements.sdk.outlines.source_spans.invalid`
and {cite}`requirements.sdk.outlines.source_spans.empty`.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn source_span_redacted(&self, span: Span) -> Option<Cow<'_, str>>;

    // ...
}
```
:::

:::{req} source_spans.composition
A redacted span containing the first byte of a recognized credential receives
its marker. Each span preserves the line breaks in its portion of the
credential. Joining adjacent redacted spans produces the redacted text of their
union.
:::

:::{req} source_spans.invalid
`source_span` and `source_span_redacted` return `None` for reversed bounds,
out-of-file offsets, or offsets inside a UTF-8 character.
:::

:::{req} source_spans.empty
An empty span at a valid boundary returns empty text from `source_span` and
`source_span_redacted`.
:::

:::{req} language
`OutlineContent::language()` returns the name of the `OutlineLang` that produced
the snapshot. The root and each selected item report the same name. An explicit
provider supplies its own name, including when the filename would select a
different language by default.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn language(&self) -> &str;

    // ...
}
```
:::

## Inspect selectable items

:::{req} items
`OutlineContent::outline` exposes the outline of its whole retained file,
including when the content value selects one item. The outline lists the file
root first, followed by its items in source preorder. Full selectors identify
items and their ancestry under {cite}`requirements.sdk.outlines.selector_syntax`.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn outline(&self) -> &Outline;

    // ...
}
```

The root has an empty selector and covers the entire source snapshot.
:::

:::{req} Span
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`trust_but_verify::outline::Span` locates text by byte offsets from the start
of the original source snapshot, including when a caller selects a nested item.
`start` is inclusive and `end` is exclusive. A valid span satisfies
`start <= end <= source.len()` and both offsets are UTF-8 character boundaries.
For `source: &str`, `&source[span]` yields the same slice as
`&source[span.start..span.end]`, with the same bounds and boundary checks.

```rust,ignore
#[non_exhaustive]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self;
}
```

Trait implementations

```rust,ignore
impl Clone for Span;
impl Copy for Span;
impl Eq for Span;
impl PartialEq for Span;
impl Debug for Span;
impl Index<Span> for str {
    type Output = str;
}
```
:::

:::{req} Outline
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Lists the selectable items from a single parse, including the root for the whole file.
`diagnostic` holds the parsing or provider diagnostic selected under
{cite}`requirements.sdk.outlines.language_provider.recovery.diagnostic` and
{cite}`requirements.sdk.outlines.language_provider.recovery.merge`, or `None` when
neither parsing nor extraction reports a diagnostic.
`Outline::new` initializes it to `None`.

```rust,ignore
#[non_exhaustive]
pub struct Outline {
    pub items: Vec<OutlineItem>,
    pub diagnostic: Option<OutlineError>,
}

impl Outline {
    pub fn new(items: Vec<OutlineItem>) -> Self;
    pub fn with_diagnostic(self, diagnostic: OutlineError) -> Self;
}
```

Trait implementations

```rust,ignore
impl Clone for Outline;
impl Debug for Outline;
```
:::

:::{req} OutlineItem
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`selector` addresses the item and `kind` describes it. `span` locates the whole item under {cite}`requirements.sdk.outlines.Span`.
`name_span` locates the name under {cite}`requirements.sdk.outlines.name_span`.
`structural_hash` identifies the item’s outline-relevant contents. A language supplies the digest excluding descendants with `with_own_hash` when it differs from the structural hash.
`attachments` lists the source constructs assigned to this item under
{cite}`requirements.sdk.outlines.attachments`. `OutlineItem::new` initializes
the list to empty. `with_attachments` sets it to the supplied list.

```rust,ignore
#[non_exhaustive]
pub struct OutlineItem {
    pub selector: String,
    pub kind: String,
    pub span: Span,
    pub name_span: Option<Span>,
    pub header_span: Option<Span>,
    pub trailer_span: Option<Span>,
    pub structural_hash: String,
    pub attachments: Vec<OutlineAttachment>,
    /* private fields */
}

impl OutlineItem {
    pub fn new(
        selector: String,
        kind: String,
        span: Span,
        structural_hash: String,
    ) -> Self;
    pub fn with_name_span(self, span: Span) -> Self;
    pub fn with_header_span(self, span: Span) -> Self;
    pub fn with_trailer_span(self, span: Span) -> Self;
    pub fn with_own_hash(self, hash: String) -> Self;
    pub fn with_attachments(self, attachments: Vec<OutlineAttachment>) -> Self;
}
```

Trait implementations

```rust,ignore
impl Clone for OutlineItem;
impl Debug for OutlineItem;
```
:::

```rust,ignore
let file = OutlineContent::from_path(cache, "src/auth.rs")?;
for item in &file.outline().items {
    println!("{}: {}", item.kind, item.selector);
}
```

:::{req} name_span
A named item's `name_span` is `Some` with the span to highlight for its name
in the original source snapshot. The highlighted text may differ from the
name in the selector. Use `selector` to address the item. The file root and
anonymous items have `name_span` set to `None`. `OutlineItem::new` starts with
`None`. Language providers use `with_name_span` to set the highlight within
the item’s own span.
:::

## Inspect attachments

:::{definition} attachment
:phrase: attachment

An *attachment* is a source construct that an outline language associates
with an outline item. A documentation comment on a Rust function and a
decorator on a Python method are examples.
:::

:::{req} attachments
The outline language assigns each {term}`requirements.sdk.outlines.attachment`
to one owning item, which may be the file root. Each item lists the
attachments it owns.
:::

:::{req} attachments.order
Each item's attachments appear in source order.
:::

:::{req} attachments.empty
An item with no attachments has an empty list. A language may return empty
lists for every item.
:::

:::{req} attachments.span
Each attachment's `span` is a half-open byte range in the original file
snapshot, even when the caller has selected a nested item. Slicing that
snapshot at the span yields the complete source construct, including its
delimiters. Repeated occurrences have their own spans.
:::

:::{req} attachments.item_span
`OutlineItem::span` covers the item and every attachment it owns, including
leading and trailing attachments. Selecting the item returns the contiguous
source slice covered by that span.
:::

:::{req} attachments.comments
The bundled languages report each recognized source comment as `Comment` on
the item that owns it under {cite}`requirements.references.outline_comments`.
Each comment in a run has its own span and the run's owner. Consumers interpret
the comment text.
:::

:::{req} attachments.fingerprint
A language SHOULD include annotations in the owning item's structural hash
because they can affect the declaration's semantics. Each language defines
which attachments contribute to that hash. For example, a language that
includes a permission-checking decorator in a method's hash reflects the
addition of that decorator in both the method's own fingerprint and the
enclosing class's structural hash. The class's own fingerprint excludes
its methods under {cite}`requirements.references.structural_hash`.
:::

:::{req} OutlineAttachment
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`kind` classifies the construct and `span` locates it under
{cite}`requirements.sdk.outlines.attachments.span`. Language providers can
construct an attachment from these two fields.

```rust,ignore
#[non_exhaustive]
pub struct OutlineAttachment {
    pub kind: AttachmentKind,
    pub span: Span,
}

impl OutlineAttachment {
    pub fn new(kind: AttachmentKind, span: Span) -> Self;
}
```

Trait implementations

```rust,ignore
impl Clone for OutlineAttachment;
impl Debug for OutlineAttachment;
```
:::

:::{req} AttachmentKind
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`Comment` covers source comments, including documentation comments.
`Annotation` covers language constructs such as attributes and decorators
that annotate a declaration. Providers use the common kind when it applies
and `Other` with a language-defined name for additional kinds.

```rust,ignore
#[non_exhaustive]
pub enum AttachmentKind {
    Comment,
    Annotation,
    Other(String),
}
```

Trait implementations

```rust,ignore
impl Clone for AttachmentKind;
impl Debug for AttachmentKind;
impl PartialEq for AttachmentKind;
impl Eq for AttachmentKind;
```
:::

## Choose an outline language

:::{definition} language_definition
:phrase: outline language

An *outline language* is a cheaply cloneable implementation of
[`OutlineLang`](../../rustdocs/trust_but_verify/outline/trait.OutlineLang.html).
It supplies a Tree-sitter grammar, claims filename extensions, and defines the
selectable items, their names, and their structural hashes. Each supplied language has its own implementation,
such as `languages::Rust` or `languages::Markdown`.
:::

:::{req} language_provider
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`OutlineLang` is the public interface implemented by every outline language.

```rust,ignore
pub trait OutlineLang: Clone + Send + Sync {
    // ...
}
```
:::

:::{req} language_provider.clone
Clones share the language's already prepared configuration. Cloning performs
no configuration rebuild or copying proportional to the configuration's size.
:::

:::{req} language_provider.name
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`name()` returns the language's name.

```rust,ignore
pub trait OutlineLang: Clone + Send + Sync {
    // ...

    fn name(&self) -> &str;

    // ...
}
```
:::

:::{req} language_provider.extensions
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`extensions()` returns the language's claimed filename extensions, without
leading dots.

```rust,ignore
pub trait OutlineLang: Clone + Send + Sync {
    // ...

    fn extensions(&self) -> &[&str];

    // ...
}
```
:::

:::{req} language_provider.grammar
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Every outline language supplies its Tree-sitter grammar through `grammar()`,
including plain text and external providers.

```rust,ignore
pub trait OutlineLang: Clone + Send + Sync {
    // ...

    fn grammar(&self) -> tree_sitter_language::LanguageFn;

    // ...
}
```
:::

:::{req} language_provider.outline
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`outline()` maps the supplied syntax tree and source into outline items, names,
attachments, and fingerprints using the public types under
{cite}`requirements.sdk.outlines.items`.

```rust,ignore
pub trait OutlineLang: Clone + Send + Sync {
    // ...

    fn outline(
        &self,
        source: &str,
        tree: &tree_sitter::Tree,
    ) -> Result<Outline, OutlineError>;

    // ...
}
```
:::

:::{req} language_provider.expando_char
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`expando_char()` defaults to `$`. Its pattern-parsing semantics are defined by
{cite}`requirements.sdk.outlines.language_provider.metavariables`.

```rust,ignore
pub trait OutlineLang: Clone + Send + Sync {
    // ...

    fn expando_char(&self) -> char { '$' }

    // ...
}
```
:::

The remaining member, `fingerprint_scheme()`, identifies the language's hashing
rules under {cite}`requirements.sdk.outlines.language_provider.fingerprint_scheme`.

:::{req} defaults
The filename-based constructors include Rust, Python, TypeScript, TSX,
Markdown, CSS, TOML, and YAML languages. They select a language under
{cite}`requirements.sdk.outlines.defaults.extensions` and
{cite}`requirements.sdk.outlines.defaults.fallback`.
:::

:::{req} defaults.extensions
The filename-based constructors select a language using each implementation's
claimed filename extensions. The [language chapters](#language-specific-rules)
define those mappings. Matching follows
{cite}`requirements.sdk.outlines.defaults.case_insensitive`.
:::

:::{req} defaults.case_insensitive
Filename-extension matching is case-insensitive.
:::

:::{req} defaults.fallback
A filename without a claimed extension uses the
[plain-text outline](sources/plain-text.md). Its file root and nonblank-line
children follow {cite}`requirements.sdk.sources.plain-text.items`.
:::

:::{req} name_for_path
`languages::name_for_path` returns the name that the SDK's filename-based
constructors would select under {cite}`requirements.sdk.outlines.defaults`.
The lookup uses only the path and works for files that do not exist.

```rust,ignore
pub fn name_for_path(path: &Path) -> &'static str;
```
:::

:::{req} additional_languages
The caller can supply an `OutlineLang` explicitly when loading a file or
outlining supplied text. These constructors use that language regardless of
the filename's extension and return root contents. The value retains that
language's fingerprinting rules under
{cite}`requirements.sdk.outlines.snapshot`.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn from_path_with<L: OutlineLang>(
        cache: &ValidationCache<impl Domain>,
        language: &L,
        path: impl AsRef<Path>,
    ) -> Result<Self, OutlineError>;

    pub fn from_source_with<L: OutlineLang>(
        cache: &ValidationCache<impl Domain>,
        language: &L,
        filename: impl AsRef<Path>,
        source: Arc<str>,
    ) -> Result<Self, OutlineError>;

    // ...
}
```
:::

```rust,ignore
use trust_but_verify::outline::languages::Rust;

let language = Rust::default();
let file = OutlineContent::from_path_with(cache, &language, "generated.txt")?;
let function = file.select("fn[check_token]")?;
```

## Fingerprint and format the selected contents

:::{req} language_provider.fingerprint_scheme
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Each language supplies the scheme identifying its structural-hash rules and
their version. Scheme changes follow
{cite}`requirements.sdk.outlines.language_provider.fingerprint_scheme.version`;
loaded contents follow
{cite}`requirements.sdk.outlines.language_provider.fingerprint_scheme.retention`.
Access to the selected digest follows
{cite}`requirements.sdk.outlines.language_provider.fingerprint_scheme.structural_hash`.

```rust,ignore
pub trait OutlineLang: Clone + Send + Sync {
    // ...

    fn fingerprint_scheme(&self) -> &str;

    // ...
}
```
:::

:::{req} language_provider.fingerprint_scheme.version
A change to the structural-hash rules uses a different scheme. An update
preserving the calculation can retain the scheme.
:::

:::{req} language_provider.fingerprint_scheme.retention
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

Loaded contents retain the scheme used to compute their hashes.
`OutlineContent::fingerprint_scheme()` returns that retained scheme.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn fingerprint_scheme(&self) -> &str;

    // ...
}
```
:::

:::{req} language_provider.fingerprint_scheme.structural_hash
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

`OutlineContent::structural_hash()` returns the selected item's structural
digest from the retained snapshot.

```rust,ignore
impl OutlineContent {
    // ...

    pub fn structural_hash(&self) -> &str;

    // ...
}
```
:::

:::{req} node_contents
`trust_but_verify::outline::OutlineContent` implements
`trust_but_verify::domain::NodeContents`, making it usable directly as
`Domain::NodeContent` under {cite}`requirements.sdk.graph.node_content`.
Its operations follow {cite}`requirements.sdk.outlines.node_contents.fingerprint`
and {cite}`requirements.sdk.outlines.node_contents.format`.
:::

:::{req} node_contents.fingerprint
`fingerprint()` identifies the selected item's own outline-relevant contents
from the retained snapshot under
{cite}`requirements.sdk.graph.node_content.fingerprint`. Apply the language's
fingerprinting rules to the item's own source, excluding its outline descendants
and their attached source. Adding, removing, or editing a child alone preserves
the parent's read fingerprint. Supplied own hashes follow
{cite}`requirements.sdk.outlines.node_contents.own_hash`.
:::

:::{req} node_contents.own_hash
A digest supplied through `with_own_hash` uses the language's structural scheme
with the suffix `:own-v1` for read evidence.
:::

:::{req} node_contents.format
`format()` renders the item's own source from the retained snapshot, omitting
descendant source and redacting recognized credentials under
{cite}`requirements.sdk.sources.redaction` and
{cite}`requirements.sdk.graph.node_content.format`. Original selected text is
available under {cite}`requirements.sdk.outlines.selection.text`.
:::

```rust,ignore
use trust_but_verify::domain::NodeContents;

let contents = OutlineContent::from_id(cache, &function_id)?;
let fingerprint = contents.fingerprint();
let prompt_text = contents.format();
```

HC can include `OutlineContent` in its node-content enum alongside issue data
and other application values. Its `Domain::node_content` loads the source item;
the SDK's tracked read records that returned value's fingerprint.
[Sources and inspection](sources.md#connect-source-items-to-graph-nodes)
explains the source-node mapping.

## Language-specific rules

Each language chapter defines its claimed extensions, selectable items,
selector naming, attachments, and structural-hashing rules:

| Language | Filename extensions | Rules |
| --- | --- | --- |
| Rust | `.rs` | [Rust outlines](sources/rust.md) |
| Python | `.py`, `.pyi` | [Python outlines](sources/python.md) |
| TypeScript and TSX | `.ts`, `.mts`, `.cts`, `.tsx` | [TypeScript and TSX outlines](sources/typescript.md) |
| Markdown | `.md`, `.markdown` | [Markdown outlines](sources/markdown.md) |
| CSS | `.css` | [CSS outlines](sources/css.md) |
| TOML | `.toml` | [TOML outlines](sources/toml.md) |
| YAML | `.yml`, `.yaml` | [YAML outlines](sources/yaml.md) |
| Plain text | Fallback | [Nonblank-line outlines](sources/plain-text.md) |

## Shared parsing and search

:::{req} language_provider.parsing
TBV constructs and runs the parser using the provider's `grammar()`.
:::

:::{req} language_provider.parsing.input
TBV passes the resulting tree and the same source bytes used to parse it to the
provider's `outline()`.
:::

:::{req} language_provider.parsing.syntax_only
Parsing performs no macro expansion or elaboration.
:::

:::{req} language_provider.parsing.abi
An incompatible grammar ABI returns an `OutlineError`.
:::

:::{req} language_provider.parsing.failure
Inability to produce a tree returns an `OutlineError`.
:::

:::{req} language_provider.parsing.empty
A clean empty source remains distinguishable from a failure to produce a tree.
:::

:::{req} language_provider.recovery
TBV passes recovered trees containing `ERROR` or `MISSING` nodes to the provider's
`outline()`.
:::

:::{req} language_provider.recovery.diagnostic
On successful extraction, TBV selects the parsing diagnostic with the lowest
source byte position, using a one-based line number. It combines this diagnostic
with the provider's diagnostic under
{cite}`requirements.sdk.outlines.language_provider.recovery.merge`.
:::

:::{req} language_provider.recovery.merge
If only parsing reports a diagnostic, TBV retains it. If parsing and the provider
both report a diagnostic, TBV keeps the one on the earlier line, with the parsing
diagnostic winning a tie.
:::

:::{req} language_provider.recovery.extraction_error
A provider may return `Err` when it cannot construct a usable outline; TBV
propagates that error.
:::

:::{req} language_provider.recovery.limits
Recovered items do not certify a complete inventory or valid source.
:::

:::{req} language_provider.structural_search
Every outline language supports structural search through TBV's shared
Tree-sitter/ast-grep engine, using the grammar supplied by `grammar()`. Matches
follow {cite}`requirements.sdk.graph.search.StructuralRule`; recovery follows
{cite}`requirements.sdk.outlines.language_provider.structural_search.recovery`.
:::

:::{req} language_provider.structural_search.recovery
Structural search matches against the recovered syntax tree, including when it
contains parse errors. A match does not certify valid source.
:::

:::{req} language_provider.metavariables
`expando_char()` selects the character used to represent ast-grep metavariables
while parsing source patterns. A language may supply a character its grammar
accepts at the start of an identifier. Pattern notation follows
{cite}`requirements.sdk.outlines.language_provider.metavariables.patterns`;
literal dollars and source preservation follow
{cite}`requirements.sdk.outlines.language_provider.metavariables.literals` and
{cite}`requirements.sdk.outlines.language_provider.metavariables.source`.
:::

:::{req} language_provider.metavariables.patterns
Rule authors write `$NAME`, `$$NAME`, `$$$NAME`, `$_`, and `$$$`. TBV adapts these
dollar prefixes to the provider's expando character for pattern parsing.
:::

:::{req} language_provider.metavariables.literals
Pattern adaptation leaves other dollar characters unchanged.
:::

:::{req} language_provider.metavariables.source
Pattern adaptation preserves the searched source and returned offsets.
:::
