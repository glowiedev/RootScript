; Later patterns override earlier ones, so the general rules come first.

(identifier) @variable

(comment) @comment
(string) @string
(escape_sequence) @string.escape
(integer) @number
(float) @number
(boolean) @boolean
(null) @constant

; Keywords

[
  "import"
  "from"
  "program"
  "use"
  "as"
  "error"
  "checked"
  "enum"
  "struct"
  "type"
  "input"
  "account"
  "callee"
  "pda"
  "fn"
  "let"
  "var"
  "require"
  "if"
  "else"
  "for"
  "in"
  "match"
  "exhaustive"
  "case"
  "return"
  "invariant"
  "ensures"
  "prove"
] @keyword

[
  (else_statement)
  (end_statement)
  (done_statement)
  (accept_statement)
] @keyword

(account_modifier) @attribute

; Operators and punctuation

[
  "=="
  "!="
  "<"
  "<="
  ">"
  ">="
  "+"
  "-"
  "*"
  "/"
  "%"
  "&"
  "|"
  "^"
  "="
  "->"
  ".."
] @operator

[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

(type_parameters
  [
    "<"
    ">"
  ] @punctuation.bracket)

(generic_type
  [
    "<"
    ">"
  ] @punctuation.bracket)

[
  ","
  ":"
  ";"
  "."
  "::"
] @punctuation.delimiter

; Types

(primitive_type) @type.builtin
(type_identifier) @type
(type_arguments) @type.builtin
(variant) @variant

; Names that start with a capital are enums, ranges and structs by convention:
; Side.Buy, Bps(requested).
((identifier) @type
  (#match? @type "^[A-Z]"))

; Members

(field
  name: (identifier) @property)

(attribute
  attribute: (identifier) @property)

(attribute
  object: (identifier) @_enum
  attribute: (identifier) @variant
  (#match? @_enum "^[A-Z]"))

; Object literals: { source, destination: vault }

(pair
  key: (property_identifier) @property)

(shorthand_property) @variable

; Declarations

(program_declaration
  name: (identifier) @type)

(use_declaration
  module: (identifier) @type)

(use_declaration
  alias: (identifier) @type)

(scoped_identifier
  module: (identifier) @type)

(error_declaration
  name: (identifier) @constant)

(require_statement
  error: (identifier) @constant)

(function_declaration
  name: (identifier) @function)

(parameter
  name: (identifier) @variable.parameter)

(wildcard) @variable.special

; Programs: the name an import binds, and RootBit's callee.

(import_statement
  name: (identifier) @type)

(import_statement
  source: (string) @string.special)

(callee_declaration
  name: (identifier) @type)

(callee_declaration
  address: (string) @string.special)

; Calls

(call
  function: (identifier) @function)

(call
  function: (scoped_identifier
    name: (identifier) @function))

; memo.addMemo(...): a program and one of its instructions.
(call
  function: (attribute
    object: (identifier) @type
    attribute: (identifier) @function))

; Range conversions and enum-like constructors keep their type colour.
((call
  function: (identifier) @type)
  (#match? @type "^[A-Z]"))

((call
  function: (identifier) @function.builtin)
  (#any-of? @function.builtin
    "invoke" "close" "create" "init" "transfer_checked" "transfer_fee_checked" "mint_to_checked"
    "burn_checked" "muldiv" "muldiv_up" "muldiv_strict" "pow_scaled" "narrow" "has_extension"
    "extension_u8" "extension_u64" "program_id" "old" "safe" "calls" "signed" "read" "write" "sign"
    "write_sign" "raw"))

; u8(3), u64(amount) and pubkey(key) encode CPI payload fields.
((call
  function: (identifier) @type.builtin)
  (#any-of? @type.builtin "u8" "u64" "u128" "pubkey"))
