# References and Rust items

:::{definition} source_item
:phrase: source item

A node in a project file’s outline, identified by the project-relative path
and an outline selector. For example, `src/auth.rs#fn[check_token]` identifies
a Rust function. The root node represents the whole file. A reference in a
comment belongs to the item that owns the comment under
{cite}`requirements.references.outline_comments`.
:::

:::{req} roles
Project text files MAY use the `{impl}`, `{cite}`, and `{test}` roles with a backtick-delimited full requirement or example name, or with a built-in name under {cite}`requirements.references.builtin_definitions`, and MAY use the `{fixme}` role in fenced form. A reference MAY instead be written in fenced form, `:::{role} name` on one line, a body, and a closing fence, following the fence rules of {cite}`requirements.ci.span` and {cite}`requirements.ci.fence_lengths`; the fenced form is the same edge with attached commentary, and the inline form carries none. In a source comment, fence lines MUST be recognized after removing each line's comment delimiters within one comment run under {cite}`requirements.references.outline_comments`, and a fence that does not close within its comment run MUST be a validation error. Each reference is a directed edge between its source and the named definition. A source is a {term}`requirements.references.source_item` or a requirement or example declaration. The roles MUST mean:

- `{cite}`: the source relies on, supports, or refers to the definition. It is an
  edge from the source to the definition.
- `{impl}`: the source implements part of the definition: it makes a decision,
  performs a check, produces an output, or handles a case that the definition
  specifies. A requirement MAY implement part of another requirement by refining
  one of its obligations. Calling code that implements a definition, or
  producing a result a caller uses to meet it, MUST NOT by itself count as
  implementing it. A check MUST count only if the definition states it, or the
  source could not meet one of the definition's obligations without it; source
  that checks it is consistent with a definition, such as recognizing a form the
  definition specifies in order to decide whether to run other behavior, relies
  on that definition and calls for `{cite}`. A requirement stating a convention
  for every output of a kind, such as every validation error, is implemented by
  the source that carries out the convention as a whole, such as the step that
  collects and reports those outputs.
- `{test}`: the source is designed to verify behavior the definition specifies:
  a test through its scenario and the assertions about that scenario's outcome,
  or a named example through the concrete case it describes.
- `{fixme}`: the source acknowledges a known gap in fulfilling the definition. It
  MUST use the fenced form, and its body MUST describe the gap. The body MAY
  begin with option lines naming issues that track the gap, one per line, in the
  form `:github: <owner>/<repo>#<number>`, such as
  `:github: rust-lang/rust#123`. `github` MUST be the only recognized option.
  A named `{fixme}` MAY appear only in sources outside the book. Validation MUST report
  any other option line, a `:github:` value not in that form, an inline
  `{fixme}`, a `{fixme}` in a requirement or example declaration, and a
  `{fixme}` whose body, without option lines and comment delimiters, is empty.
  An unnamed `{fixme}`, a fence of `:::{fixme}` with no name, MAY appear in any
  project text, including a requirement or example body, to tie that place to
  the issues it names. It MUST have at least one `:github:` option line and MAY
  have a description; it is not a reference edge, acknowledges no gap, and needs
  no evidence input. Its issues are checked under {cite}`requirements.cli.fixme_issues`.

`{impl}`, `{test}`, and `{fixme}` are edges from the definition to the source.
Code implementations are reviewed as part of the definitions they implement or
test. Citation reviews assess cited source items and book passages under
{cite}`requirements.references.citation_review`.

```text
{impl}`requirements.references.roles`
{cite}`requirements.references.roles`
{test}`requirements.references.roles`
```
:::

:::{req} util
Habeas MUST provide the built-in `habeas:util` under
{cite}`requirements.references.builtin_definitions`, with this text:

> Cite this on an item that serves other code, including code outside the
> project such as a library calling a trait implementation it requires, and
> carries out no requirement or example itself: it has no obligations and no
> end-user-observable behavior of its own. A review that reaches it from a root judges what it does
> as part of that root.

Only `{cite}` MAY reference it, inline or fenced, with or without commentary. An
item whose only citations are of `habeas:util` MUST NOT need a citation review
under {cite}`requirements.references.citation_review`. This citation is optional;
helpers need no annotation merely because they serve other code.
:::

