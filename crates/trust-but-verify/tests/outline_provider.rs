use serde_json::{Map, Value, json};
use tree_sitter_language::LanguageFn;
use trust_but_verify::domain::NodeContents;
use trust_but_verify::outline::{
    Outline, OutlineContent, OutlineError, OutlineItem, OutlineLang, Span, languages,
};
use trust_but_verify::sources::{SourceError, Sources, StructuralQuery, StructuralRule};
#[path = "support/stored_graph.rs"]
mod stored_graph;
type Cache = trust_but_verify::domain::ValidationCache<stored_graph::StoredGraph>;

// A downstream provider uses only public SDK types, with borrowed configuration.
#[derive(Clone)]
struct External<'a> {
    grammar: LanguageFn,
    extensions: &'a [&'a str],
    expando: char,
    diagnostic: Option<OutlineError>,
    fail: bool,
}

impl OutlineLang for External<'_> {
    fn name(&self) -> &str {
        "same-name"
    }
    fn extensions(&self) -> &[&str] {
        self.extensions
    }
    fn grammar(&self) -> LanguageFn {
        self.grammar
    }
    fn expando_char(&self) -> char {
        self.expando
    }
    fn fingerprint_scheme(&self) -> &str {
        "external-pairs-v1"
    }
    fn outline(&self, source: &str, tree: &tree_sitter::Tree) -> Result<Outline, OutlineError> {
        if self.fail {
            return Err(OutlineError::new(7, "no usable outline".into()));
        }
        let root = tree.root_node();
        assert_eq!(root.utf8_text(source.as_bytes()).unwrap(), source);
        // Observe the exact recovered syntax delivered to the external provider.
        let mut direct = tree_sitter::Parser::new();
        direct.set_language(&self.grammar.into()).unwrap();
        let expected = direct.parse(source, None).unwrap();
        assert_eq!(root.to_sexp(), expected.root_node().to_sexp());
        fn diagnostics(tree: &tree_sitter::Tree) -> Vec<(bool, usize, usize)> {
            let mut pending = vec![tree.root_node()];
            let mut found = Vec::new();
            while let Some(node) = pending.pop() {
                if node.is_error() || node.is_missing() {
                    found.push((node.is_missing(), node.start_byte(), node.end_byte()));
                }
                pending.extend(node.children(&mut node.walk()));
            }
            found
        }
        assert_eq!(diagnostics(tree), diagnostics(&expected));
        let mut items = vec![
            OutlineItem::new(
                "".into(),
                "".into(),
                Span::new(0, source.len()),
                source.into(),
            )
            .with_own_hash(
                if root
                    .named_child(0)
                    .is_some_and(|node| node.kind() == "object")
                {
                    "object-container".into()
                } else {
                    source.into()
                },
            ),
        ];
        if let Some(object) = root.named_child(0).filter(|node| node.kind() == "object") {
            for (index, pair) in object.named_children(&mut tree.walk()).enumerate() {
                let text = &source[pair.byte_range()];
                items.push(
                    OutlineItem::new(
                        format!("pair[p{index}]"),
                        "pair".into(),
                        Span::new(pair.start_byte(), pair.end_byte()),
                        text.into(),
                    )
                    .with_name_span(Span::new(
                        pair.start_byte(),
                        pair.child_by_field_name("key").unwrap().end_byte(),
                    )),
                );
            }
        }
        let mut outline = Outline::new(items);
        outline.diagnostic = self.diagnostic.clone();
        Ok(outline)
    }
}

fn external(grammar: LanguageFn) -> External<'static> {
    External {
        grammar,
        extensions: &[],
        expando: '$',
        diagnostic: None,
        fail: false,
    }
}
fn core(rule: Value) -> Map<String, Value> {
    json!({"rule": rule}).as_object().unwrap().clone()
}
fn parse<L: OutlineLang>(language: &L, source: &str) -> OutlineContent {
    OutlineContent::from_source_with(&Cache::new(), language, "external", source.into()).unwrap()
}
fn tree(source: &str) -> tree_sitter::Tree {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&languages::PlainText.grammar().into())
        .unwrap();
    parser.parse(source, None).unwrap()
}

