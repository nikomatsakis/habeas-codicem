# Plain-text outlines

Use plain-text outlines to select individual lines from a file whose extension
is not claimed by a supplied language.

## Use the fallback language

:::{req} language
`languages::PlainText` implements `OutlineLang` under
{cite}`requirements.sdk.outlines.language_provider`. Its default value is
cheaply cloneable and claims no extensions. The filename-based constructors
select it when no supplied language claims the extension, including filenames
without an extension, under {cite}`requirements.sdk.outlines.defaults`.
:::

:::{req} PlainText
:test: crates/trust-but-verify/tests/public_api.rs#fn[public_exports_match_the_appendix]

The `PlainText` implementation of `OutlineLang` supplies the extension, selection, and fingerprint rules described in this chapter.

```rust,ignore
pub struct PlainText;
```

Trait implementations

```rust,ignore
impl Clone for PlainText;
impl Debug for PlainText;
impl Default for PlainText;
impl OutlineLang for PlainText;
impl Copy for PlainText;
```
:::

## Parse ordinary text

:::{req} grammar
Plain text uses a Tree-sitter grammar with named `document`, `line`, and `word`
nodes. The document spans the complete supplied UTF-8 text. Every UTF-8 input,
including empty input, is accepted without syntax-error diagnostics.
:::

:::{req} grammar.lines
LF and CRLF terminate physical lines; a final line needs no terminator. A lone
CR is whitespace, not a line terminator.

Each nonblank physical line yields a `line` node containing its `word` nodes in
source order under {cite}`requirements.sdk.sources.plain-text.grammar.words`.
The line node includes leading and trailing whitespace but excludes its LF or
CRLF terminator. Blank lines and an empty document produce no `line` nodes.
:::

:::{req} grammar.words
Within a line, words are maximal nonempty runs of characters that are not
Unicode whitespace, using the same classification as Rust's
`str::split_whitespace`. Each `word` node spans only those characters.
Punctuation is ordinary word content.
:::

The following text has two line nodes, containing three words and two words
respectively:

```text
Remember the milk.
Call Alice.
```

Words provide syntax for structural matching; they are not separate outline
items. The outline remains a file root with nonblank-line children.

## Select a nonblank line

:::{req} items
A plain-text outline has a root for the whole file and one anonymous `line`
child per nonblank line, in source order. Blank lines create no child nodes.
Each line's selector is `line@<identity-hash-prefix>` under
{cite}`requirements.references.outline_selectors`. The prefix derives from its
contents rather than its line number. Identical lines are interchangeable for
selection.
:::

For this file, the root has two children:

```text
Tokens expire.

Reject expired tokens.
```

A review can select “Reject expired tokens.” independently of “Tokens expire.”
Adding an unrelated line preserves the existing lines' selectors.

## Inspect attachments

:::{req} attachments
Plain text defines no attachments. The file root and each `line` item have
empty attachment lists, including lines that begin with comment delimiters
from another language.
:::

## Fingerprint line contents

:::{req} fingerprints
Each line's structural and identity hashes are the SHA-256 digest of its
whitespace-separated words, using the unambiguous encoding under
{cite}`requirements.references.structural_hash`. Whitespace within a line does
not affect its hash; word boundaries remain significant.

The root hash encodes the nonblank lines in source order, including their line
boundaries. Inserting blank lines preserves it. Reordering distinct nonblank
lines or joining them changes the root's structural encoding.
The scheme identifies these rules and their version under
{cite}`requirements.sdk.outlines.language_provider.fingerprint_scheme`.
:::

## Search the text structure

:::{req} structural_search
Plain text uses the shared structural-search engine under
{cite}`requirements.sdk.outlines.language_provider.structural_search`. Rules
can select `document`, `line`, and `word` kinds from
{cite}`requirements.sdk.sources.plain-text.grammar`, returning ranges in the
original text. Punctuation is matched as word content under
{cite}`requirements.sdk.sources.plain-text.grammar.words`, not programming-language
syntax. File discovery for a `plain-text` structural query selects files that
would receive the plain-text fallback under
{cite}`requirements.sdk.outlines.defaults`, within the requested scope. An empty
claimed-extension list does not mean that no files can match.
:::
