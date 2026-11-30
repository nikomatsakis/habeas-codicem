use trust_but_verify::domain::NodeContents;
use trust_but_verify::outline::{OutlineContent, OutlineLang, languages};
#[path = "support/stored_graph.rs"]
mod stored_graph;
type Cache = trust_but_verify::domain::ValidationCache<stored_graph::StoredGraph>;

// {test}`requirements.sdk.outlines.outline_file`
// {test}`requirements.sdk.outlines.language_provider.name`
// {test}`requirements.sdk.outlines.name_for_path`
// {test}`requirements.sdk.outlines.defaults.extensions`
// {test}`requirements.sdk.outlines.defaults.case_insensitive`
#[test]
fn file_loading_and_name_lookup_agree_for_every_claimed_extension() {
    fn check<L: OutlineLang>(language: L, expected_name: &str, source: &str, selector: &str) {
        assert_eq!(language.name(), expected_name);
        let directory = tempfile::tempdir().unwrap();
        for extension in language.extensions() {
            for spelling in [extension.to_string(), extension.to_uppercase()] {
                let path = directory.path().join(format!("source.{spelling}"));
                assert_eq!(languages::name_for_path(&path), language.name());
                std::fs::write(&path, source).unwrap();
                let content = OutlineContent::from_path(&Cache::new(), &path).unwrap();
                assert_eq!(content.language(), language.name());
                assert_eq!(content.text(), source);
                assert_eq!(content.id().selector, "");
                assert!(content.select(selector).is_ok(), "{path:?}: {selector}");
                let supplied =
                    OutlineContent::from_source(&Cache::new(), &path, source.into()).unwrap();
                assert_eq!(content.fingerprint(), supplied.fingerprint());
                assert_eq!(
                    content
                        .outline()
                        .items
                        .iter()
                        .map(|item| (&item.selector, &item.kind, item.span))
                        .collect::<Vec<_>>(),
                    supplied
                        .outline()
                        .items
                        .iter()
                        .map(|item| (&item.selector, &item.kind, item.span))
                        .collect::<Vec<_>>()
                );
            }
        }
    }
    assert_eq!(languages::PlainText.name(), "plain-text");
    check(languages::Rust, "rust", "fn f() {}", "fn[f]");
    check(
        languages::Python,
        "python",
        "def f():\n    pass\n",
        "def[f]",
    );
    check(
        languages::TypeScript,
        "typescript",
        "function f() {}",
        "function[f]",
    );
    check(languages::Tsx, "tsx", "function f() {}", "function[f]");
    check(
        languages::Markdown,
        "markdown",
        "# Heading\ntext\n",
        "section[Heading]",
    );
    check(languages::Css, "css", "a {}", "rule[a]");
    check(languages::Toml, "toml", "key = 1\n", "pair[key]");
    check(languages::Yaml, "yaml", "key: value\n", "pair[key]");
}

// {test}`requirements.sdk.outlines.errors.file_read`
#[test]
fn an_empty_file_is_successfully_loaded_and_a_missing_file_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.txt");
    assert!(OutlineContent::from_path(&Cache::new(), &path).is_err());
    std::fs::write(&path, "").unwrap();
    let empty = OutlineContent::from_path(&Cache::new(), &path).unwrap();
    assert_eq!(empty.text(), "");
    assert_eq!(empty.outline().items.len(), 1);
    assert!(empty.outline().diagnostic.is_none());
}

fn selected(file: &str, source: &str, selector: &str) -> OutlineContent {
    OutlineContent::from_source(&Cache::new(), file, source.into())
        .unwrap()
        .select(selector)
        .unwrap()
}

// {test}`requirements.sdk.outlines.node_contents.fingerprint`
// {test}`requirements.sdk.sources.python.items`
#[test]
fn decorators_change_the_owner_fingerprint_without_changing_the_parent() {
    let source = "@outer\nclass C:\n    @inner\n    def f(self):\n        pass\n";
    let changed_child = source.replace("@inner", "@replacement");
    let parent = selected("a.py", source, "class[C]");
    assert_eq!(
        parent.fingerprint(),
        selected("a.py", &changed_child, "class[C]").fingerprint()
    );
    assert_ne!(
        selected("a.py", source, "class[C]/def[f]").fingerprint(),
        selected("a.py", &changed_child, "class[C]/def[f]").fingerprint()
    );
    for changed_owner in [
        source.replace("@outer", "@other"),
        source.replace("@outer\n", ""),
    ] {
        assert_ne!(
            parent.fingerprint(),
            selected("a.py", &changed_owner, "class[C]").fingerprint()
        );
        assert_ne!(
            parent.structural_hash(),
            selected("a.py", &changed_owner, "class[C]").structural_hash()
        );
    }
}

