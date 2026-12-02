// udev's rules (/etc/udev/rules.d/*.rules): on a line, pairs of a key,
// an operator and a quoted value, with commas between; `#` a comment; a
// line ended with `\` goes on with the next. Olo's own: no grammar for
// it is published.
export default grammar({
  name: "udev",
  extras: _ => [/[ \t\r]/, /\\\r?\n/],
  rules: {
    rules: $ => seq(repeat(choice($._newline, seq($._line, $._newline))), optional($._line)),
    _newline: _ => /\n/,
    _line: $ => choice($.comment, $.rule),
    comment: _ => token(seq("#", /[^\n]*/)),
    rule: $ => seq($.pair, repeat(seq(",", $.pair)), optional(",")),
    pair: $ => seq($.key, optional($.attribute), $.operator, $.value),
    key: _ => /[A-Z_]+/,
    attribute: _ => token.immediate(seq("{", /[^}\n]*/, "}")),
    operator: _ => choice("==", "!=", "=", "+=", "-=", ":="),
    value: $ => seq('"', repeat(choice($._text, $.escape, $.substitution)), token.immediate('"')),
    _text: _ => token.immediate(prec(-1, choice(/[^"\\$%\n]+/, "$", "%"))),
    escape: _ => token.immediate(/\\[^\n]/),
    substitution: _ => token.immediate(choice("%%", "$$", seq("%", /[a-zA-Z]/, optional(seq("{", /[^}\n]*/, "}"))), seq("$", /[a-z]+/, optional(seq("{", /[^}\n]*/, "}"))))),
  },
});
