// EBNF with implicit or comma-separated concatenation, as used in Alloy's
// GRAMMAR.ebnf. Comments can nest and quoted metacharacters are terminals.
export default grammar({
  name: "ebnf",
  extras: $ => [/\s/, $.comment],
  rules: {
    grammar: $ => repeat($.production),
    production: $ => seq(field("name", $.identifier), choice("=", "::="), $._body, choice(";", ".")),
    _body: $ => repeat1(choice(
      $.identifier, $.terminal, $.count, $.special_sequence, $.operator,
      seq("(", $._body, ")"), seq("[", $._body, "]"), seq("{", $._body, "}"),
    )),
    identifier: _ => /[a-zA-Z_][a-zA-Z0-9_-]*/,
    terminal: _ => choice(/"[^"\n]*"/, /'[^'\n]*'/),
    count: _ => /[0-9]+/,
    special_sequence: _ => /\?[^?]*\?/,
    operator: _ => choice("|", ",", "-", "*"),
    comment: $ => seq("(*", repeat(choice($.comment, /[^(*]+/, "(", "*")), "*)"),
  },
});