// {test}`requirements.sdk.graph.search.StructuralRule.extensions`
// {test}`requirements.sdk.outlines.errors`
// {test}`requirements.sdk.graph.search.StructuralRule.external`
// {test}`requirements.sdk.outlines.language_provider.parsing`
// {test}`requirements.sdk.outlines.language_provider.structural_search`
// {test}`requirements.sdk.graph.search.StructuralRule.external.configuration`
// {test}`requirements.sdk.graph.search.StructuralRule.external.lifetime`
// {test}`requirements.sdk.graph.search.StructuralRule.external.extensions`
// {test}`requirements.sdk.graph.search.StructuralRule.external.registration`
// {test}`requirements.sdk.outlines.language_provider.parsing.input`
#[test]
fn external_grammar_and_borrowed_configuration_outlive_provider_without_registration() {
    let names = StructuralRule::languages();
    let compiled = {
        let extension = String::from("json-custom");
        let extensions = [extension.as_str(), "z", extension.as_str()];
        let provider = External {
            extensions: &extensions,
            ..external(tree_sitter_json::LANGUAGE)
        };
        let outline = parse(&provider, r#"{"a":1,"b":2}"#);
        assert_eq!(outline.outline().items.len(), 3);
        assert_eq!(outline.select("pair[p0]").unwrap().text(), r#""a":1"#);
        StructuralRule::compile_with(&provider, &core(json!({"kind": "pair"}))).unwrap()
    };
    assert_eq!(compiled.extensions(), ["json-custom", "z", "json-custom"]);
    assert_eq!(
        compiled.matches(r#"{"a":1,"b":2}"#),
        [Span::new(1, 6), Span::new(7, 12)]
    );
    assert_eq!(StructuralRule::languages(), names);
    assert!(StructuralRule::compile("same-name", &core(json!({"regex": "."}))).is_err());
}

// {test}`requirements.sdk.sources.plain-text.grammar.words`
// {test}`requirements.sdk.graph.search.StructuralRule.external.rule_syntax`
// {test}`requirements.sdk.outlines.language_provider.grammar`
// {test}`requirements.sdk.outlines.language_provider.structural_search`
// {test}`requirements.sdk.graph.search.StructuralRule.external`
// {test}`requirements.sdk.outlines.language_provider.metavariables`
// {test}`requirements.sdk.graph.search.StructuralRule.external.identity`
// {test}`requirements.sdk.graph.search.StructuralRule.external.configuration`
// {test}`requirements.sdk.graph.search.StructuralRule.external.empty_extensions`
// {test}`requirements.sdk.outlines.language_provider.metavariables.patterns`
// {test}`requirements.sdk.outlines.language_provider.metavariables.source`
// {test}`requirements.sdk.outlines.language_provider.metavariables.literals`
#[test]
fn same_name_providers_keep_grammars_and_metavariables_independent() {
    let json = external(tree_sitter_json::LANGUAGE);
    let plain = external(languages::PlainText.grammar());
    let json_rule = StructuralRule::compile_with(&json, &core(json!({"kind": "pair"}))).unwrap();
    let plain_rule = StructuralRule::compile_with(&plain, &core(json!({"kind": "word"}))).unwrap();
    assert!(plain_rule.extensions().is_empty());
    assert_eq!(
        plain_rule.matches("one two"),
        [Span::new(0, 3), Span::new(4, 7)]
    );
    assert_eq!(json_rule.matches(r#"{"a":1}"#), [Span::new(1, 6)]);
    assert!(StructuralRule::compile_with(&plain, &core(json!({"kind": "pair"}))).is_err());
    let python = External {
        expando: 'µ',
        ..external(tree_sitter_python::LANGUAGE)
    };
    let pattern = core(json!({"pattern": "f($ARG)"}));
    let compiled = StructuralRule::compile_with(&python, &pattern).unwrap();
    assert_eq!(compiled.matches("f(é)"), [Span::new(0, 5)]);
    let wrong = external(tree_sitter_python::LANGUAGE);
    let literal = core(json!({"pattern": "f(µARG)"}));
    assert!(
        StructuralRule::compile_with(&wrong, &literal)
            .unwrap()
            .matches("f(value)")
            .is_empty()
    );
    assert!(
        !StructuralRule::compile_with(&python, &literal)
            .unwrap()
            .matches("f(value)")
            .is_empty()
    );
    for pattern in ["f($ARG)", "f($$ARG)", "f($_)", "f($$$ARGS)", "f($$$)"] {
        let rule =
            StructuralRule::compile_with(&python, &core(json!({"pattern": pattern}))).unwrap();
        assert!(!rule.matches("f(value)").is_empty(), "{pattern}");
    }
    let dollar =
        StructuralRule::compile_with(&python, &core(json!({"pattern": "'$price'"}))).unwrap();
    assert_eq!(dollar.matches("'$price'"), [Span::new(0, 8)]);
}

// {test}`requirements.sdk.graph.search.StructuralRule.external`
// {test}`requirements.sdk.graph.search.StructuralRule.external.rule_syntax`
// {test}`requirements.sdk.graph.search.StructuralRule.external.invalid_rule`
#[test]
fn external_rules_validate_before_any_source_is_searched() {
    let provider = external(tree_sitter_json::LANGUAGE);
    for invalid in [
        json!({}),
        json!({"rule":{"kind":"absent"}}),
        json!({"rule":{"regex":"["}}),
        json!({"rule":{"bogus":true}}),
        json!({"rule":{"kind":"pair"},"fix":"x"}),
    ] {
        assert!(
            matches!(
                StructuralRule::compile_with(&provider, invalid.as_object().unwrap()),
                Err(SourceError::Invalid(_))
            ),
            "{invalid}"
        );
    }
    let provider = external(languages::Rust.grammar());
    for valid in [
        json!({"pattern":"fn $NAME() {}"}),
        json!({"kind":"function_item", "regex":"^fn"}),
    ] {
        let rule = core(valid);
        let bundled = StructuralRule::compile("rust", &rule).unwrap();
        let supplied = StructuralRule::compile_with(&provider, &rule).unwrap();
        let source = "fn one() {} struct Two;";
        assert_eq!(bundled.matches(source), [Span::new(0, 11)]);
        assert_eq!(supplied.matches(source), bundled.matches(source));
    }
    for invalid in [json!({"pattern":true}), json!({"regex":"["})] {
        let rule = core(invalid);
        assert!(matches!(
            StructuralRule::compile("rust", &rule),
            Err(SourceError::Invalid(_))
        ));
        assert!(matches!(
            StructuralRule::compile_with(&provider, &rule),
            Err(SourceError::Invalid(_))
        ));
    }
    let composite = core(json!({"any": [
        {"kind": "function_item"}, {"kind": "struct_item"}
    ]}));
    let bundled = StructuralRule::compile("rust", &composite).unwrap();
    let external = StructuralRule::compile_with(&provider, &composite).unwrap();
    let source = "fn one() {} struct Two;";
    assert_eq!(bundled.matches(source).len(), 2);
    assert_eq!(external.matches(source), bundled.matches(source));
    let malformed = core(json!({"any": [{"kind": "function_item"}, {"bogus": true}]}));
    assert!(matches!(
        StructuralRule::compile("rust", &malformed),
        Err(SourceError::Invalid(_))
    ));
    assert!(matches!(
        StructuralRule::compile_with(&provider, &malformed),
        Err(SourceError::Invalid(_))
    ));
}

unsafe extern "C" {
    fn tree_sitter_tbv_incompatible() -> *const ();
}
// {test}`requirements.sdk.outlines.errors`
// {test}`requirements.sdk.graph.search.StructuralRule.external`
// {test}`requirements.sdk.outlines.language_provider.parsing`
// {test}`requirements.sdk.graph.search.StructuralRule.external.abi`
// {test}`requirements.sdk.outlines.language_provider.parsing.abi`
#[test]
fn incompatible_grammar_abi_is_an_error_for_outlining_and_rule_compilation() {
    // SAFETY: the build script generates this fixture from the bundled grammar,
    // changing only its declared ABI to exercise the runtime's version check.
    let provider = external(unsafe { LanguageFn::from_raw(tree_sitter_tbv_incompatible) });
    for rule in [
        core(json!({"kind":"word"})),
        core(json!({"pattern":"hello"})),
    ] {
        assert!(
            matches!(StructuralRule::compile_with(&provider, &rule), Err(SourceError::Invalid(message)) if message.contains("grammar"))
        );
    }
    assert!(OutlineContent::from_source_with(&Cache::new(), &provider, "bad", "".into()).is_err());
}

// {test}`requirements.sdk.outlines.errors`
// {test}`requirements.sdk.outlines.language_provider.recovery.diagnostic`
// {test}`requirements.sdk.outlines.Outline`
// {test}`requirements.sdk.graph.search.StructuralRule.external`
// {test}`requirements.sdk.outlines.language_provider.recovery`
// {test}`requirements.sdk.outlines.language_provider.structural_search`
// {test}`requirements.sdk.outlines.language_provider.recovery.merge`
// {test}`requirements.sdk.outlines.language_provider.recovery.extraction_error`
// {test}`requirements.sdk.outlines.language_provider.parsing.empty`
// {test}`requirements.sdk.outlines.language_provider.structural_search.recovery`
#[test]
fn recovered_trees_reach_providers_and_diagnostics_merge_by_line() {
    let source = "fn intact() {}\n\nfn broken(\n";
    let mut provider = external(tree_sitter_rust::LANGUAGE);
    let recovered = parse(&provider, source);
    let error = recovered.outline().diagnostic.clone().unwrap();
    assert!(error.message.starts_with("syntax error"));
    assert_eq!(error.line, 3);
    for (line, parsing_wins) in [(1, false), (3, true), (4, true)] {
        provider.diagnostic = Some(OutlineError::new(line, "provider warning".into()));
        let result = parse(&provider, source);
        assert_eq!(
            result.outline().diagnostic,
            if parsing_wins {
                Some(error.clone())
            } else {
                provider.diagnostic.clone()
            }
        );
    }
    provider.diagnostic = None;
    assert!(parse(&provider, "").outline().diagnostic.is_none());
    provider.diagnostic = Some(OutlineError::new(1, "provider only".into()));
    assert_eq!(
        parse(&provider, "").outline().diagnostic,
        provider.diagnostic
    );
    provider.fail = true;
    let failure = OutlineContent::from_source_with(&Cache::new(), &provider, "bad", source.into())
        .unwrap_err();
    assert_eq!(failure, OutlineError::new(7, "no usable outline".into()));
    let rule =
        StructuralRule::compile_with(&provider, &core(json!({"kind":"function_item"}))).unwrap();
    assert_eq!(rule.matches(source), [Span::new(0, 14)]);
}

// {test}`requirements.sdk.outlines.Outline`
// {test}`requirements.sdk.outlines.language_provider.recovery`
// {test}`requirements.sdk.outlines.language_provider.recovery.diagnostic`
#[test]
fn missing_nodes_and_multiple_errors_preserve_earliest_byte_diagnostic() {
    for source in [
        "fn first() { let x = 1 }\nfn second(\n",
        "fn first(\n\nfn second(\n",
    ] {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        let mut nodes = vec![tree.root_node()];
        let mut errors = vec![];
        while let Some(node) = nodes.pop() {
            if node.is_error() || node.is_missing() {
                errors.push(node.start_byte());
            }
            nodes.extend(node.children(&mut node.walk()));
        }
        let byte = *errors.iter().min().unwrap();
        let result = parse(&external(tree_sitter_rust::LANGUAGE), source);
        assert_eq!(
            result.outline().diagnostic.as_ref().unwrap().line,
            source[..byte].bytes().filter(|b| *b == b'\n').count() + 1
        );
    }
}

// {test}`requirements.sdk.graph.search.StructuralRule.compile`
// {test}`requirements.sdk.outlines.language_provider.parsing`
// {test}`requirements.sdk.sources.plain-text.grammar`
// {test}`requirements.sdk.sources.plain-text.grammar.lines`
// {test}`requirements.sdk.sources.plain-text.grammar.words`
// {test}`requirements.sdk.sources.plain-text.items`
// {test}`requirements.sdk.sources.plain-text.structural_search`
// {test}`requirements.sdk.sources.plain-text.grammar.document_span`
// {test}`requirements.sdk.sources.plain-text.grammar.acceptance`
// {test}`requirements.sdk.sources.plain-text.grammar.lines.terminators`
// {test}`requirements.sdk.sources.plain-text.grammar.lines.span`
#[test]
fn plain_grammar_preserves_boundaries_and_unicode_words() {
    for source in [
        "",
        " \t\r\n\n",
        "  hello, world!  \r\n\r\n\tend\r",
        "é\u{a0}🦀\u{2028}x\r y\nlast",
        "\0\u{feff}\n",
    ] {
        let tree = tree(source);
        let root = tree.root_node();
        assert!(!root.has_error(), "{source:?}: {}", root.to_sexp());
        assert_eq!(root.kind(), "document");
        assert_eq!(root.byte_range(), 0..source.len());
        let expected_lines: Vec<_> = source
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .filter(|line| !line.trim().is_empty())
            .collect();
        let lines: Vec<_> = root.named_children(&mut tree.walk()).collect();
        assert_eq!(lines.len(), expected_lines.len());
        for (line, expected) in lines.iter().zip(expected_lines) {
            assert_eq!(line.kind(), "line");
            // A final lone CR belongs to its line; split('\n') above only
            // strips CR for comparison when the source has a terminator.
            let actual = &source[line.byte_range()];
            assert_eq!(actual.strip_suffix('\r').unwrap_or(actual), expected);
            let words: Vec<_> = line
                .named_children(&mut line.walk())
                .map(|word| {
                    assert_eq!(word.kind(), "word");
                    &source[word.byte_range()]
                })
                .collect();
            assert_eq!(words, actual.split_whitespace().collect::<Vec<_>>());
        }
        let outlined = parse(&languages::PlainText, source);
        assert_eq!(outlined.outline().items.len(), lines.len() + 1);
        assert!(outlined.outline().diagnostic.is_none());
        for (kind, expected) in [
            ("document", vec![Span::new(0, source.len())]),
            (
                "line",
                lines
                    .iter()
                    .map(|n| Span::new(n.start_byte(), n.end_byte()))
                    .collect(),
            ),
        ] {
            let rule = StructuralRule::compile("plain-text", &core(json!({"kind":kind}))).unwrap();
            assert_eq!(rule.matches(source), expected);
        }
    }
    let source = "  a!  \r\n\tb?\r";
    let rule = StructuralRule::compile("plain-text", &core(json!({"kind":"line"}))).unwrap();
    assert_eq!(rule.matches(source), [Span::new(0, 6), Span::new(8, 12)]);
    let words = StructuralRule::compile("plain-text", &core(json!({"kind":"word"}))).unwrap();
    assert_eq!(words.matches(source), [Span::new(2, 4), Span::new(9, 11)]);
}

// {test}`requirements.sdk.sources.plain-text.structural_search`
// {test}`requirements.sdk.sources.plain-text.grammar.acceptance`
// {test}`requirements.sdk.sources.plain-text.grammar.words`
#[test]
fn plain_grammar_whitespace_classification_matches_rust() {
    let whitespace: String = (0..=0x10ffff)
        .filter_map(char::from_u32)
        .filter(|c| c.is_whitespace() && *c != '\n')
        .collect();
    let source = format!("{whitespace}word{whitespace}more{whitespace}");
    let parsed = tree(&source);
    assert!(!parsed.root_node().has_error());
    let words = StructuralRule::compile("plain-text", &core(json!({"kind":"word"}))).unwrap();
    assert_eq!(
        words
            .matches(&source)
            .iter()
            .map(|s| &source.as_str()[*s])
            .collect::<Vec<_>>(),
        ["word", "more"]
    );
}

// {test}`requirements.sdk.sources.plain-text.fingerprints`
// {test}`requirements.sdk.outlines.independent`
// {test}`requirements.sdk.outlines.node_contents`
// {test}`requirements.sdk.outlines.node_contents.fingerprint`
// {test}`requirements.sdk.outlines.node_contents.own_hash`
#[test]
fn selected_fingerprints_ignore_unrelated_items() {
    let provider = external(tree_sitter_json::LANGUAGE);
    let before = parse(&provider, r#"{"a":1,"b":2}"#);
    let after = parse(&provider, r#"{"a":1,"b":3}"#);
    assert_eq!(
        before.select("pair[p0]").unwrap().fingerprint(),
        after.select("pair[p0]").unwrap().fingerprint()
    );
    assert_ne!(
        before.select("pair[p1]").unwrap().fingerprint(),
        after.select("pair[p1]").unwrap().fingerprint()
    );
    assert_eq!(before.fingerprint(), after.fingerprint());
    assert_ne!(before.structural_hash(), after.structural_hash());
    let plain = parse(&languages::PlainText, "one two\nother\n");
    let changed = parse(&languages::PlainText, "\t one  two \r\nchanged\n");
    let selector = &plain.outline().items[1].selector;
    assert_eq!(
        plain.select(selector).unwrap().fingerprint(),
        changed.select(selector).unwrap().fingerprint()
    );
    assert_eq!(plain.fingerprint(), changed.fingerprint());
    assert_ne!(plain.structural_hash(), changed.structural_hash());
}

// {test}`requirements.sdk.graph.search.source_scope.under`
// {test}`requirements.sdk.graph.search.StructuralQuery.new`
// {test}`requirements.sdk.graph.search.StructuralQuery`
// {test}`requirements.sdk.sources.provider_defaults`
// {test}`requirements.sdk.sources.plain-text.structural_search`
// {test}`requirements.sdk.sources.plain-text.structural_search.files`
// {test}`requirements.sdk.graph.search.StructuralQuery.scope`
// {test}`requirements.sdk.graph.search.StructuralRule.project_search`
#[tokio::test]
async fn plain_project_search_selects_fallback_files_within_scope() {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in [
        ("README", "hello!"),
        ("notes.txt", "hello!"),
        ("odd.xyz", "hello!"),
        ("code.rs", "fn hello() {}"),
        ("code.RS", "fn hello() {}"),
        ("doc.md", "hello!"),
    ] {
        std::fs::write(dir.path().join(file), text).unwrap();
    }
    let sources = Sources::new(dir.path());
    let query = StructuralQuery::new("plain-text".into(), core(json!({"kind":"word"})));
    let result = sources.search_structure(&query).await.unwrap();
    let paths: std::collections::BTreeSet<_> = result
        .matches
        .iter()
        .map(|m| m.node.path.to_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["README", "notes.txt", "odd.xyz"].into_iter().collect()
    );
    assert!(result.complete);
    let scoped = StructuralQuery::new("plain-text".into(), core(json!({"kind":"word"})))
        .scope(trust_but_verify::sources::SourceScope::under("notes.txt"));
    let result = sources.search_structure(&scoped).await.unwrap();
    assert_eq!(result.matches.len(), 1);
    assert_eq!(result.matches[0].node.path.to_str(), Some("notes.txt"));
    assert_eq!(result.matches[0].excerpt, "hello!");
}

// {test}`requirements.sdk.outlines.errors.selection`
// {test}`requirements.sdk.graph.search.StructuralRule.external`
// {test}`requirements.sdk.outlines.language_provider.parsing`
// {test}`requirements.sdk.outlines.language_provider.parsing.syntax_only`
// {test}`requirements.sdk.outlines.language_provider.parsing.input`
#[test]
fn providers_receive_unexpanded_syntax_without_elaboration() {
    const SOURCE: &str = "macro_rules! make { () => { fn generated() {} } }\nmake!();";
    #[derive(Clone)]
    struct Unexpanded;
    impl OutlineLang for Unexpanded {
        fn name(&self) -> &str {
            "unexpanded"
        }
        fn extensions(&self) -> &[&str] {
            &[]
        }
        fn grammar(&self) -> LanguageFn {
            tree_sitter_rust::LANGUAGE
        }
        fn fingerprint_scheme(&self) -> &str {
            "unexpanded-v1"
        }
        fn outline(&self, source: &str, tree: &tree_sitter::Tree) -> Result<Outline, OutlineError> {
            assert_eq!(source, SOURCE);
            assert_eq!(
                tree.root_node().utf8_text(source.as_bytes()).unwrap(),
                SOURCE
            );
            let mut pending = vec![tree.root_node()];
            let mut kinds = Vec::new();
            while let Some(node) = pending.pop() {
                kinds.push(node.kind());
                pending.extend(node.named_children(&mut node.walk()));
            }
            assert!(kinds.contains(&"macro_definition"));
            assert!(kinds.contains(&"macro_invocation"));
            assert!(!kinds.contains(&"function_item"));
            Ok(Outline::new(vec![OutlineItem::new(
                "".into(),
                "".into(),
                Span::new(0, source.len()),
                source.into(),
            )]))
        }
    }
    assert_eq!(parse(&Unexpanded, SOURCE).outline().items.len(), 1);
    let invocation = StructuralRule::compile_with(
        &Unexpanded,
        json!({"rule": {"kind": "macro_invocation"}})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(invocation.matches(SOURCE).len(), 1);
    let generated = StructuralRule::compile_with(
        &Unexpanded,
        json!({"rule": {"kind": "function_item"}})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    assert!(generated.matches(SOURCE).is_empty());
    let bundled = parse(&languages::Rust, SOURCE);
    assert!(bundled.select("fn[generated]").is_err());
    let unresolved = parse(&languages::Rust, "fn typed() -> Unknown { unresolved() }");
    assert!(unresolved.outline().diagnostic.is_none());
    assert!(unresolved.select("fn[typed]").is_ok());
}
