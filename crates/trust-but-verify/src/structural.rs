//! Structural search: ast-grep rules matched against the pinned outline grammars.
//!
//! Consumers use the same engine for interactive search and deterministic
//! checks, with match ranges attached to their owning outline nodes.

use std::borrow::Cow;
use std::ops::Range;
#[cfg(test)]
use std::path::Path;

use ast_grep_config::{DeserializeEnv, RuleCore, SerializableRuleCore};
use ast_grep_core::matcher::PatternBuilder;
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc, TSLanguage};
use ast_grep_core::{Language, Pattern, PatternError};
use serde_json::{Map, Value};

use crate::outline::OutlineLang;
use crate::outline_engine::LegacyOutline;
use tree_sitter_language::LanguageFn;

// {cite}`habeas:util`
/// Immutable grammar configuration, independent of provider names and lifetimes.
#[derive(Clone)]
pub struct QueryLanguage {
    grammar: tree_sitter::Language,
    expando: char,
}

impl QueryLanguage {
    // {impl}`requirements.sdk.graph.search.StructuralRule`
    pub fn names() -> Vec<&'static str> {
        crate::outline_engine::profile::profiles()
            .into_iter()
            .map(|p| p.name)
            .collect()
    }

    fn new(grammar: LanguageFn, expando: char) -> Self {
        Self {
            grammar: grammar.into(),
            expando,
        }
    }
}

// Fault injection is thread-local and consumed once, so parallel tests cannot
// affect another parse. Production always calls ast-grep directly.
#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_NEXT_PARSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// {impl}`requirements.sdk.outlines.language_provider.parsing`
pub(crate) fn parse_tree(
    grammar: LanguageFn,
    source: &str,
) -> Result<tree_sitter::Tree, crate::outline::OutlineError> {
    let parse = || StrDoc::try_new(source, QueryLanguage::new(grammar, '$'));
    #[cfg(test)]
    let parse = || {
        if FAIL_NEXT_PARSE.replace(false) {
            Err("parser produced no tree".to_owned())
        } else {
            parse()
        }
    };
    parse()
        .map(|document| document.tree)
        .map_err(|message| crate::outline::OutlineError { line: 1, message })
}

impl Language for QueryLanguage {
    fn kind_to_id(&self, kind: &str) -> u16 {
        self.get_ts_language().id_for_node_kind(kind, true)
    }

    fn field_to_id(&self, field: &str) -> Option<u16> {
        self.get_ts_language()
            .field_id_for_name(field)
            .map(|field| field.get())
    }

    // {cite}`habeas:util`
    /// Grammars where `$` cannot start an identifier parse metavariables
    /// under another character, as ast-grep's own language table does.
    fn expando_char(&self) -> char {
        self.expando
    }

    // {impl}`requirements.authoring.structural_search`
    // {impl}`requirements.sdk.outlines.language_provider.metavariables`
    fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
        let expando = self.expando_char();
        if expando == '$' {
            return Cow::Borrowed(query);
        }
        // Replace the `$` of `$A`, `$$A`, `$$$A`, `$_`, and `$$$`, keeping
        // other dollars as written.
        let mut processed = String::with_capacity(query.len());
        let mut characters = query.chars().peekable();
        while let Some(character) = characters.next() {
            if character != '$' {
                processed.push(character);
                continue;
            }
            let mut dollars = 1;
            while characters.next_if_eq(&'$').is_some() {
                dollars += 1;
            }
            let mut name = String::new();
            while let Some(character) = characters.next_if(|c| c.is_alphanumeric() || *c == '_') {
                name.push(character);
            }
            let valid_name = name.starts_with(|c| matches!(c, 'A'..='Z' | '_'))
                && name
                    .chars()
                    .all(|c| matches!(c, 'A'..='Z' | '0'..='9' | '_'));
            let replace =
                (1..=3).contains(&dollars) && (valid_name || (dollars == 3 && name.is_empty()));
            let sigil = if replace { expando } else { '$' };
            processed.extend(std::iter::repeat_n(sigil, dollars));
            processed.push_str(&name);
        }
        Cow::Owned(processed)
    }

    fn build_pattern(&self, builder: &PatternBuilder) -> Result<Pattern, PatternError> {
        builder.build(|source| StrDoc::try_new(source, self.clone()))
    }
}

impl LanguageExt for QueryLanguage {
    // {cite}`habeas:util`
    fn get_ts_language(&self) -> TSLanguage {
        self.grammar.clone()
    }
}

type ExtensionRefs<'a> = Vec<&'a str>;
self_cell::self_cell! {
    struct Extensions {
        owner: Vec<String>,
        #[covariant]
        dependent: ExtensionRefs,
    }
}

// {cite}`habeas:util`
/// A compiled ast-grep rule core for one language.
pub struct StructuralRule {
    language: QueryLanguage,
    core: RuleCore,
    extensions: Extensions,
}

