// A highlighting grammar for the Alloy language that compiles to Go.
// Blocks and interpolations share the same tokens, including nested strings.
export default grammar({
  name: "alloy",
  word: $ => $.identifier,
  rules: {
    source_file: $ => repeat($._item),
    _item: $ => choice(
      $.comment, $.string, $.raw_string, $.number, $.boolean, $.keyword,
      $.identifier, $.declaration, $.call, $.block, $.parentheses, $.brackets, $.operator,
    ),
    block: $ => seq("{", repeat($._item), "}"),
    parentheses: $ => seq("(", repeat($._item), ")"),
    brackets: $ => seq("[", repeat($._item), "]"),
    // A declaration's name precedes any generic parameters (fn empty<K, V>).
    declaration: $ => prec.right(2, seq(choice("fn", "test", "type"), repeat(seq($.identifier, ".")), field("name", $.identifier))),
    call: $ => prec(1, seq(field("name", $.identifier), $.parentheses)),
    identifier: _ => /[a-zA-Z_][a-zA-Z_0-9]*/,
    keyword: _ => choice(
      "fn", "test", "type", "use", "route", "routes", "guard", "else", "if", "match", "for", "in",
      "while", "break", "continue", "return", "fail", "mut", "with", "where",
      "req", "ens", "par", "race", "scope", "tx", "html", "sql", "assert",
    ),
    boolean: _ => choice("true", "false"),
    number: _ => /0[xX][0-9a-fA-F]+|0[bB][01]+|[0-9]+(\.[0-9]+|ms|s|m)?/,
    comment: _ => token(seq("//", /[^\n]*/)),
    raw_string: _ => /`[^`]*`/,
    string: $ => seq('"', repeat(choice($._string_text, $.escape, $.interpolation)), token.immediate('"')),
    _string_text: _ => token.immediate(choice(/[^"\\$\n]+/, "$")),
    escape: _ => token.immediate(/\\[^\n]/),
    interpolation: $ => seq(token.immediate("${"), repeat($._item), "}"),
    operator: _ => choice(
      "->", "=>", "<-", "|>", "||", "&&", "==", "!=", "<=", ">=", "<<", ">>",
      "..", "??", "++", ",", ";", ":", ".", "|", "?", "!", "=", "<", ">",
      "+", "-", "*", "/", "%", "&", "^",
    ),
  },
});