// {test}`requirements.sdk.sources.plain-text.fingerprints`
// {test}`requirements.sdk.sources.plain-text.items.selectors`
#[test]
fn plain_text_word_order_changes_structural_and_identity_hashes() {
    let first = OutlineContent::from_source(&Cache::new(), "a.txt", "two words".into()).unwrap();
    let second = OutlineContent::from_source(&Cache::new(), "a.txt", "words two".into()).unwrap();
    assert_ne!(
        first.outline().items[1].structural_hash,
        second.outline().items[1].structural_hash
    );
    assert_ne!(
        first.outline().items[1].selector,
        second.outline().items[1].selector
    );
}

// {test}`requirements.sdk.sources.python.fingerprints`
#[test]
fn python_hashes_preserve_word_and_expression_order() {
    for (before, after) in [
        (
            "def f():\n    return 'two words'\n",
            "def f():\n    return 'words two'\n",
        ),
        (
            "def f():\n    '''two words'''\n",
            "def f():\n    '''words two'''\n",
        ),
        (
            "def f():\n    first()\n    second()\n",
            "def f():\n    second()\n    first()\n",
        ),
    ] {
        assert_ne!(
            selected("a.py", before, "def[f]").structural_hash(),
            selected("a.py", after, "def[f]").structural_hash()
        );
    }
}

// {test}`requirements.sdk.graph.search.StructuralQuery.scope`
// {test}`requirements.sdk.graph.search.source_scope.components`
#[tokio::test]
async fn structural_directory_scope_excludes_similarly_named_siblings() {
    use trust_but_verify::sources::{SourceScope, Sources, StructuralQuery};
    let root = tempfile::tempdir().unwrap();
    for path in ["src/one.rs", "src/nested/two.rs", "src-old/three.rs"] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "fn f() {}\n").unwrap();
    }
    let query = StructuralQuery::new(
        "rust".into(),
        serde_json::json!({"rule":{"kind":"function_item"}})
            .as_object()
            .unwrap()
            .clone(),
    )
    .scope(SourceScope::under("src"));
    let found = Sources::new(root.path())
        .search_structure(&query)
        .await
        .unwrap();
    let mut paths = found
        .matches
        .iter()
        .map(|m| m.node.path.to_str().unwrap())
        .collect::<Vec<_>>();
    paths.sort();
    assert_eq!(paths, ["src/nested/two.rs", "src/one.rs"]);
}

// {test}`requirements.sdk.outlines.source_spans.composition`
#[test]
fn multiline_redacted_portions_retain_their_own_newlines() {
    use trust_but_verify::outline::Span;
    let label = "RSA PRIVATE KEY";
    let source = format!(
        "-----BEGIN {label}-----\n{}\n{}\n-----END {label}-----\n",
        "MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gun",
        "VTLw7onLRnrq0/IzW7yWR7QkrmBL7jTKEn5u+qKhbwKfBstIs+bMY2Zkp18gnTxK"
    );
    let content =
        OutlineContent::from_source(&Cache::new(), "key.txt", source.clone().into()).unwrap();
    let breaks = source
        .match_indices('\n')
        .map(|(byte, _)| byte)
        .collect::<Vec<_>>();
    let whole = content
        .source_span_redacted(Span::new(0, source.len()))
        .unwrap();
    assert!(whole.contains("[REDACTED:Private Key Block]"));
    assert_eq!(
        content
            .source_span_redacted(Span::new(0, breaks[0]))
            .unwrap(),
        "[REDACTED:Private Key Block]"
    );
    assert_eq!(
        content
            .source_span_redacted(Span::new(breaks[0], breaks[1]))
            .unwrap(),
        "\n"
    );
    assert_eq!(
        content
            .source_span_redacted(Span::new(breaks[0] + 1, breaks[1]))
            .unwrap(),
        ""
    );
    assert_eq!(
        content
            .source_span_redacted(Span::new(breaks[0] + 1, breaks[1] + 1))
            .unwrap(),
        "\n"
    );
    let split = breaks[1];
    assert_eq!(
        format!(
            "{}{}",
            content.source_span_redacted(Span::new(0, split)).unwrap(),
            content
                .source_span_redacted(Span::new(split, source.len()))
                .unwrap()
        ),
        whole
    );
}

// {test}`requirements.sdk.outlines.outline_file`
// {test}`requirements.sdk.outlines.language_provider.recovery`
#[test]
fn file_loading_preserves_intact_items_with_missing_syntax() {
    let source = "fn incomplete() { let x = 1 }\nfn intact() {}\n";
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    let mut pending = vec![tree.root_node()];
    let mut missing = false;
    while let Some(node) = pending.pop() {
        missing |= node.is_missing();
        pending.extend(node.children(&mut node.walk()));
    }
    assert!(missing);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recovered.rs");
    std::fs::write(&path, source).unwrap();
    let content = OutlineContent::from_path(&Cache::new(), &path).unwrap();
    assert!(content.outline().diagnostic.is_some());
    assert!(content.select("fn[intact]").is_ok());
}
