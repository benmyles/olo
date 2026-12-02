// Environment files (.env, .env.local): NAME=value a line, the value
// bare or quoted (in double quotes over several lines, with `\n` and
// `${OTHER}` read in it), `#` a comment at the start of a line or after
// a space (`COLOR=#fff` is a value, as Docker and the shell read it).
// Olo's own: no grammar for it is published as a crate.
export default grammar({
  name: "dotenv",
  extras: _ => [/[ \t\r]/],
  rules: {
    file: $ => seq(repeat(choice($._newline, seq($._line, $._newline))), optional($._line)),
    _newline: _ => /\n/,
    _line: $ => choice($.comment, $.assignment),
    comment: _ => token(prec(2, seq("#", /[^\n]*/))),
    assignment: $ => seq(optional($.export), $.name, "=", optional($._value), optional($.comment)),
    export: _ => token(prec(2, seq("export", /[ \t]+/))),
    name: _ => /[A-Za-z_][A-Za-z0-9_.\-]*/,
    _value: $ => choice($.string, $.raw_string, $.bare),
    string: $ => seq('"', repeat(choice($._in_string, $.escape, $.interpolation)), token.immediate('"')),
    _in_string: _ => token.immediate(prec(-1, choice(/[^"\\$]+/, "$"))),
    escape: _ => token.immediate(/\\[^\n]/),
    raw_string: _ => token(seq("'", /[^']*/, "'")),
    bare: $ => seq(choice($._hash_word, $._word, $.interpolation), repeat(choice($._word, $.interpolation))),
    // (Right after the `=`: a `#` there is the value's.)
    _hash_word: _ => token.immediate(prec(3, /#[^\s$]*/)),
    _word: _ => token(prec(-1, choice(/[^\s$"'#][^\s$]*/, "$"))),
    interpolation: _ => token(choice(seq("${", /[^}\n]*/, "}"), /\$[A-Za-z_][A-Za-z0-9_]*/)),
  },
});