:::{req} procedure
:impl: assets/skills/habeas-requirements/SKILL.md
:impl: assets/skills/habeas-bootstrap-requirements/SKILL.md
A {term}`requirements.references.source_item` MUST choose its references under {cite}`requirements.references.roles`
for each candidate definition by this procedure, and MAY carry several:

1. For tests, apply {cite}`requirements.references.coverage.tests` and use
   `{test}` for each definition the test is designed to verify. A helper reached
   from a marked test needs no separate reference.
2. For source items demonstrating a requirement’s structural obligations, follow
   {cite}`requirements.references.structural_markers`. An item that is a site of
   a distributed definition under {cite}`requirements.references.distributed`
   needs no reference to it solely for being a site.
3. Otherwise, if the item should be re-checked or kept in sync when the
   definition changes, it MUST use `{cite}`.

Other source items need no reference. In particular, helpers reached from
implementation roots or tests need no individual annotation or assessment read
merely to account for their existence. Reviewers still inspect relevant helpers
when judging tests under {cite}`requirements.ci.review_criteria`.

A `{fixme}` reference is added independently of this procedure.
:::

:::{req} structural_markers
:impl: assets/skills/habeas-requirements/SKILL.md
:impl: assets/skills/habeas-bootstrap-requirements/SKILL.md
The bundled skills MUST give authors the following guidance. A
{term}`requirements.references.source_item` that demonstrates a stated structural
obligation SHOULD carry an `{impl}` annotation for the requirement. Mark the
roots from which a reviewer can verify the obligation by following calls, types,
and trait implementations. Helpers reachable from those roots need no separate
marker. Authors MAY add a marker when writing the code or when a structural
reviewer recommends it under {cite}`requirements.authoring.structural_prompt`
and {cite}`requirements.authoring.corrections`.
:::

:::{req} discovery
Habeas MUST find the references of {cite}`requirements.references.roles`
in project source files, where {cite}`requirements.references.reference_contexts`
says they count, and MUST fail with the source file and line if a
name has no matching `{req}` or `{example}` definition. In Markdown, escaped
roles and roles in code examples MUST remain literal. Reference discovery MUST scan current files under the project directory, including
new files as soon as they are created. It MUST respect `.gitignore` files in the
project, including nested rules and exceptions, in projects with or without Git.
It MUST skip the project-root `book` and `evidence` directories, `.git` and `target`
at any depth, and paths disallowed by {cite}`requirements.configuration.evidence_paths`.
Evidence snapshots and
generated build output MUST therefore not be counted as source references.
:::

:::{req} reference_contexts
Each supported language profile MUST define where in its files roles count as
references, and SHOULD exclude places that hold code or data rather than prose,
such as string literals. In a file with a language outline under
{cite}`requirements.references.outlines`, inline and fenced roles MUST count
only within comments as its profile defines them, including doc comments; a
role anywhere else, including in a string literal, MUST remain literal. In
Markdown, escaped roles and roles in code examples remain literal under
{cite}`requirements.references.discovery`. In a plain-text file, roles MUST
count anywhere.
:::

:::{req} builtin_definitions
Habeas MUST resolve built-in names of the form `habeas:<name>` alongside project
definitions in every project without a project declaration. Each built-in MUST
specify its permitted reference roles and have fixed text stating its obligations.
Habeas's reference documentation MUST include that text.
:::

:::{req} builtin_definitions.reserved_names
Project definitions MUST NOT use a full name beginning with `habeas:`.
Validation MUST report a project definition that uses the reserved prefix under
{cite}`requirements.ci.identifiers`.
:::

:::{req} builtin_definitions.reference_validation
Validation MUST report a reference that uses a role the built-in does not permit
or violates the built-in's stated form.
:::

:::{req} builtin_definitions.book_badge
A built-in reference displayed under {cite}`requirements.references.book_badges`
MUST render as an unlinked badge whose hover text gives the built-in's full text.
:::

:::{req} builtin_definitions.evidence
Built-ins MUST neither require nor permit definition evidence files.
The missing-evidence check under {cite}`requirements.ci.coverage` MUST exclude
built-ins. References to a built-in remain subject to the per-source citation
review rules under {cite}`requirements.references.citation_review`.
:::

:::{req} builtin_definitions.listings
The requirements index and `habeas status` MUST omit built-ins from their lists
of definitions.
:::

