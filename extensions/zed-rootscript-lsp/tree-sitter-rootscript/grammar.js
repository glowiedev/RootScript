/**
 * Tree-sitter grammar for RootScript, used by the Zed extension in the parent
 * folder for syntax highlighting, the outline, bracket matching and
 * indentation.
 *
 * RootScript is RootBit plus imports and program calls, so this grammar is
 * the RootBit grammar with those added:
 *
 *   import memo from "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"
 *   memo.addMemo("Hello, World", { signers: [authority] })
 *
 * along with `//` comments, an optional `;` after a statement, single-quoted
 * strings, object literals, `true` / `false` / `null`, negative and
 * fractional numbers, and digit separators.
 *
 * Like RootBit, RootScript is line-oriented, and block keywords (if/else/end,
 * for/done, match/case/end, multi-line fn/end) are flat statements rather
 * than nested nodes. That keeps a half-typed block from disturbing the lines
 * around it. The one thing that may span lines is a bracketed list: the
 * arguments of a program call, and the arrays and objects inside them.
 */

const PREC = { compare: 1, or: 2, xor: 3, and: 4, add: 5, multiply: 6, unary: 7, postfix: 8 };

const commaSep = (rule) => optional(seq(rule, repeat(seq(",", rule))));

// The contents of a bracketed list: items separated by commas, with line
// breaks allowed anywhere between them and an optional trailing comma.
const items = ($, rule) =>
  seq(
    optional($._newlines),
    optional(
      seq(
        rule,
        repeat(seq(optional($._newlines), ",", optional($._newlines), rule)),
        optional($._newlines),
        optional(seq(",", optional($._newlines))),
      ),
    ),
  );

