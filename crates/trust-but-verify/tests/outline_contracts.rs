use trust_but_verify::domain::NodeContents;
use trust_but_verify::outline::{OutlineContent, OutlineLang, languages};
#[path = "support/stored_graph.rs"]
mod stored_graph;
type Cache = trust_but_verify::domain::ValidationCache<stored_graph::StoredGraph>;

// {test}`requirements.sdk.sources.markdown.sections`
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
            let mixed: String = extension
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    if i % 2 == 0 {
                        c.to_ascii_uppercase()
                    } else {
                        c.to_ascii_lowercase()
                    }
                })
                .collect();
            for spelling in [extension.to_string(), extension.to_uppercase(), mixed] {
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

// {test}`requirements.sdk.graph.search.source_scope.under`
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

// {test}`requirements.sdk.outlines.source_spans.redacted`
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

// {test}`requirements.sdk.outlines.language_provider.recovery.limits`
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

// {test}`requirements.sdk.sources.typescript.items`
#[test]
fn anonymous_default_exports_have_hash_selectors_in_typescript_and_tsx() {
    for extension in ["ts", "tsx"] {
        for (source, kind) in [
            ("export default function() {}", "function"),
            ("export default function*() {}", "function"),
            ("export default class {}", "class"),
        ] {
            let content =
                OutlineContent::from_source(&Cache::new(), format!("a.{extension}"), source.into())
                    .unwrap();
            let items: Vec<_> = content
                .outline()
                .items
                .iter()
                .filter(|i| i.kind == kind)
                .collect();
            assert_eq!(items.len(), 1, "{extension}: {source}");
            let selector = &items[0].selector;
            let hash = selector.strip_prefix(&format!("{kind}@")).unwrap();
            assert_eq!(hash.len(), 12);
            // These fixtures have no outline descendants, so their structural
            // and identity hashes coincide.
            assert_eq!(hash, &items[0].structural_hash[..12]);
            assert!(
                hash.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert!(content.select(selector).is_ok());
        }
    }
}

// {test}`requirements.sdk.sources.markdown.fingerprints`
#[test]
fn markdown_paragraph_hash_uses_sha256_of_tagged_structural_encoding() {
    use sha2::{Digest, Sha256};
    let content = OutlineContent::from_source(&Cache::new(), "a.md", "one two\n".into()).unwrap();
    let paragraph = content
        .outline()
        .items
        .iter()
        .find(|i| i.kind == "paragraph")
        .unwrap();
    let mut bytes = Vec::new();
    for (tag, text) in [
        (b'K', "paragraph"),
        (b'K', "inline"),
        (b'T', "one"),
        (b'T', "two"),
    ] {
        bytes.push(tag);
        bytes.extend_from_slice(&(text.len() as u64).to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
    }
    bytes.extend_from_slice(b"EE");
    assert_eq!(
        paragraph.structural_hash,
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
}

// {test}`requirements.sdk.outlines.language_provider.fingerprint_scheme.version`
#[test]
fn bundled_fingerprint_schemes_pin_structural_compatibility_vectors() {
    // These vectors guard representative calculations and their scheme names.
    // Scheme changes are a provider-maintenance obligation, not a runtime
    // operation: TBV cannot detect an arbitrary external algorithm change.
    // A test of a fixture that chooses its own new scheme would only test that
    // fixture's choice; retention of the supplied scheme is tested separately.
    for (file, source, scheme, digest) in [
        (
            "a.rs",
            "fn f() {}",
            "rust-structural-v1:own-v1",
            "96a119aac24333f8e8f234cbe007cd318107a01c4e718cd0ecde19d134a53003",
        ),
        (
            "a.py",
            "def f():\n    pass\n",
            "python-structural-v1:own-v1",
            "649a84e7471541581bc15074d027b09843f7e62576e2caae18cd38529de4b2b0",
        ),
        (
            "a.ts",
            "export default function() {}",
            "typescript-structural-v3:own-v1",
            "01d6b12e0b5ae43e8c94a66ec82d34767abb39636703a61dd53e76992a645b44",
        ),
        (
            "a.tsx",
            "export default class {}",
            "tsx-structural-v3:own-v1",
            "cbb472d786a5c8b5a764e24563c86719759170b3cbdca3622d4a4cf6aeb1c5eb",
        ),
        (
            "a.md",
            "one two\n",
            "markdown-structural-v1:own-v1",
            "c799f9b95e963354e0c429a77da2efb71150543cf2da9bfba29cda249eb72d1f",
        ),
        (
            "a.css",
            "a { color: red; }",
            "css-structural-v1:own-v1",
            "706579235e1adf013d8e3dc8381cebf117971ee0ee18818ef4ea69dbabfa824c",
        ),
        (
            "a.toml",
            "key = 1\n",
            "toml-structural-v1:own-v1",
            "833edc25616def7762355c9a529c1a27918f5f7463240f7592375508afbec30b",
        ),
        (
            "a.yaml",
            "key: value\n",
            "yaml-structural-v1:own-v1",
            "469a78985ef9922d11c72f26263ccf8ddc648b60addac2836b8bc097b236b62f",
        ),
        (
            "a.txt",
            "one two\n",
            "plain-text-structural-v1:own-v1",
            "44ddb931e37ade9f2a9d3bad790808ebd6069a7b6ad1062d3bfaa48d1675a3f9",
        ),
    ] {
        let content = OutlineContent::from_source(&Cache::new(), file, source.into()).unwrap();
        assert_eq!(content.fingerprint().scheme, scheme, "{file}");
        assert_eq!(
            content.structural_hash(),
            digest,
            "{scheme}: structural encoding changed; review the scheme version"
        );
    }
}

// {test}`requirements.sdk.outlines.selector_syntax.ordinals`
// {test}`requirements.sdk.outlines.selector_syntax.encoding`
// {test}`requirements.sdk.sources.typescript.items`
#[test]
fn typescript_construct_kinds_encoded_names_and_duplicate_order() {
    let source = r#"
function ordinary() {}
function* generated() {}
declare function signed(): void;
class C { method() {} "a/b% @[]#"() {} }
abstract class Abstract { abstract run(): void; }
interface I { method(): void; }
type T = number;
enum E { One }
namespace N {
    const f = function Nested() {};
    const g = function* Gen() {};
    const c = class Inner { method() {} };
}
declare module "remote" {}
function repeated() { first(); }
function repeated() { second(); }
"#;
    let expected = [
        ("", ""),
        ("function[ordinary]", "function"),
        ("function[generated]", "function"),
        ("function[signed]", "function"),
        ("class[C]", "class"),
        ("class[C]/method[method]", "method"),
        ("class[C]/method[\"a%2Fb%25%20%40%5B%5D%23\"]", "method"),
        ("class[Abstract]", "class"),
        ("class[Abstract]/method[run]", "method"),
        ("interface[I]", "interface"),
        ("interface[I]/method[method]", "method"),
        ("type[T]", "type"),
        ("enum[E]", "enum"),
        ("namespace[N]", "namespace"),
        ("namespace[N]/function[Nested]", "function"),
        ("namespace[N]/function[Gen]", "function"),
        ("namespace[N]/class[Inner]", "class"),
        ("namespace[N]/class[Inner]/method[method]", "method"),
        ("namespace[\"remote\"]", "namespace"),
        ("function[repeated]#1", "function"),
        ("function[repeated]#2", "function"),
    ];
    for path in ["source.ts", "source.tsx"] {
        let content = OutlineContent::from_source(&Cache::new(), path, source.into()).unwrap();
        assert_eq!(content.outline().diagnostic, None);
        assert_eq!(
            content
                .outline()
                .items
                .iter()
                .map(|i| (i.selector.as_str(), i.kind.as_str()))
                .collect::<Vec<_>>(),
            expected,
            "{path}"
        );
        for (selector, _) in expected {
            assert!(content.select(selector).is_ok(), "{path}: {selector}");
        }
        assert_eq!(
            content.select("function[repeated]#1").unwrap().text(),
            "function repeated() { first(); }"
        );
        assert_eq!(
            content.select("function[repeated]#2").unwrap().text(),
            "function repeated() { second(); }"
        );
    }
}

// {test}`requirements.sdk.sources.typescript.items`
#[test]
fn unnamed_non_arrow_expressions_have_nested_identity_selectors() {
    for path in ["source.ts", "source.tsx"] {
        for (expression, kind) in [
            ("function() {}", "function"),
            ("function*() {}", "function"),
            ("class {}", "class"),
        ] {
            let source = format!("function outer() {{ const value = {expression}; }}");
            let content = OutlineContent::from_source(&Cache::new(), path, source.into()).unwrap();
            assert_eq!(content.outline().items.len(), 3);
            let item = &content.outline().items[2];
            assert_eq!(item.kind, kind);
            assert_eq!(
                item.selector,
                format!("function[outer]/{kind}@{}", &item.structural_hash[..12])
            );
            assert_eq!(content.select(&item.selector).unwrap().text(), expression);
        }
    }
}

// {test}`requirements.sdk.outlines.node_contents.fingerprint`
// {test}`requirements.sdk.sources.typescript.items.arrows`
#[test]
fn arrows_are_transparent_and_follow_enclosing_item_fingerprints() {
    for path in ["source.ts", "source.tsx"] {
        for (source, owner, selectors) in [
            ("const f = () => 1;", "", vec![""]),
            (
                "function outer() { const f = () => { function inner() {} return 1; }; }",
                "function[outer]",
                vec!["", "function[outer]", "function[outer]/function[inner]"],
            ),
            (
                "class C { method() { const f = () => 1; } }",
                "class[C]/method[method]",
                vec!["", "class[C]", "class[C]/method[method]"],
            ),
        ] {
            let cache = Cache::new();
            let original = OutlineContent::from_source(&cache, path, source.into()).unwrap();
            assert_eq!(
                original
                    .outline()
                    .items
                    .iter()
                    .map(|i| i.selector.as_str())
                    .collect::<Vec<_>>(),
                selectors
            );
            for comment in ["/* ordinary */", "/** documentation */", "// line comment"] {
                let commented = OutlineContent::from_source(
                    &cache,
                    path,
                    source.replace("=>", &format!("=> {comment}\n")).into(),
                )
                .unwrap();
                assert_eq!(
                    original.select(owner).unwrap().fingerprint(),
                    commented.select(owner).unwrap().fingerprint(),
                    "{path}: {comment}"
                );
            }
            let edited =
                OutlineContent::from_source(&cache, path, source.replace('1', "2").into()).unwrap();
            assert_ne!(
                original.select(owner).unwrap().fingerprint(),
                edited.select(owner).unwrap().fingerprint()
            );
            if owner == "function[outer]" {
                let child_edit = OutlineContent::from_source(
                    &cache,
                    path,
                    source
                        .replace("inner() {}", "inner() { changed(); }")
                        .into(),
                )
                .unwrap();
                assert_eq!(
                    original.select(owner).unwrap().fingerprint(),
                    child_edit.select(owner).unwrap().fingerprint()
                );
                assert_ne!(
                    original
                        .select("function[outer]/function[inner]")
                        .unwrap()
                        .fingerprint(),
                    child_edit
                        .select("function[outer]/function[inner]")
                        .unwrap()
                        .fingerprint()
                );
            }
        }
    }
}