:::{req} citation_review
Every source item outside the book that carries at least one `{cite}` reference
other than a citation of `habeas:util` under {cite}`requirements.references.util`
MUST have a citation review: an assessment of that item's citations, recorded at
`evidence/citations/<file>/<selector>.json`, where `<file>` is the item's
project-relative path, `<selector>` is its outline selector with every `/` and
`%` percent-encoded, and the root node uses `_root`. A fresh review MUST use
{cite}`requirements.authoring.citation_prompt`. A stale reassessment of a prior `true` MUST apply
{cite}`requirements.authoring.stale_reassessment` to the prior rationale for
the item's citations. For citations
of project requirements and examples, the reviewer MUST assess whether the item
should be re-checked or kept in sync when the cited definition changes, and
whether the reference procedure of
{cite}`requirements.references.procedure` calls for `{impl}` or `{test}` instead.
For citations of built-ins, the reviewer MUST check the permitted reference
roles and forms and any citation-review criteria stated in the built-in's fixed
text, using the item's source and commentary. A permitted citation role alone
MUST NOT suffice when the fixed text states additional criteria. Mandatory inputs,
under {cite}`requirements.authoring.mandatory_inputs`, MUST be the item's outline
node, each cited declaration or built-in text, and the citations' commentary. The record MUST contain the item's file and selector,
its citations by role, name, and commentary, `determination`, `rationale`, and
`inputs`, with determinations under {cite}`requirements.ci.outcomes`. Validation
MUST require a current, accepted review for every such item and report stale,
missing, or orphaned reviews; a review MUST become stale when the item's hash,
a cited declaration, or its citations or their commentary change. Authoring with
`--all` MUST include citation reviews, and `habeas author citations:<file>#<selector>`
MUST author the review of the one item it names, under
{cite}`requirements.authoring.refresh`, where omitting `#<selector>`
names the file's root node. A citation in a requirement or example
declaration is reviewed as part of that definition's own assessment instead.
Fenced commentary elsewhere in the book is reviewed under
{cite}`requirements.references.citation_review.book_commentary`.
Storage MAY use the versioned representation under
{cite}`requirements.sdk.habeas.evidence_format`, retaining the same review
information and validation rules.
:::

::::{req} citation_review.book_commentary
A closed `:::{cite} full.name` fence in the book, outside a requirement or
example declaration, opts its explanatory passage into citation review.
A passage needs a review when it contains at least one resolved citation
other than `habeas:util`.

The outermost eligible citation fence identifies the passage. Its opening
citation and citations throughout its body belong to one review, including
citations inside nested commentary containers. References inside nested
requirement or example declarations belong to those declarations' assessments.

The review's subject is the enclosing citation fence's outline node, rather
than the whole chapter. Its inputs include the passage and each cited
declaration or built-in text, with the terminology they use. For project
requirements and examples, the reviewer checks that the passage's claims agree
with and are supported by the cited declarations. Contradicting or unsupported
claims produce a negative assessment. Built-in citations retain their
permitted-role and stated-criteria checks under
{cite}`requirements.references.citation_review`.

These passages use the citation-review storage, freshness checks, selection,
and `author --all` workflow of {cite}`requirements.references.citation_review`.
Their identities follow the existing outline-selector rules. Rendering follows
{cite}`requirements.references.book_badges`. Unfenced book citations retain
their existing behavior.
::::


:::{req} citation_review.book_commentary.display
:impl: md/habeas.css
In authored book chapters, a passage opted into citation review under
{cite}`requirements.references.citation_review.book_commentary` displays its
body as ordinary Markdown prose, with the same left alignment as the
surrounding prose and no opening citation badge or enclosing border.

A small marker in the right gutter identifies the passage's citation-checking
annotations. It does not claim that recorded evidence is current or accepted.
The outermost eligible citation fence has one marker; nested commentary
belongs to its list rather than displaying another marker.

Activating the marker opens the list of resolved citations from the source
passage, including its opening citation, citation-only metadata paragraphs,
and citations within nested commentary. Citations belonging to nested
requirement or example declarations are excluded. Repeated citations appear
once. Project citations link to their declarations; built-in citations retain
their descriptive hover text. The marker is keyboard operable, has an
accessible label, and shows visible keyboard focus. Opening the list does not
hide the passage. Inline citations within explanatory prose retain their
usual rendering.

Rendering does not change the source passage, its discovered references, or
its review inputs. Unfenced citations, citations inside requirement or example
declarations, and utility-only commentary retain their existing rendering.
:::