impl StructuralRule {
    /// Compiles a rule core: an object holding `rule` and optional `utils`
    /// and `constraints`, in the syntax of the pinned `ast-grep-config`.
    // {cite}`habeas:util`
    pub fn compile(language: &str, rule: &Map<String, Value>) -> Result<Self, String> {
        let provider = crate::outline::languages::registry()
            .named(language)
            .ok_or_else(|| {
                format!(
                    "unknown structural search language {language:?}; expected one of {}",
                    QueryLanguage::names().join(", ")
                )
            })?;
        Self::compile_provider(provider, rule)
    }

    // {impl}`requirements.sdk.outlines.language_provider.metavariables`
    // {impl}`requirements.sdk.outlines.language_provider.metavariables.patterns`
    // {impl}`requirements.sdk.graph.search.StructuralRule.external.lifetime`
    // {impl}`requirements.sdk.graph.search.StructuralRule.external`
    pub fn compile_with<L: OutlineLang>(
        provider: &L,
        rule: &Map<String, Value>,
    ) -> Result<Self, String> {
        Self::compile_language(
            QueryLanguage::new(provider.grammar(), provider.expando_char()),
            provider.extensions(),
            rule,
        )
    }

    // {impl}`requirements.sdk.outlines.language_provider.metavariables`
    // {impl}`requirements.sdk.outlines.language_provider.metavariables.patterns`
    pub(crate) fn compile_provider(
        provider: &'static dyn crate::outline_engine::LanguageProvider,
        rule: &Map<String, Value>,
    ) -> Result<Self, String> {
        Self::compile_language(
            QueryLanguage::new(provider.grammar(), provider.profile().expando_char),
            provider.profile().extensions,
            rule,
        )
    }

    fn compile_language(
        language: QueryLanguage,
        extensions: &[&str],
        rule: &Map<String, Value>,
    ) -> Result<Self, String> {
        // Check the ABI even for kind-only rules, which never parse a pattern.
        tree_sitter::Parser::new()
            .set_language(&language.grammar)
            .map_err(|error| format!("cannot load grammar: {error}"))?;
        for key in rule.keys() {
            if !["rule", "utils", "constraints"].contains(&key.as_str()) {
                return Err(format!(
                    "invalid ast-grep rule: unexpected key {key:?}; a rule object holds only rule, utils, and constraints"
                ));
            }
        }
        if !rule.contains_key("rule") {
            return Err("invalid ast-grep rule: missing key \"rule\"".to_owned());
        }
        let serialized: SerializableRuleCore = serde_json::from_value(Value::Object(rule.clone()))
            .map_err(|error| format!("invalid ast-grep rule: {error}"))?;
        let core = serialized
            .get_matcher(DeserializeEnv::new(language.clone()))
            .map_err(|error| format!("invalid ast-grep rule: {}", error_chain(&error)))?;
        let extensions = Extensions::new(
            extensions.iter().map(|s| (*s).to_owned()).collect(),
            |owned| owned.iter().map(String::as_str).collect(),
        );
        Ok(Self {
            language,
            core,
            extensions,
        })
    }

    // {cite}`habeas:util`
    pub fn extensions(&self) -> &[&str] {
        self.extensions.borrow_dependent()
    }

    // {impl}`requirements.sdk.outlines.language_provider.structural_search.recovery`
    /// The byte ranges of every match in a source, in source order.
    // {cite}`habeas:util`
    // {impl}`requirements.sdk.outlines.language_provider.structural_search`
    pub fn matches(&self, source: &str) -> Vec<Range<usize>> {
        let root = self.language.ast_grep(source);
        let mut ranges = root
            .root()
            .find_all(&self.core)
            .map(|found| found.range())
            .collect::<Vec<_>>();
        ranges.sort_by_key(|range| (range.start, range.end));
        ranges.dedup();
        ranges
    }
}

