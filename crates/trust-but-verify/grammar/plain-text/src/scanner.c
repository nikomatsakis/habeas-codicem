#include "tree_sitter/parser.h"

// {impl}`requirements.sdk.sources.plain-text.grammar.lines`
// {impl}`requirements.sdk.sources.plain-text.grammar.words`
// Rust's Unicode White_Space set, excluding the physical line separator LF.
static bool space(int32_t c) {
  return (c >= 9 && c <= 13 && c != 10) || c == 32 || c == 0x85 ||
    c == 0xa0 || c == 0x1680 || (c >= 0x2000 && c <= 0x200a) ||
    c == 0x2028 || c == 0x2029 || c == 0x202f || c == 0x205f || c == 0x3000;
}

void *tree_sitter_tbv_plain_text_external_scanner_create(void) { return NULL; }
void tree_sitter_tbv_plain_text_external_scanner_destroy(void *p) { (void)p; }
unsigned tree_sitter_tbv_plain_text_external_scanner_serialize(void *p, char *b) { (void)p; (void)b; return 0; }
void tree_sitter_tbv_plain_text_external_scanner_deserialize(void *p, const char *b, unsigned n) { (void)p; (void)b; (void)n; }
bool tree_sitter_tbv_plain_text_external_scanner_scan(void *p, TSLexer *lexer, const bool *valid) {
  (void)p;
  if (!valid[0]) return false;
  bool consumed = false;
  lexer->mark_end(lexer);
  while (!lexer->eof(lexer) && space(lexer->lookahead)) {
    bool cr = lexer->lookahead == '\r';
    lexer->advance(lexer, false);
    // Leave both bytes of CRLF to the newline token.
    if (cr && lexer->lookahead == '\n') break;
    consumed = true;
    lexer->mark_end(lexer);
  }
  lexer->result_symbol = 0;
  return consumed;
}