:::{req} anchors
A `{req}` declaration MAY list `:impl:` and `:test:` options, and an `{example}`
declaration MAY list `:test:` options, immediately after its opening fence and
before its body, one per option line, naming a project file path or
`path#selector` for one outline node under
{cite}`requirements.references.outline_selectors`. Each anchor MUST be an `{impl}` or `{test}` edge, under
{cite}`requirements.references.roles`, from the definition to the anchored file or
node, for files that cannot or should not carry a reference themselves.
Paths MUST follow the path rules in {cite}`requirements.ci.schema`. Option lines
MUST NOT form part of the definition's text for evidence comparison or for
requirements inputs, and MUST NOT render as body text.

For each `:test:` anchor, the harness MUST include the selected file or node's
source text in the initial model request under
{cite}`requirements.authoring.mandatory_inputs` and MUST record that selection
as an evidence input under {cite}`requirements.references.evidence_coverage`,
so changing that source makes the evidence stale.
A `:impl:` anchor alone MUST NOT require an input selecting its source. A path or selector that
does not resolve to a readable, permitted file or node MUST be a validation error naming the
definition and the path; authoring MUST report it before inference. Any other option line in a `{req}` or
`{example}` declaration MUST be a validation error.
:::

:::{req} anchors.guidance
:impl: assets/skills/habeas/SKILL.md
:impl: assets/skills/habeas/references/syntax-details.md
Agents SHOULD NOT anchor a file under {cite}`requirements.references.anchors` when a more precise reference is available, such as a reference attached to the Rust item that implements or tests the definition. Habeas's bundled agent skills MUST give this direction.
:::

:::{req} book_badges
:impl: md/habeas.css
In a book chapter, each valid `{impl}`, `{cite}`, or `{test}` reference, inline
or fenced, renders as a Shields.io static badge image, subject to the
citation-only paragraph exception below and the reviewed-passage display under
{cite}`requirements.references.citation_review.book_commentary.display`.
The badge has meaningful alt text displaying its role and full name, and links
to the badge at the corresponding `{req}` or `{example}` definition. Links
work across chapters, including nested chapters. Apart from the reviewed-passage
exception, a fenced reference renders its badge followed by its body as Markdown.

Inside any prose-bearing colon-fenced section, top-level paragraphs containing
one or more valid inline `{cite}` references and otherwise only whitespace are
omitted from the chapter. This applies to requirements, examples, definitions,
reference fences, and other prose containers, including nested sections.
Requirement and example detail pages still render those citations.
Citations within explanatory prose, lists or blockquotes, unfenced chapter
prose, and references of other roles retain their usual rendering.
Escaped roles, code, raw HTML, and unresolvable references remain literal.
The original declaration, reference discovery, and authoring inputs retain the
citations.

Each fenced `{req}` or `{example}` directive renders with a badge identifying
its kind and full name; text outside a directive remains literal. Declaration
badge navigation follows {cite}`requirements.index.navigation`.
Badge text remains legible regardless of whether its link has been visited.
A badge link shows a visible indicator when it has keyboard focus and may
brighten on hover. Badges may be laid out inline with the surrounding text, a
fenced reference's badge and body may be visually set apart from the surrounding
text as one block, and a built-in's unlinked badge may show a help cursor to
signal its hover text. These badges use the syntax defined by
{cite}`requirements.references.roles`.
:::

:::{req} evidence_coverage
For every `{test}` reference in a project source file, including one in a
requirement or example declaration, the evidence file for the referenced
requirement or example MUST contain an input whose resolved source ranges cover
the reference's file and line. An `{impl}`, `{cite}`, or `{fixme}` reference alone
MUST NOT require an input selecting its source. `{impl}` and `{cite}` sources
remain discoverable through {cite}`requirements.authoring.reference_index`;
`{fixme}` acknowledgments are supplied under
{cite}`requirements.authoring.fixme_inputs` and tracked by
{cite}`requirements.ci.reference_set`. Habeas MUST report every uncovered
reference requiring coverage with its role, full name, source file, and line
number.
:::

:::{req} rust_item_coverage
Rust functions, methods, structs, enums, and unions need no annotation or recorded
assessment read merely to account for their existence. A missing annotation or
recorded read produces no warning or validation error solely because the item
exists.

`habeas status` and `habeas author` do not report unreferenced-item counts or
warnings, and do not inspect evidence-file Git history to decide whether source
items have been read.

