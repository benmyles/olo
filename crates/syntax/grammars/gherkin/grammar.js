// Gherkin (.feature): Cucumber's, SpecFlow's and Reqnroll's scenarios.
// Read a line at a time, as Gherkin is: a keyword and its title, a
// step, a table's row, tags, a comment, a doc string (the one thing
// that spans lines), or the words of a description. English keywords.
// Olo's own: no grammar for it is published as a crate.
export default grammar({
  name: "gherkin",
  extras: _ => [/[ \t\r]/],
  rules: {
    feature: $ => seq(repeat(choice($._newline, seq($._line, $._newline))), optional($._line)),
    _newline: _ => /\n/,
    _line: $ => choice($.comment, $.tags, $.heading, $.step, $.row, $.doc_string, $.description),
    comment: _ => token(prec(3, seq("#", /[^\n]*/))),
    tags: $ => seq(repeat1($.tag), optional($.comment)),
    tag: _ => token(prec(3, /@[^\s@#][^\s@]*/)),
    heading: $ => seq($.keyword, optional($.title)),
    keyword: _ =>
      token(
        prec(
          3,
          seq(choice("Feature", "Business Need", "Ability", "Rule", "Background", "Scenario Outline", "Scenario Template", "Scenario", "Example", "Examples", "Scenarios"), ":"),
        ),
      ),
    title: _ => token(prec(-1, /[^\s][^\n]*/)),
    step: $ => seq($.step_keyword, repeat($._in_step)),
    step_keyword: _ => token(prec(3, seq(choice("Given", "When", "Then", "And", "But", "*"), /[ \t]/))),
    _in_step: $ => choice($.string, $.placeholder, $.number, $._word),
    string: _ => token(seq('"', /[^"\n]*/, '"')),
    placeholder: _ => token(seq("<", /[^<>\s][^<>\n]*/, ">")),
    number: _ => token(prec(1, /-?\d+(\.\d+)?/)),
    _word: _ => token(prec(-1, choice(/[^\s"<]+/, '"', "<"))),
    row: $ => seq("|", repeat(seq(optional($.cell), "|"))),
    cell: _ => token(repeat1(choice(/[^|\n\\]/, /\\[^\n]/))),
    doc_string: _ =>
      token(
        prec(
          3,
          choice(seq('"""', repeat(choice(/[^"]/, /"[^"]/, /""[^"]/)), '"""'), seq("```", repeat(choice(/[^`]/, /`[^`]/, /``[^`]/)), "```")),
        ),
      ),
    description: _ => token(prec(-3, /[^\s][^\n]*/)),
  },
});
