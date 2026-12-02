; Groovy and Gradle (tree-sitter-groovy's crate ships no queries): Olo's
; own. A later rule wins over an earlier one for the same node.

(line_comment) @comment
(block_comment) @comment
(shebang) @comment

(string_literal) @string
(character_literal) @string
(escape_sequence) @string.escape
(string_interpolation) @embedded

[
  (decimal_integer_literal)
  (hex_integer_literal)
  (octal_integer_literal)
  (binary_integer_literal)
  (decimal_floating_point_literal)
  (hex_floating_point_literal)
] @number
[
  (true)
  (false)
] @boolean
(null_literal) @constant.builtin
[
  (this)
  (super)
] @variable.builtin

(type_identifier) @type
[
  (boolean_type)
  (integral_type)
  (floating_point_type)
  (void_type)
] @type.builtin
(class_declaration name: (identifier) @type)
(interface_declaration name: (identifier) @type)
(enum_declaration name: (identifier) @type)
(record_declaration name: (identifier) @type)
(enum_constant name: (identifier) @constant)

(method_declaration name: (identifier) @function)
(function_definition name: (identifier) @function)
(constructor_declaration name: (identifier) @function)
(method_invocation name: (identifier) @function)
; `println "x"`, and a build script's `implementation "a:b:1"`.
(juxt_function_call name: (identifier) @function)

(map_item key: (identifier) @attribute)
(annotation "@" @attribute name: (_) @attribute)
(marker_annotation "@" @attribute name: (_) @attribute)

[
  "abstract"
  "as"
  "assert"
  "break"
  "case"
  "catch"
  "class"
  "continue"
  "def"
  "default"
  "do"
  "else"
  "enum"
  "extends"
  "final"
  "finally"
  "for"
  "if"
  "implements"
  "import"
  "in"
  "instanceof"
  "interface"
  "native"
  "new"
  "package"
  "private"
  "protected"
  "public"
  "record"
  "return"
  "static"
  "switch"
  "synchronized"
  "throw"
  "throws"
  "transient"
  "try"
  "volatile"
  "while"
  "yield"
] @keyword
