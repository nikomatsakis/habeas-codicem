# Plain-text grammar

The grammar implements the `document`, `line`, and `word` contracts in
`md/requirements/sdk/sources/plain-text.md`. The external scanner preserves lone
CR whitespace while leaving CRLF terminators outside line nodes.

Regenerate the checked-in parser from this directory with Tree-sitter CLI 0.26.3:

```sh
tree-sitter generate --abi 14
```

Cargo compiles the checked-in C files; downstream builds do not run Node or
Tree-sitter CLI. The build script also creates an incompatible-ABI variant in
`OUT_DIR` for the public API rejection test. No parser tables are accessed for
that rejected grammar.
