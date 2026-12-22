//! Syntax tree for a RootScript source file.
//!
//! RootScript is line oriented, like RootBit. A file is a list of lines, and
//! each line is an import, the start of a program call, the continuation of a
//! multi-line call, or RootBit text that is passed through.

use crate::span::Span;

#[derive(Clone, Debug, PartialEq)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StrLit {
    pub value: String,
    /// Span of the literal including its quotes.
    pub span: Span,
}

/// `import <alias> from "<program id>"`
#[derive(Clone, Debug, PartialEq)]
pub struct Import {
    pub alias: Ident,
    pub program_id: StrLit,
    pub span: Span,
}

/// `<program>.<instruction>(<args>)`
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub program: Ident,
    pub instruction: Ident,
    pub args: Vec<Value>,
    /// From the program name to the closing parenthesis.
    pub span: Span,
    /// The text between the parentheses.
    pub args_span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Value {
    pub kind: ValueKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ValueKind {
    Str(String),
    Int { negative: bool, magnitude: u128 },
    Float(f64),
    Bool(bool),
    Null,
    Array(Vec<Value>),
    Object(Vec<Field>),
    /// A RootBit expression evaluated on chain, e.g. `amount` or `state.total + 1`.
    Expr(String),
    /// Raw bytes. Never produced by the parser; used for IDL default values.
    Bytes(Vec<u8>),
    /// `raw(u64(x), pubkey(owner.key))`: instruction data spelled out as
    /// RootBit data items, which go into the call as they are written.
    Raw(Vec<RawItem>),
}

/// One item of a `raw(...)` value, such as `u64(amount)`.
#[derive(Clone, Debug, PartialEq)]
pub struct RawItem {
    pub kind: RawKind,
    /// The RootBit expression between the item's parentheses.
    pub expr: String,
    /// Span of the whole item.
    pub span: Span,
}

/// The RootBit data item forms, which differ in how many bytes they write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawKind {
    U8,
    U64,
    Pubkey,
}

impl RawKind {
    /// The kind a RootBit data item starts with, e.g. `u64` in `u64(x)`.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "u8" => Some(RawKind::U8),
            "u64" => Some(RawKind::U64),
            "pubkey" => Some(RawKind::Pubkey),
            _ => None,
        }
    }
}

impl ValueKind {
    /// A short description for error messages.
    pub fn describe(&self) -> &'static str {
        match self {
            ValueKind::Str(_) => "a string",
            ValueKind::Int { .. } => "a number",
            ValueKind::Float(_) => "a floating point number",
            ValueKind::Bool(_) => "a boolean",
            ValueKind::Null => "null",
            ValueKind::Array(_) => "an array",
            ValueKind::Object(_) => "an object",
            ValueKind::Expr(_) => "an expression",
            ValueKind::Bytes(_) => "bytes",
            ValueKind::Raw(_) => "raw data",
        }
    }
}

/// One `key: value` entry of an object literal. `{ source }` is shorthand
/// for `{ source: source }`.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub key: Ident,
    pub value: Value,
    pub shorthand: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LineKind {
    /// Blank, comment-only or RootBit text passed through as is.
    Raw,
    Import(Import),
    /// A line that tried to be an import or call but could not be parsed.
    /// The parser has already reported why.
    Invalid,
    /// The first line of a program call.
    Call(Call),
    /// A later line of a multi-line call.
    Continuation,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// The whole line without its terminator.
    pub span: Span,
    /// The code on the line: no indentation, no comment, no trailing `;`.
    /// Empty for blank and comment-only lines.
    pub code: Span,
    /// Comments on this line, including the `#` or `//` marker. A line has
    /// at most one, except that the lines of a multi-line call are scanned
    /// as a unit and each still reports its own.
    pub comment: Option<Span>,
    pub kind: LineKind,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SourceFile {
    pub lines: Vec<Line>,
}

impl SourceFile {
    pub fn imports(&self) -> impl Iterator<Item = &Import> {
        self.lines.iter().filter_map(|line| match &line.kind {
            LineKind::Import(import) => Some(import),
            _ => None,
        })
    }

    pub fn calls(&self) -> impl Iterator<Item = &Call> {
        self.lines.iter().filter_map(|line| match &line.kind {
            LineKind::Call(call) => Some(call),
            _ => None,
        })
    }
}
