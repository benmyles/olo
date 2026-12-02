; HCL and Terraform (tree-sitter-hcl's crate ships no queries): Olo's
; own. A later rule wins over an earlier one for the same node.

(comment) @comment

(variable_expr (identifier) @variable)
(get_attr (identifier) @property)
(function_call (identifier) @function)

; A block's kind (`resource`, `variable`) and an attribute's name.
(block . (identifier) @keyword)
(attribute (identifier) @attribute)
(object_elem key: (expression (variable_expr (identifier) @attribute)))

(numeric_lit) @number
(bool_lit) @boolean
(null_lit) @constant.builtin

(string_lit) @string
(quoted_template) @string
(heredoc_template) @string
(heredoc_identifier) @label
(template_interpolation) @embedded
(template_directive) @embedded

[
  "if"
  "else"
  "endif"
  "for"
  "endfor"
  "in"
] @keyword
