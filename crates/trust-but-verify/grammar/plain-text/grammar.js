// {impl}`requirements.sdk.sources.plain-text.grammar`
// {impl}`requirements.sdk.sources.plain-text.grammar.lines`
// {impl}`requirements.sdk.sources.plain-text.grammar.words`
module.exports = grammar({
  name: 'tbv_plain_text',
  extras: _ => [],
  externals: $ => [$._space],
  rules: {
    document: $ => seq(
      repeat(seq(optional(choice($.line, $._space)), $._newline)),
      optional(choice($.line, $._space)),
    ),
    line: $ => seq(optional($._space), $.word, repeat(seq($._space, $.word)), optional($._space)),
    word: _ => /[^\u0009-\u000d\u0020\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+/,
    _newline: _ => /\r?\n/,
  },
});