module.exports = grammar({
  name: "rootscript",

  extras: ($) => [/[ \t\r\f]/, $.comment],

  word: ($) => $.identifier,

  rules: {
    // The last line may end without a newline.
    source_file: ($) => seq(repeat(seq(optional($._line), $._newline)), optional($._line)),

    _line: ($) => seq($._statement, optional(";")),

    _newline: (_) => /\n/,

    _newlines: ($) => repeat1($._newline),

    comment: (_) => token(choice(seq("#", /[^\n]*/), seq("//", /[^\n]*/))),

    _statement: ($) =>
      choice(
        $.import_statement,
        $.program_declaration,
        $.use_declaration,
        $.error_declaration,
        $.enum_declaration,
        $.struct_declaration,
        $.type_declaration,
        $.input_declaration,
        $.account_declaration,
        $.callee_declaration,
        $.pda_declaration,
        $.function_declaration,
        $.contract_statement,
        $.let_statement,
        $.require_statement,
        $.if_statement,
        $.else_statement,
        $.end_statement,
        $.for_statement,
        $.done_statement,
        $.match_statement,
        $.case_statement,
        $.return_statement,
        $.accept_statement,
        $.assignment,
        $.expression_statement,
      ),

    // Declarations

    // import memo from "<program id>"
    import_statement: ($) => seq("import", field("name", $.identifier), "from", field("source", $.string)),

    program_declaration: ($) => seq("program", field("name", $.identifier)),

    use_declaration: ($) =>
      seq("use", field("module", $.identifier), optional(seq("as", field("alias", $.identifier)))),

    error_declaration: ($) => seq("error", field("name", $.identifier), "=", field("code", $.integer)),

    enum_declaration: ($) =>
      seq(optional("checked"), "enum", field("name", $._type_identifier), repeat(alias($.identifier, $.variant))),

    struct_declaration: ($) =>
      seq("struct", field("name", $._type_identifier), optional($.type_parameters), repeat($.field)),

    type_parameters: ($) => seq("<", $._type_identifier, ">"),

    // type Bps = u64 0..10000
    type_declaration: ($) =>
      seq("type", field("name", $._type_identifier), "=", field("base", $.primitive_type), $.range),

    range: ($) => seq(field("start", $.integer), "..", field("end", $.integer)),

    input_declaration: ($) => seq("input", optional(choice(repeat1($.field), $.layout_reference))),

    account_declaration: ($) =>
      seq(
        "account",
        field("name", $.identifier),
        repeat($.account_modifier),
        optional(choice(repeat1($.field), $.layout_reference)),
      ),

    account_modifier: (_) => choice("signer", "mut", "owned", "token", "token2022", "mint2022", "clockvar"),

    // amount:u64 or balances:u64[4]
    field: ($) => seq(field("name", $.identifier), ":", field("type", $._type)),

    // input :Args expands a previously declared struct
    layout_reference: ($) => seq(":", field("type", $._type)),

    callee_declaration: ($) => seq("callee", field("name", $.identifier), field("address", $.string)),

    pda_declaration: ($) => seq("pda", field("name", $.identifier), "=", field("seeds", $._expression)),

    // fn twice(x) = x + x, or a multi-line header closed by a later end
    function_declaration: ($) =>
      seq(
        "fn",
        field("name", $.identifier),
        optional($.type_parameters),
        field("parameters", $.parameters),
        optional(seq("->", field("return_type", $._type))),
        optional(seq("=", field("body", $._expression))),
      ),

    parameters: ($) => seq("(", commaSep($.parameter), ")"),

    parameter: ($) =>
      seq(
        field("name", $.identifier),
        optional(seq(":", field("type", $._type))),
        optional(seq("=", field("default", $.integer))),
      ),

    // Types

    _type: ($) => choice($.primitive_type, $._type_identifier, $.generic_type, $.array_type),

    primitive_type: (_) => choice("u8", "u64", "u128", "pubkey"),

    _type_identifier: ($) => alias($.identifier, $.type_identifier),

    generic_type: ($) => seq(field("name", $._type_identifier), "<", field("argument", $._type), ">"),

    array_type: ($) => seq(field("element", $._type), "[", field("length", $.integer), "]"),

    // Statements

    contract_statement: ($) => seq(choice("invariant", "ensures", "prove"), field("condition", $._expression)),

    let_statement: ($) =>
      seq(
        choice("let", "var"),
        field("name", $.identifier),
        optional(seq(":", field("type", $._type))),
        "=",
        field("value", $._expression),
      ),

    require_statement: ($) =>
      seq(
        "require",
        field("condition", $._expression),
        optional(seq("else", field("error", choice($.integer, $.identifier)))),
      ),

    if_statement: ($) => seq("if", field("condition", $._expression)),
    else_statement: (_) => "else",
    end_statement: (_) => "end",

    for_statement: ($) => seq("for", field("index", $.identifier), "in", $.range),
    done_statement: (_) => "done",

    match_statement: ($) => seq("match", optional("exhaustive"), field("subject", $._expression)),
    case_statement: ($) => seq("case", field("pattern", choice($.wildcard, $._expression))),
    wildcard: (_) => "_",

    return_statement: ($) => seq("return", field("value", $._expression)),

    accept_statement: (_) => "accept",

    assignment: ($) => seq(field("left", $._expression), "=", field("right", $._expression)),

    // A program call such as memo.addMemo("gm") is an expression statement,
    // as are RootBit's own invoke(...) and solana.token_program(spl).
    expression_statement: ($) => $._expression,

    // Expressions

    _expression: ($) =>
      choice(
        $.identifier,
        $.integer,
        $.float,
        $.string,
        $.boolean,
        $.null,
        $.list,
        $.object,
        $.parenthesized_expression,
        $.scoped_identifier,
        $.attribute,
        $.subscript,
        $.call,
        $.unary_expression,
        $.binary_expression,
      ),

    binary_expression: ($) =>
      choice(
        ...[
          [PREC.compare, choice("==", "!=", "<", "<=", ">", ">=")],
          [PREC.or, "|"],
          [PREC.xor, "^"],
          [PREC.and, "&"],
          [PREC.add, choice("+", "-")],
          [PREC.multiply, choice("*", "/", "%")],
        ].map(([precedence, operator]) =>
          prec.left(
            precedence,
            seq(field("left", $._expression), field("operator", operator), field("right", $._expression)),
          ),
        ),
      ),

    // -1, as an argument for a signed type
    unary_expression: ($) => prec(PREC.unary, seq(field("operator", "-"), field("operand", $._expression))),

    attribute: ($) =>
      prec(PREC.postfix, seq(field("object", $._expression), ".", field("attribute", $.identifier))),

    subscript: ($) =>
      prec(PREC.postfix, seq(field("value", $._expression), "[", field("index", $._expression), "]")),

    call: ($) =>
      prec(
        PREC.postfix,
        seq(field("function", $._expression), optional($.type_arguments), field("arguments", $.arguments)),
      ),

    // add<u64>(a, b). Lexed as one token attached to the name so that it
    // cannot be confused with the comparison operators.
    type_arguments: (_) => token.immediate(/<(u8|u64|u128)>/),

    arguments: ($) => seq("(", items($, $._expression), ")"),

    list: ($) => seq("[", items($, $._expression), "]"),

    // { source, destination: vault }: the accounts of a program call, or a
    // struct argument.
    object: ($) => seq("{", items($, choice($.pair, alias($.identifier, $.shorthand_property))), "}"),

    pair: ($) => seq(field("key", alias($.identifier, $.property_identifier)), ":", field("value", $._expression)),

    parenthesized_expression: ($) => seq("(", $._expression, ")"),

    // math::double, a member of a module imported with "use math"
    scoped_identifier: ($) => seq(field("module", $.identifier), "::", field("name", $.identifier)),

    identifier: (_) => /[A-Za-z_][A-Za-z0-9_]*/,

    boolean: (_) => choice("true", "false"),

    null: (_) => "null",

    integer: (_) => token(choice(/0[xX][0-9a-fA-F_]+/, /0[bB][01_]+/, /[0-9][0-9_]*/)),

    // A fraction needs a digit after the point, which keeps `0..4` a range.
    float: (_) => token(choice(/[0-9][0-9_]*\.[0-9][0-9_]*([eE][+-]?[0-9]+)?/, /[0-9][0-9_]*[eE][+-]?[0-9]+/)),

    // The content tokens outrank comments so that `#` and `//` inside a
    // string stay part of it.
    string: ($) =>
      choice(
        seq(
          '"',
          repeat(choice(alias(token.immediate(prec(1, /[^"\\\n]+/)), $.string_content), $.escape_sequence)),
          token.immediate('"'),
        ),
        seq(
          "'",
          repeat(choice(alias(token.immediate(prec(1, /[^'\\\n]+/)), $.string_content), $.escape_sequence)),
          token.immediate("'"),
        ),
      ),

    escape_sequence: (_) => token.immediate(/\\(x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|u\{[0-9a-fA-F]+\}|[^\n])/),
  },
});
