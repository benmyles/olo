// Git's ignore files (.gitignore, and the many kept in its form:
// .dockerignore, .npmignore, .prettierignore): a pattern a line, `!`
// before one that takes files back, `#` a comment when it starts the
// line. Olo's own: no grammar for it is published as a crate.
export default grammar({
  name: "gitignore",
  extras: _ => [/[ \t\r]/],
  rules: {
    file: $ => seq(repeat(choice($._newline, seq($._line, $._newline))), optional($._line)),
    _newline: _ => /\n/,
    _line: $ => choice($.comment, $.pattern),
    // (Only where a line starts: a `#` further along is the name's.)
    comment: _ => token(prec(2, seq("#", /[^\n]*/))),
    pattern: $ => seq(optional($.negation), repeat1($._part)),
    negation: _ => token(prec(2, "!")),
    _part: $ => choice($.separator, $.wildcard, $.range, $.escape, $._text),
    separator: _ => "/",
    wildcard: _ => choice("**", "*", "?"),
    range: _ => token(seq("[", optional(choice("!", "^")), repeat1(choice(/[^\]\n\\]/, /\\[^\n]/)), "]")),
    escape: _ => /\\[^\n]/,
    _text: _ => token(prec(-1, choice(/[^\s\/*?\[\\]+/, "["))),
  },
});
