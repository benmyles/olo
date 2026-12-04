(comment) @comment
(string) @string
(raw_string) @string
(escape) @string.escape
(interpolation) @embedded
(keyword) @keyword
["fn" "test" "type"] @keyword
(boolean) @boolean
(number) @number

((identifier) @type (#match? @type "^[A-Z]"))
((identifier) @type.builtin (#any-of? @type.builtin "int" "i64" "f64" "bool" "str" "bytes" "any"))
(call name: (identifier) @function.call)
(declaration "type" name: (identifier) @type)
(declaration ["fn" "test"] name: (identifier) @function)
