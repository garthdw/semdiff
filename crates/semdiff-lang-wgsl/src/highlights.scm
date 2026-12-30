(line_comment) @comment
(block_comment) @comment

[
  "alias" "as" "break" "case" "const" "const_assert" "continue" "continuing"
  "default" "diagnostic" "discard" "else" "enable" "fn" "for" "if" "import"
  "let" "loop" "override" "private" "public" "requires" "return" "struct"
  "switch" "var" "virtual" "while" "#import"
] @keyword
(preproc_directive) @keyword
(attribute name: (identifier) @attribute)

(int_literal) @number
(float_literal) @number
(bool_literal) @boolean

(template_list (identifier) @type)
(type_specifier (identifier) @type)
(struct_decl name: (identifier) @type)
(type_alias_decl name: (identifier) @type)
(variable_decl (template_list (identifier) @keyword))

(function_header name: (identifier) @function)
(call_expression (identifier) @function)
(func_call_statement (identifier) @function)

(struct_member name: (identifier) @property)
(named_component_expression component: (_) @property)
