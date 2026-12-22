(program_declaration
  "program" @context
  name: (identifier) @name) @item

(import_statement
  "import" @context
  name: (identifier) @name) @item

(input_declaration
  "input" @name) @item

(account_declaration
  "account" @context
  name: (identifier) @name) @item

(callee_declaration
  "callee" @context
  name: (identifier) @name) @item

(pda_declaration
  "pda" @context
  name: (identifier) @name) @item

(struct_declaration
  "struct" @context
  name: (type_identifier) @name) @item

(enum_declaration
  "enum" @context
  name: (type_identifier) @name) @item

(type_declaration
  "type" @context
  name: (type_identifier) @name) @item

(error_declaration
  "error" @context
  name: (identifier) @name) @item

(function_declaration
  "fn" @context
  name: (identifier) @name) @item