// {cite}`habeas:util`
/// An error with each of its sources, since ast-grep's top-level messages
/// name only the part of the rule that failed.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// The innermost outline node containing a byte range of the source the
/// outline was parsed from. A match within a comment belongs to the
/// comment's owner; a node contains the lines attached before it.
pub(crate) fn innermost_node(
    outline: &LegacyOutline,
    _source: &str,
    range: &Range<usize>,
) -> usize {
    if let Some(comment) = outline
        .comments
        .iter()
        .find(|comment| comment.byte_start <= range.start && range.end <= comment.byte_end)
    {
        return comment.owner;
    }
    let contains = |index: usize| {
        let node = &outline.nodes[index];
        node.source_start <= range.start && range.end <= node.byte_end
    };
    let mut current = 0;
    while let Some(child) = outline.nodes[current]
        .children
        .iter()
        .copied()
        .find(|child| contains(*child))
    {
        current = child;
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // {test}`requirements.sdk.outlines.language_provider.metavariables`
    // {test}`requirements.sdk.outlines.language_provider.metavariables.patterns`
    // {test}`requirements.sdk.outlines.language_provider.metavariables.literals`
    #[test]
    fn metavariable_prefixes_preserve_other_dollar_characters() {
        let python = QueryLanguage::new(tree_sitter_python::LANGUAGE, 'µ');
        assert_eq!(
            python.pre_process_pattern("f($A, $$B, $$$C, $_, $$$)"),
            "f(µA, µµB, µµµC, µ_, µµµ)"
        );
        assert_eq!(
            python.pre_process_pattern("'$price' + '$' + '$$' + '$$$$NAME' + '$$$price' + '$Name'"),
            "'$price' + '$' + '$$' + '$$$$NAME' + '$$$price' + '$Name'"
        );
        assert_eq!(python.pre_process_pattern("$$$"), "µµµ");
        assert_eq!(python.pre_process_pattern("$"), "$");
        let default = QueryLanguage::new(tree_sitter_rust::LANGUAGE, '$');
        assert!(matches!(
            default.pre_process_pattern("$A"),
            Cow::Borrowed("$A")
        ));
    }

    // {test}`requirements.sdk.outlines.language_provider.metavariables`
    // {test}`requirements.sdk.graph.search.StructuralRule.compile`
    // {test}`requirements.sdk.graph.search.StructuralRule.extensions`
    // {test}`requirements.sdk.graph.search.StructuralRule.languages`
    // {test}`requirements.sdk.graph.search.StructuralRule`
    // {test}`requirements.authoring.structural_search`
    // {test}`requirements.references.distributed`
    #[test]
    fn rules_compile_for_every_grammar_and_report_invalid_input() {
        use crate::sources::StructuralRule;
        let mut tested = Vec::new();
        for (language, rule, source, expected) in [
            (
                "rust",
                json!({"pattern": "foo($A)"}),
                "fn f() { foo(1); }\n",
                "foo(1)",
            ),
            (
                "python",
                json!({"pattern": "foo($A)"}),
                "foo(1)\n",
                "foo(1)",
            ),
            (
                "typescript",
                json!({"pattern": "foo($A)"}),
                "foo(1);\n",
                "foo(1)",
            ),
            (
                "tsx",
                json!({"pattern": "<a>{$X}</a>"}),
                "const x = <a>{y}</a>;\n",
                "<a>{y}</a>",
            ),
            (
                "css",
                json!({"kind": "class_selector"}),
                ".a { color: red; }\n",
                ".a",
            ),
            (
                "markdown",
                json!({"kind": "atx_heading"}),
                "# Title\n\nText.\n",
                "# Title\n",
            ),
            (
                "toml",
                json!({"pattern": "name = $V"}),
                "name = 'x'\n",
                "name = 'x'",
            ),
            (
                "yaml",
                json!({"kind": "block_mapping_pair"}),
                "key: value\n",
                "key: value",
            ),
            ("plain-text", json!({"kind": "word"}), "hi!", "hi!"),
        ] {
            let rule =
                StructuralRule::compile(language, json!({"rule": rule}).as_object().unwrap())
                    .unwrap_or_else(|error| panic!("{language}: {error}"));
            tested.push(language);
            assert_eq!(rule.extensions().is_empty(), language == "plain-text");
            for extension in rule.extensions() {
                assert!(
                    !extension.is_empty() && !extension.starts_with('.'),
                    "{language}: {extension:?}"
                );
            }
            let found = rule
                .matches(source)
                .into_iter()
                .map(|range| &source[range])
                .collect::<Vec<_>>();
            assert_eq!(found, [expected], "{language}");
        }
        assert_eq!(tested, StructuralRule::languages());
        for (language, rule, message) in [
            (
                "cobol",
                json!({"rule": {"kind": "x"}}),
                "unknown structural search language",
            ),
            (
                "plain-text",
                json!({"rule": {"kind": "x"}}),
                "invalid ast-grep rule",
            ),
            ("rust", json!({}), "missing key \"rule\""),
            (
                "rust",
                json!({"rule": {"kind": "x"}, "fix": "y"}),
                "unexpected key \"fix\"",
            ),
            (
                "rust",
                json!({"rule": {"kind": "no_such_kind"}}),
                "invalid ast-grep rule",
            ),
            (
                "rust",
                json!({"rule": {"bogus": 1}}),
                "invalid ast-grep rule",
            ),
        ] {
            let error = StructuralRule::compile(language, rule.as_object().unwrap())
                .err()
                .unwrap();
            assert!(error.to_string().contains(message), "{rule}: {error}");
        }
    }

    // {test}`requirements.authoring.structural_search`
    // {test}`requirements.references.distributed`
    // {test}`requirements.references.outline_comments`
    #[test]
    fn matches_belong_to_the_innermost_node_or_comment_owner() {
        let source = "mod outer {\n    /// Uses foo.\n    #[inline]\n    fn inner() {\n        foo(1);\n    }\n}\n";
        let outline = crate::outline_engine::parse(Path::new("lib.rs"), source).unwrap();
        let item = |text: &str| {
            let start = source.find(text).unwrap();
            let index = innermost_node(&outline, source, &(start..start + text.len()));
            outline.nodes[index].selector.clone()
        };
        assert_eq!(item("foo(1)"), "mod[outer]/fn[inner]");
        assert_eq!(item("/// Uses foo.\n"), "mod[outer]/fn[inner]");
        assert_eq!(item("#[inline]"), "mod[outer]/fn[inner]");
        assert_eq!(item("mod outer"), "mod[outer]");
        assert_eq!(item(source), "");
    }
}