This does not waive the reference-role obligations of
{cite}`requirements.references.procedure`, the annotation requirements for tests
and Cargo examples under {cite}`requirements.references.coverage.tests` and
{cite}`requirements.references.coverage.examples`, or execution-coverage policy
under {cite}`requirements.test-coverage.check.functions` and
{cite}`requirements.test-coverage.check.exceptions`. Actual assessment reads
remain dependencies checked for freshness under
{cite}`requirements.ci.outline_inputs`.
:::

:::{req} rust_item_coverage.parsing
Repository validation parses every first-party Rust source file: every `.rs`
file among the sources reference discovery considers under
{cite}`requirements.references.discovery`, except those under the project-root
`vendor` directory. It reports a Rust parse failure rather than silently
skipping the file.
:::

:::{definition} test_source_item
:phrase: test source item

A {term}`requirements.references.source_item` recognized as a test by Habeas.
In first-party Rust sources under {cite}`requirements.references.rust_item_coverage.parsing`,
this is a function with `#[test]` or an attribute whose path ends in `test`,
such as `#[tokio::test]`. This includes functions in Cargo integration-test targets.
:::

:::{req} coverage.tests
Every {term}`requirements.references.test_source_item` MUST carry one or more
`{test}` annotations in comments belonging to that item under
{cite}`requirements.references.outline_comments`.
:::

:::{req} coverage.examples
Every Cargo example target, each `.rs` file directly under the package's
`examples/` directory, each `examples/<name>/main.rs`, and each `[[example]]`
`path` in `Cargo.toml`, MUST `{cite}` a named example of the book under
{cite}`requirements.examples.definition` in a comment in that file. An example
target without one MUST be a validation error naming the file.
:::

:::{req} definition_globs
A definition glob MUST match a complete full name. `*` MUST match zero or more characters, including dots; all other valid name characters MUST match literally. An empty glob MUST be invalid. Every definition selection MUST use this matching rule, including requirements evidence inputs, CLI definition filters, and the authoring `references` tool, and MUST match against both requirements and named examples.
:::

:::{definition} definition_selection
:phrase: definition selection

A full requirement or example name, or a definition glob, identifying the
requirements and named examples it matches under
{cite}`requirements.references.definition_globs`. A name without `*` selects
exactly that definition.
:::

:::{req} rust_item_selectors
The Rust outline profile under {cite}`requirements.references.outlines` MUST
identify items by segments describing their syntactic ancestry within the file,
such as `fn[run]`, `struct[Packet]`, and `mod[local]/fn[run]`, and MUST NOT
resolve Rust modules across files. Functions, methods, structs, enums, unions,
traits, impls, modules, macros, constants, statics, type aliases, and extern
blocks MUST be outline nodes. Impl segments MUST be named by their syntactic self
type and optional trait path, as `impl[Thing]` and `impl[Thing/Trait]`. `use`
declarations and other items without a suitable name MUST be anonymous. Selector
spelling MUST be documented.
:::

## Outlines

:::{req} outlines
Habeas MUST parse Rust, Python, TypeScript, CSS, Markdown, TOML, and YAML
sources with pinned tree-sitter grammars, selected by file extension compared
case-insensitively. When validating outline evidence inputs, Habeas MUST report
the line of the first syntax error in a recovered outline. Every
other text file MUST use a plain-text profile in which each line that is not
blank is an anonymous outline node of kind `line`. Each supported language MUST
have an outline profile that maps grammar node kinds to short outline kind names
and, for each mapped kind, states whether a node is named, and by which fields
or children, or anonymous. Only mapped kinds MUST appear in the outline, except
that a Markdown profile MAY additionally recognize colon-fenced directive
containers under {cite}`requirements.sdk.sources.markdown.fence_precedence`
and expose them as outline nodes under
{cite}`requirements.sdk.sources.markdown.fenced_blocks`. Such containers MUST
preserve source ranges and containment, and MUST NOT be recognized within
literal code or raw HTML. Other nodes MUST be transparent, so their outline
descendants appear under the nearest outline ancestor. A profile MAY attach grammar siblings to an outline
node, such as Rust attributes and doc comments preceding an item, so the outline
tree need not match the grammar tree exactly; attached siblings are part of that
node for its line range and hash. Every file's outline MUST have a root node
for the whole file, independent of language. Source in no other outline node,
such as top-level statements no profile maps, MUST belong to the root node;
profiles MUST NOT invent fallback kinds for it. Comments MUST NOT be outline nodes. Profiles MUST be
documented. Upgrading a grammar or profile MAY change outlines and MUST be
treated as a deliberate change.
:::

