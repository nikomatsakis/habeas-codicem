//! Plain-text profile: every non-blank line is an anonymous `line` node.
//!
//! :::{cite} habeas:coverage
//! This file declares a static profile. Plain text uses its own line encoder and never
//! invokes the grammar-node attachment callback. LLVM emits no line counts
//! for the initializer. The public `plain_line_fingerprints_use_sha256_words_without_losing_boundaries`
//! test exercises this profile through `OutlineContent::from_source`, including
//! its fingerprint scheme, whitespace normalization, and distinct word boundaries.
//! :::

use super::profile::{Profile, kind_is_comment, never};

// {impl}`requirements.references.outlines`
// {impl}`requirements.references.outline_comments`
pub static PROFILE: Profile = Profile {
    expando_char: '$',
    name: "plain-text",
    fingerprint_scheme: "plain-text-structural-v1",
    extensions: &[],
    language: LANGUAGE,
    kinds: &[],
    is_comment: kind_is_comment,
    hashes_comment: never,
    comment_prose: super::profile::whole_comment,
    comment_binds_to_container: never,
    trailing_comments_outside: false,
    attachment_target: |_| None,
};

unsafe extern "C" {
    fn tree_sitter_tbv_plain_text() -> *const ();
}

// SAFETY: this is the language entry point of the bundled generated parser.
// {impl}`requirements.sdk.sources.plain-text.grammar`
pub(crate) const LANGUAGE: tree_sitter_language::LanguageFn =
    unsafe { tree_sitter_language::LanguageFn::from_raw(tree_sitter_tbv_plain_text) };

pub(crate) struct Provider;
impl super::LanguageProvider for Provider {
    fn profile(&'static self) -> &'static Profile {
        &PROFILE
    }
    fn grammar(&self) -> tree_sitter_language::LanguageFn {
        LANGUAGE
    }
}
