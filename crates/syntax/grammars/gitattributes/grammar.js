// Git's attributes files (.gitattributes): a pattern and the attributes
// of the files it names (`text`, `-diff`, `!eol`, `eol=lf`), or
// `[attr]name` defining a macro. Olo's own: the published grammar is
// bound to a tree-sitter of 2023.
export default grammar({
  name: "gitattributes",
  extras: _ => [/[ \t\r]/],
  rules: {
    file: $ => seq(repeat(choice($._newline, seq($._line, $._newline))), optional($._line)),
    _newline: _ => /\n/,
    _line: $ => choice($.comment, $.rule, $.macro),
    comment: _ => token(prec(2, seq("#", /[^\n]*/))),
    rule: $ => seq($.pattern, repeat($.attribute)),
    macro: $ => seq($.macro_tag, $.name, repeat($.attribute)),
    macro_tag: _ => token(prec(2, "[attr]")),
    pattern: _ => choice(token(seq('"', repeat(choice(/[^"\\\n]/, /\\[^\n]/)), '"')), token(prec(-1, /[^\s"][^\s]*/))),
    attribute: $ => seq(optional(choice($.unset, $.unspecified)), $.name, optional(seq(token.immediate("="), $.value))),
    unset: _ => "-",
    unspecified: _ => "!",
    name: _ => /[A-Za-z0-9_][A-Za-z0-9_.\-]*/,
    value: _ => token.immediate(/[^\s]+/),
  },
});
