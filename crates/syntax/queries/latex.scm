; LaTeX (latex-lsp's grammar, as codebook-tree-sitter-latex, ships no
; queries): Olo's own. A later
; rule wins over an earlier one for the same node.

[
  (line_comment)
  (block_comment)
  (comment_environment)
] @comment

; Every command: the ones the grammar knows by name (`\section`,
; `\usepackage`, `\begin`) are a node's `command`, the rest a name.
(_ command: _ @keyword)
(command_name) @function
(generic_command command: (command_name) @function)

; What a part, a chapter or a section is called.
(part text: (curly_group (_) @markup.heading))
(chapter text: (curly_group (_) @markup.heading))
(section text: (curly_group (_) @markup.heading))
(subsection text: (curly_group (_) @markup.heading))
(subsubsection text: (curly_group (_) @markup.heading))
(paragraph text: (curly_group (_) @markup.heading))
(subparagraph text: (curly_group (_) @markup.heading))
(title_declaration text: (curly_group (_) @markup.heading))

; An environment's name, labels and what cites them, files and links.
(begin name: (curly_group_text (text) @type))
(end name: (curly_group_text (text) @type))
(label_definition name: (curly_group_label (label) @constant))
(label_reference names: (curly_group_label_list (label) @constant))
(citation keys: (curly_group_text_list (text) @constant))
(path) @string
(uri) @string.special.uri
(key_value_pair key: (_) @attribute)

[
  "$"
  "$$"
  "\\("
  "\\)"
  "\\["
  "\\]"
] @keyword.operator
(placeholder) @variable.builtin