:::{req} outline_selectors
Habeas uses the TBV [outline selector grammar](sdk/outlines.md#parse-an-outline-selector)
under {cite}`requirements.sdk.outlines.selector_syntax` for source addresses.
:::

:::{req} structural_hash
A node's structural hash MUST be the SHA-256 digest of an unambiguous encoding of
its outline-relevant structure, including siblings its profile attaches to it:
the kinds of its named grammar nodes and, in source order, its text pieces. A
text piece MUST be the text of a leaf token, or text inside a node that no child
token covers. Each text piece MUST be hashed as its ordered list of words, where
words are separated by whitespace, the whitespace itself, including leading and
trailing whitespace, is never hashed, and each word is encoded separately, so
`ab cd` and `abcd` differ. The same rule MUST apply in every language. Comments
MUST be excluded, except comment kinds the profile includes; the Rust profile MUST include doc comments. For an included comment, only its text and its
profile's comment group MUST be hashed, not its delimiter tokens such as `//`,
`///`, `//!`, `/*`, `*/`, or a leading `*`; the Rust profile's groups are inner
and outer doc comments. The words of consecutive included comments of one group
MUST be hashed as one ordered list, so reflowing them across more or fewer lines
or comments does not change the hash, while moving text between groups does. A `line`
node's hash MUST be computed by the same word rule over the line's text. A node's
identity hash MUST be computed the same way but MUST also exclude its outline
descendants and their attached siblings, so editing a descendant does not change
its ancestors' selectors.
:::

:::{req} outline_comments
Each documented profile defines which grammar nodes are comments; the Markdown
profile's comments are HTML comment blocks, so an inline HTML comment within a
paragraph remains ordinary paragraph text. In every supported language, comments on consecutive lines with no other source
between them MUST form one comment run. A comment that follows other source on
the same line, including another comment, MUST form a run by itself and MUST belong to the innermost outline node
containing that line. Any other run MUST belong to the next outline node that
starts after it within the smallest node containing it; when that container has
no such node, the run MUST belong to the container, which is the root node at top
level. A profile MAY bind a comment kind to its container
instead: such a run MUST belong to the smallest node containing it. The Rust
profile MUST bind inner doc comments (`//!`, `/*!`) to their container, so a
file-level inner doc comment belongs to the root node. Habeas MUST retain the
one-based line and UTF-8 byte column of each inline role’s opening brace or
fenced reference’s first opening colon. When siblings share a line, the
reference belongs to the item owning the comment at that position. A reference
in a comment MUST count for the node its run belongs to under
{cite}`requirements.references.coverage.tests` and
{cite}`requirements.references.authoring_inputs`.
:::


:::{req} markdown_literals
In Markdown, escaped roles and role-looking text in inline code, fenced code, or raw HTML MUST remain literal and MUST NOT count as references. Raw HTML means an HTML block, an HTML comment, or an inline HTML tag including its attributes; text between inline tags is ordinary Markdown. A `{req}` directive inside a fenced code example and a legacy inline `{req}` role MUST NOT define a requirement.
:::

:::{req} safe_badges
The book preprocessor MUST escape requirement names and link targets when inserting badge HTML. It MUST encode badge label and message text in Shields.io URL path components so punctuation cannot change the badge URL structure.
:::

:::{example} selector_nested
In `src/lib.rs`, `fn outer() { fn inner() {} }` gives the selectors `fn[outer]` and `fn[outer]/fn[inner]`. {cite}`requirements.references.rust_item_selectors`
:::

:::{example} selector_impl_and_trait
In `src/lib.rs`, a method `run` in `impl Thing` has selector `impl[Thing]/fn[run]`; a method `run` in `impl Trait for Thing` has selector `impl[Thing/Trait]/fn[run]`; and a method `read` declared in `trait Read` has selector `trait[Read]/fn[read]`. {cite}`requirements.references.rust_item_selectors`
:::

:::{example} selector_inline_and_foreign
A function `run` inside an inline `mod local { ... }` in `src/lib.rs` has selector `mod[local]/fn[run]`. A function defined in a separate `src/local.rs` file has a selector within that file, without reconstructing the path of a `mod local;` declaration elsewhere. A foreign function `puts` in an `extern "C"` block has selector `extern[C]/fn[puts]`. {cite}`requirements.references.rust_item_selectors`
:::

:::{example} selector_duplicate_names
Two sibling declarations named `run` in one file, guarded by different `#[cfg]` attributes, have selectors `fn[run]#1` and `fn[run]#2` in source order. Their source line numbers are not part of either selector. {cite}`requirements.references.rust_item_selectors`
:::

:::{example} selector_use
For consecutive sibling declarations `use alpha::A;` and `use beta::B;`, each selector is an anonymous `use@<hash>` segment derived from that declaration's structure. Inserting a declaration before them leaves both selectors unchanged; changing an import target gives that declaration a new selector. A named declaration such as `struct Packet;` instead has selector `struct[Packet]`. {cite}`requirements.references.rust_item_selectors` {cite}`requirements.references.outline_selectors`
:::

:::{example} selector_raw_lines
For a function preceded by a doc comment, an attribute, and an attached citation comment, an outline input's displayed range starts at the earliest attached line and ends at the function's final line. Inserting lines before the function changes the displayed range without changing the input. Editing the citation comment leaves its hash unchanged; editing the doc comment changes it. {cite}`requirements.ci.outline_inputs` {cite}`requirements.references.structural_hash`
:::

:::{example} definition_glob_cases
Given a requirement `foo.a.bar` and a named example `foo.a.b.bar`, `foo.*.bar` matches both, in full-name order: `foo.a.b.bar` before `foo.a.bar`. A requirements input stores both full names and their complete raw fenced declarations. Adding another matching definition invalidates the existing input. {cite}`requirements.references.definition_globs` {cite}`requirements.ci.requirements_inputs`
:::


## Distributed requirements

:::{req} distributed
A requirement MAY be distributed: it states obligations that each of many sites
in the sources must uphold on its own, such as a convention every validation
function follows, and MAY also state obligations that particular code carries
out, which that code implements with `{impl}`. A `{req}` body declares a distributed requirement
by containing one or more nested query directives: `:::{sites} <name>` for a
site query, which finds the places the obligation applies, or
`:::{violations} <name>` for a violation query, which finds constructs likely to
break it. A requirement with a violation query MUST also have a site query.
Query names MUST be single identifier segments under
{cite}`requirements.ci.identifiers`, unique within the requirement. A query
directive outside a `{req}` body MUST be a validation error. Each query body
MUST be one fenced `yaml` code block containing a mapping with only these keys:

- `language`, required: the name of an outline profile with a grammar under
  {cite}`requirements.references.outlines`: `rust`, `python`, `typescript`,
  `tsx`, `css`, `markdown`, `toml`, or `yaml`.
- `paths`, optional: project-relative files or directories. Only sources at or
  under one of them are searched; without it, every source of the language is.
- `exclude`, optional: project-relative files or directories whose sources are
  not searched, even under `paths`.
- `rule`, required, with optional `utils` and `constraints`: an ast-grep rule
  core in the syntax of Habeas's pinned `ast-grep-config` version, matched
  against the language's pinned grammar.
- `within`, required for violation queries and not allowed for site queries:
  the name of a site query in the same requirement.
- `match` and `no_match`, required: nonempty lists of source snippets in the
  query's language. Each `match` snippet MUST contain at least one match of the
  query, and each `no_match` snippet none, where a violation query counts only matches inside a site of its `within` query in the same snippet.

Validation MUST report a query whose body is not such a mapping, whose rule does
not compile, whose `within` names no site query of the requirement, a violation query without `within`, or one of whose snippets fails to parse or has the wrong match result, and a site query
that matches nothing in the project. Queries MUST search exactly the sources
reference discovery considers under {cite}`requirements.references.discovery`, in
their original text.

A match's site MUST be the innermost outline node, under
{cite}`requirements.references.outlines`, whose range contains the match; for a violation query, it MUST instead be the innermost site of its `within` query that contains the match, and a match inside none of that query's
sites MUST be discarded. A requirement's sites MUST be the distinct sites of all
its queries' matches. Each site MUST have a site review under
{cite}`requirements.references.site_review`, and needs no reference to the
requirement.
Upgrading `ast-grep-config` MAY change matches and MUST be treated as a
deliberate change. The book MUST render each query directive as a badge
naming its kind and name, followed by its code block.
:::

:::{req} site_review
Every site of a distributed requirement under
{cite}`requirements.references.distributed` MUST have a site review: an
assessment of whether that site upholds the requirement, recorded at
`evidence/sites/<full-name>/<file>/<selector>.json`, where `<file>` and
`<selector>` are encoded as under
{cite}`requirements.references.citation_review`. A fresh review MUST use
{cite}`requirements.authoring.site_prompt`. A stale reassessment of a prior `true` MUST apply
{cite}`requirements.authoring.stale_reassessment` to the prior reasoning about
site applicability and compliance. Mandatory inputs, under
{cite}`requirements.authoring.mandatory_inputs`, MUST be the site's outline
node, the requirement's complete declaration, and each declaration the
requirement cites. The record MUST contain the requirement's full name, the
site's file and selector, `queries`, the sorted names of the queries with a
match at the site, `applies`, `determination`, `rationale`, and `inputs`, with
determinations under {cite}`requirements.ci.outcomes`. `applies` MUST be a
Boolean recording whether the requirement applies to the site. A site to which
the requirement does not apply MUST be judged `true`, and the rationale MUST
explain why it does not apply. `habeas info` MUST report, for each selected
distributed requirement, how many of its sites the requirement does not apply
to.

Validation MUST require a current, accepted review for every site, MUST report a
false review with its rationale, and MUST report stale, missing, or orphaned
reviews; a review is orphaned when its file and selector no longer name a site
of the requirement. A `{fixme}` naming the requirement inside a site
acknowledges a gap at that site only: it MUST be an input to that site's review
and MUST NOT contribute to the requirement's own review, coverage, or reference
set. A review MUST become stale when the site's hash, the requirement's
declaration, a cited declaration, its `queries`, or the `{fixme}` references
naming the requirement inside the site, with the words of their bodies, change.
Each site review's determination MUST be checked on its own, independently of
the requirement's evidence. Authoring with `--all` MUST include site reviews,
`habeas author sites:<full-name>` MUST author the site reviews of the named
requirement, and `habeas author sites:<full-name>/<file>#<selector>` MUST author
the review of the one site it names, under
{cite}`requirements.authoring.refresh`, where omitting `#<selector>` names the
file's root node. `habeas status` MUST report missing, stale, invalid, and false
site reviews with their requirement, file, and selector, and `habeas info` MUST
list each selected requirement's sites with their determinations.
Storage MAY use the versioned representation under
{cite}`requirements.sdk.habeas.evidence_format`, retaining the same review
information and validation rules.
:::

## References as authoring inputs

:::{req} authoring_inputs
When authoring evidence, the edges defined by
{cite}`requirements.references.roles` MUST determine the reference
contributions to the mandatory input set defined by
{cite}`requirements.authoring.mandatory_inputs`. A `{cite}` made by the subject
MUST contribute the cited definition's complete fenced declaration. A requirement
or example declaration that references the subject with `{impl}` or `{test}`
MUST contribute that complete declaration. For sources outside such declarations,
an `{impl}` reference or `:impl:` anchor alone MUST NOT contribute source text,
except for structural assessments under
{cite}`requirements.authoring.structural_inputs`;
those sources MUST remain discoverable under
{cite}`requirements.authoring.reference_index` and MAY be requested under
{cite}`requirements.authoring.source_tools`. Sources with only `{cite}` edges into the subject
MUST NOT contribute and MUST remain discoverable under
{cite}`requirements.authoring.reference_index`. A `:test:` anchor under
{cite}`requirements.references.anchors` MUST contribute the complete anchored file,
or for a `path#selector` anchor the anchored node.
An in-source `{test}` reference to the subject MUST contribute the source
containing it: for a reference in a supported language, the smallest enclosing
outline node under {cite}`requirements.references.outline_comments`; for a reference in a Markdown requirement, example, or
terminology declaration, that complete declaration; for other references, the
complete containing source file. Literal references, evidence copies, and
generated output MUST remain excluded under the existing reference-discovery
rules.

An in-source `{fixme}` reference alone MUST NOT contribute the containing source
to the mandatory input set. Its acknowledgment MUST instead be supplied under
{cite}`requirements.authoring.fixme_inputs`.

These contribution rules MUST apply only to the assessed subject's direct
references. Including another declaration or source MUST NOT by itself recursively
expand that source's own edges. Reference links MUST NOT be described as proof
that all substantively relevant sources have been found.
:::
