# Grammars kept here

Every other language's grammar is a crate (`Cargo.toml`). These are the
ones with no crate Olo can use, as tree-sitter grammars like the rest:
`build.rs` compiles each folder's `src/parser.c` (and `src/scanner.c`
where there is one), `src/lib.rs` names its `tree_sitter_NAME`, and its
highlight query is `../queries/NAME.scm`.

**Olo's own** (`grammar.js` is the source; `src/` is generated from it,
checked in so that a build needs neither tree-sitter's CLI nor Node):

- `alloy`: the Go-targeting Alloy programming language (`.al`). The highlighting
  grammar follows its lexer, including nested string interpolations, and groups
  declarations and calls for colouring.
- `ebnf`: production names, references, terminals and nested comments in EBNF,
  including the notation used in Alloy’s `docs/GRAMMAR.ebnf`.
- `gitignore`: Git's ignore files and the many kept in their form
  (`.dockerignore`, `.npmignore`, `.prettierignore`).
- `gitattributes`: `.gitattributes`.
- `dotenv`: `.env`, `.env.local`.
- `gherkin`: `.feature` (Cucumber, SpecFlow, Reqnroll), English keywords.
- `udev`: udev's rules.

After changing a `grammar.js`: `tools/dev/grammars` (it runs
`tree-sitter generate` in each, with the CLI of the `tree-sitter` crate's
version, and keeps only what a build needs), then the crate's tests
(`jato test -p olo-syntax`), which parse a sample of each with no error.
`tools/dev/grammars parse NAME FILE` prints a file's tree.

**Another's, as it publishes it:**

- `just`: `src/` and the query from casey/tree-sitter-just v0.2.0
  (`LICENSE` beside it), unchanged. Its crate (`tree-sitter-just` 0.2.0)
  is bound to tree-sitter 0.25 and names a query file it doesn't ship.
