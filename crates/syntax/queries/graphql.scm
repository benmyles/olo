; GraphQL (tree-sitter-graphql's crate ships no queries): Olo's own. A
; later rule wins over an earlier one for the same node.

(comment) @comment

(string_value) @string
(description (string_value) @comment)
(int_value) @number
(float_value) @number
(boolean_value) @boolean
(null_value) @constant.builtin
(enum_value) @constant
(variable) @variable.builtin

(named_type (name) @type)
(object_type_definition (name) @type)
(object_type_extension (name) @type)
(interface_type_definition (name) @type)
(interface_type_extension (name) @type)
(union_type_definition (name) @type)
(union_type_extension (name) @type)
(scalar_type_definition (name) @type)
(scalar_type_extension (name) @type)
(enum_type_definition (name) @type)
(enum_type_extension (name) @type)
(input_object_type_definition (name) @type)
(input_object_type_extension (name) @type)
(enum_value_definition (enum_value) @constant)

(field (name) @property)
(field_definition (name) @property)
(alias (name) @variable)
(argument (name) @attribute)
(input_value_definition (name) @attribute)
(object_field (name) @attribute)

(operation_definition (name) @function)
(fragment_name) @function

(directive) @attribute
(directive (arguments) @none)
(directive_definition (name) @attribute)

(operation_type) @keyword
[
  "fragment"
  "on"
  "type"
  "interface"
  "union"
  "enum"
  "input"
  "scalar"
  "schema"
  "extend"
  "directive"
  "implements"
  "repeatable"
] @keyword
