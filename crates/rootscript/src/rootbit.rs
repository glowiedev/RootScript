//! What RootScript needs to know about RootBit, the language it lowers to:
//! which names RootBit reserves, what a RootBit line declares, and how to
//! write an `invoke` that RootBit will accept.

use crate::encode::Item;
use crate::lexer::{is_ident_continue, is_ident_start, Lexer, TokenKind};
use crate::span::Span;

/// Words that start or structure RootBit lines.
pub const KEYWORDS: &[&str] = &[
    "program", "input", "account", "callee", "pda", "fn", "let", "var", "require", "if", "else", "end", "accept", "invoke", "for", "in",
    "done", "match", "case", "exhaustive", "struct", "enum", "checked", "type", "error", "use", "as", "return", "prove", "invariant",
    "ensures", "close", "signer", "mut", "owned", "token", "token2022", "mint2022", "clockvar",
];

/// RootBit's built-in type names.
pub const TYPES: &[&str] = &["u8", "u64", "u128", "pubkey"];

/// RootBit's built-in functions and statement forms that are written like calls.
pub const BUILTINS: &[&str] = &[
    "read", "write", "sign", "write_sign", "program_id", "narrow", "muldiv", "muldiv_up", "muldiv_strict", "pow_scaled", "create",
    "init", "transfer_checked", "transfer_fee_checked", "mint_to_checked", "burn_checked", "has_extension", "extension_u8",
    "extension_u64",
];

/// Account modifiers that can follow the name in an `account` declaration.
pub const ACCOUNT_FLAGS: &[&str] = &["signer", "mut", "owned", "token", "token2022", "mint2022", "clockvar"];

/// Names RootBit rejects as identifiers: its own tokens, the Python keywords
/// its expression parser inherits, and its built-in `solana` library.
const RESERVED: &[&str] = &[
    "program", "input", "account", "signer", "mut", "owned", "token", "callee", "pda", "fn", "let", "var", "require", "if", "else", "end",
    "accept", "invoke", "write", "read", "sign", "write_sign", "u8", "u64", "pubkey", "False", "None", "True", "and", "as", "assert",
    "async", "await", "break", "class", "continue", "def", "del", "elif", "except", "finally", "for", "from", "global", "import", "in",
    "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield", "solana",
];

/// The classic SPL Token program, which RootBit's
/// `solana.token_program(...)` pins.
pub const SPL_TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

/// Whether RootBit would refuse `name` as the name of a declaration.
pub fn is_reserved(name: &str) -> bool {
    RESERVED.contains(&name) || name.starts_with("__rb")
}

/// An `account` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountDecl {
    pub name: String,
    /// Span of the name in the declaration.
    pub span: Span,
    pub flags: Vec<String>,
    /// Whether a `pda` line derives this account, which lets the program
    /// sign for it.
    pub pda: bool,
}

impl AccountDecl {
    pub fn is_writable(&self) -> bool {
        self.flags.iter().any(|flag| flag == "mut")
    }

    pub fn can_sign(&self) -> bool {
        self.pda || self.flags.iter().any(|flag| flag == "signer")
    }
}

/// A `callee` declaration: a program pinned to an address.
#[derive(Clone, Debug, PartialEq)]
pub struct CalleeDecl {
    pub name: String,
    pub span: Span,
    pub address: String,
}

/// A field of the `input` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct InputField {
    pub name: String,
    pub span: Span,
    pub ty: String,
}

/// A `let` or `var` binding.
#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub name: String,
    pub span: Span,
    pub mutable: bool,
}

/// Everything the RootBit lines of a file declare.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Symbols {
    pub program: Option<String>,
    pub accounts: Vec<AccountDecl>,
    pub callees: Vec<CalleeDecl>,
    pub inputs: Vec<InputField>,
    pub locals: Vec<Local>,
}

impl Symbols {
    pub fn account(&self, name: &str) -> Option<&AccountDecl> {
        self.accounts.iter().find(|account| account.name == name)
    }

    pub fn callee(&self, name: &str) -> Option<&CalleeDecl> {
        self.callees.iter().find(|callee| callee.name == name)
    }
}

/// How RootBit treats a line with respect to its rule that declarations
/// come before statements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineClass {
    Declaration,
    Statement,
}

/// Carries state between lines while scanning a file.
#[derive(Debug, Default)]
pub struct Scanner {
    pub symbols: Symbols,
    /// Inside the body of a multi-line `fn … end`.
    in_function: bool,
}

impl Scanner {
    /// Records what one RootBit line declares. `code` is the line without
    /// indentation or comment and `offset` is where it starts in the source.
    pub fn scan(&mut self, code: &str, offset: usize) -> LineClass {
        if self.in_function {
            if code == "end" {
                self.in_function = false;
            }
            return LineClass::Declaration;
        }
        let words: Vec<(usize, &str)> = split_words(code).collect();
        let Some(&(_, head)) = words.first() else { return LineClass::Declaration };
        let name_at = |index: usize| {
            words.get(index).and_then(|&(at, word)| {
                let len = word.find(|c| !is_ident_continue(c)).unwrap_or(word.len());
                (len > 0 && word.starts_with(is_ident_start)).then(|| (word[..len].to_string(), Span::new(offset + at, offset + at + len)))
            })
        };
        match head {
            "program" => {
                self.symbols.program = name_at(1).map(|(name, _)| name);
                LineClass::Declaration
            }
            "account" => {
                if let Some((name, span)) = name_at(1) {
                    let flags = words[2..].iter().map(|&(_, word)| word).take_while(|word| ACCOUNT_FLAGS.contains(word)).map(str::to_string).collect();
                    self.symbols.accounts.push(AccountDecl { name, span, flags, pda: false });
                }
                LineClass::Declaration
            }
            "callee" => {
                if let (Some((name, span)), Some(&(_, literal))) = (name_at(1), words.get(2)) {
                    self.symbols.callees.push(CalleeDecl { name, span, address: literal.trim_matches('"').to_string() });
                }
                LineClass::Declaration
            }
            "pda" => {
                if let Some((name, _)) = name_at(1) {
                    self.mark_pda(&name);
                }
                LineClass::Declaration
            }
            "input" => {
                for &(at, word) in &words[1..] {
                    if let Some((name, ty)) = word.split_once(':') {
                        if !name.is_empty() {
                            self.symbols.inputs.push(InputField { name: name.to_string(), span: Span::new(offset + at, offset + at + name.len()), ty: ty.to_string() });
                        }
                    }
                }
                LineClass::Declaration
            }
            "let" | "var" => {
                if let Some((name, span)) = name_at(1) {
                    self.symbols.locals.push(Local { name, span, mutable: head == "var" });
                }
                LineClass::Statement
            }
            "fn" => {
                // `fn f(x) = x + 1` is complete; `fn f(x)` opens a body.
                let after_parameters = code.find('(').and_then(|open| matching_paren(&code[open..]).map(|close| &code[open + close + 1..]));
                self.in_function = after_parameters.is_none_or(|rest| !rest.trim_start().starts_with('='));
                LineClass::Declaration
            }
            // `error = 5` assigns to a variable that happens to be called `error`.
            "error" if words.get(1).is_some_and(|&(_, word)| word.starts_with('=') && !word.starts_with("==")) => LineClass::Statement,
            "type" | "struct" | "enum" | "checked" | "error" | "use" | "invariant" | "ensures" => LineClass::Declaration,
            _ => self.solana_library(code, offset),
        }
    }

    /// RootBit's `solana.*` one-liners expand to ordinary declarations.
    fn solana_library(&mut self, code: &str, offset: usize) -> LineClass {
        let Some((form, arguments)) = code.strip_prefix("solana.").and_then(|rest| rest.split_once('(')) else {
            return LineClass::Statement;
        };
        let arguments = arguments.trim_end().trim_end_matches(')');
        let first = arguments.split(',').next().unwrap_or("").trim();
        let at = offset + code.len() - code[code.find('(').unwrap_or(0)..].len() + 1;
        let span = Span::new(at + arguments.find(first).unwrap_or(0), at + arguments.find(first).unwrap_or(0) + first.len());
        match form.trim() {
            "custody_state" => {
                let flags = vec!["mut".to_string(), "owned".to_string()];
                self.symbols.accounts.push(AccountDecl { name: first.to_string(), span, flags, pda: false });
                LineClass::Declaration
            }
            "token_program" => {
                self.symbols.callees.push(CalleeDecl { name: first.to_string(), span, address: SPL_TOKEN.to_string() });
                LineClass::Declaration
            }
            "authority_pda" => {
                self.mark_pda(first);
                LineClass::Declaration
            }
            _ => LineClass::Statement,
        }
    }

    fn mark_pda(&mut self, name: &str) {
        if let Some(account) = self.symbols.accounts.iter_mut().find(|account| account.name == name) {
            account.pda = true;
        }
    }
}

fn split_words(code: &str) -> impl Iterator<Item = (usize, &str)> {
    code.split_whitespace().map(move |word| (word.as_ptr() as usize - code.as_ptr() as usize, word))
}

/// Given text starting with `(`, returns the offset of its matching `)`.
fn matching_paren(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The privilege an account is passed to a callee with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetaMode {
    Read,
    Write,
    Sign,
    WriteSign,
}

impl MetaMode {
    pub fn new(writable: bool, signer: bool) -> Self {
        match (writable, signer) {
            (false, false) => MetaMode::Read,
            (true, false) => MetaMode::Write,
            (false, true) => MetaMode::Sign,
            (true, true) => MetaMode::WriteSign,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            MetaMode::Read => "read",
            MetaMode::Write => "write",
            MetaMode::Sign => "sign",
            MetaMode::WriteSign => "write_sign",
        }
    }
}

/// One account passed to a callee.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub mode: MetaMode,
    pub account: String,
}

/// RootBit parses each line with Python's `ast` module and refuses any
/// expression of more than this many syntax nodes.
pub const NODE_LIMIT: usize = 256;

/// The instruction does not fit in one RootBit `invoke`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TooLarge {
    /// Estimated syntax nodes of the smallest encoding found.
    pub nodes: usize,
    /// Length of the instruction data in bytes.
    pub data_len: usize,
}

/// Writes `invoke(callee, [accounts], [data])`.
///
/// Constant data is written one `u8(…)` per byte, which is the easiest form
/// to read. When that would exceed RootBit's expression size limit, runs of
/// constant bytes are packed eight at a time into `u64(…)` words instead.
pub fn format_invoke(callee: &str, metas: &[Meta], items: &[Item]) -> Result<String, TooLarge> {
    let overhead = 9 + 5 * metas.len();
    let nodes = |items: &[Item]| overhead + items.iter().map(item_nodes).sum::<usize>();
    let mut packed;
    let mut chosen = items;
    if nodes(chosen) > NODE_LIMIT {
        packed = pack_constants(items);
        chosen = &packed;
        if nodes(chosen) > NODE_LIMIT {
            // Last resort: the same bytes, but aligned so that as many as
            // possible fall into whole words.
            packed = pack_constants(&split_words_to_bytes(items));
            chosen = &packed;
        }
        if nodes(chosen) > NODE_LIMIT {
            return Err(TooLarge { nodes: nodes(chosen), data_len: items.iter().map(Item::width).sum() });
        }
    }
    let accounts: Vec<String> = metas.iter().map(|meta| format!("{}({})", meta.mode.name(), meta.account)).collect();
    let data: Vec<String> = chosen.iter().map(format_item).collect();
    Ok(format!("invoke({callee}, [{}], [{}])", accounts.join(", "), data.join(",")))
}

fn format_item(item: &Item) -> String {
    match item {
        Item::Byte(byte) => format!("u8({byte})"),
        Item::Word(word) => format!("u64({word})"),
        Item::U8(expr) => format!("u8({expr})"),
        Item::U64(expr) => format!("u64({expr})"),
        Item::Pubkey(expr) => format!("pubkey({expr})"),
    }
}

fn split_words_to_bytes(items: &[Item]) -> Vec<Item> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Item::Word(word) => out.extend(word.to_le_bytes().map(Item::Byte)),
            other => out.push(other.clone()),
        }
    }
    out
}

/// Packs each run of eight consecutive constant bytes into one word.
fn pack_constants(items: &[Item]) -> Vec<Item> {
    let mut out = Vec::with_capacity(items.len());
    let mut run: Vec<u8> = Vec::new();
    let flush = |run: &mut Vec<u8>, out: &mut Vec<Item>| {
        out.extend(run.drain(..).map(Item::Byte));
    };
    for item in items {
        match item {
            Item::Byte(byte) => {
                run.push(*byte);
                if run.len() == 8 {
                    out.push(Item::Word(u64::from_le_bytes(run.as_slice().try_into().expect("eight bytes"))));
                    run.clear();
                }
            }
            other => {
                flush(&mut run, &mut out);
                out.push(other.clone());
            }
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Python `ast` nodes in the payload entry for `item`, as `ast.walk` counts
/// them: a call is 1, a name 2 (the name and its `Load` context), a
/// constant 1.
fn item_nodes(item: &Item) -> usize {
    match item {
        Item::Byte(_) | Item::Word(_) => 4,
        Item::U8(expr) | Item::U64(expr) | Item::Pubkey(expr) => 3 + expression_nodes(expr),
    }
}

/// Estimates how many Python `ast` nodes a RootBit expression parses to.
pub fn expression_nodes(expr: &str) -> usize {
    let mut lexer = Lexer::new(expr, 0, expr.len());
    let mut nodes = 0;
    // Whether the previous token ended an operand, which is what makes a
    // following `(` a call, `[` a subscript and `-` a binary operator.
    let mut after_operand = false;
    loop {
        let token = lexer.next_token();
        match token.kind {
            TokenKind::Eof => return nodes,
            TokenKind::Ident(_) => {
                nodes += 2;
                after_operand = true;
            }
            TokenKind::Number(_) | TokenKind::Str(_) => {
                nodes += 1;
                after_operand = true;
            }
            TokenKind::Punct("(") => {
                nodes += usize::from(after_operand);
                after_operand = false;
            }
            TokenKind::Punct("[") => {
                nodes += 2;
                after_operand = false;
            }
            TokenKind::Punct(")" | "]") => after_operand = true,
            TokenKind::Punct("." | "," | ":" | ";" | "{" | "}" | "::" | "->") => after_operand = false,
            TokenKind::Punct(_) | TokenKind::Other(_) => {
                nodes += 2;
                after_operand = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(source: &str) -> (Symbols, Vec<LineClass>) {
        let mut scanner = Scanner::default();
        let mut offset = 0;
        let mut classes = Vec::new();
        for line in source.lines() {
            let code = line.trim();
            if !code.is_empty() {
                classes.push(scanner.scan(code, offset + (line.len() - line.trim_start().len())));
            }
            offset += line.len() + 1;
        }
        (scanner.symbols, classes)
    }

    #[test]
    fn collects_declarations() {
        let source = "program vault\ninput amount:u64 who:pubkey\naccount payer signer mut\naccount state mut owned kind:u64 mut:u8\naccount plain\ncallee sys \"11111111111111111111111111111111\"\npda state = [\"vault\", payer.key]\nlet fee:u64 = 1\nvar total = 0\n";
        let (symbols, classes) = scan(source);
        assert_eq!(symbols.program.as_deref(), Some("vault"));
        let inputs: Vec<(&str, &str)> = symbols.inputs.iter().map(|i| (i.name.as_str(), i.ty.as_str())).collect();
        assert_eq!(inputs, [("amount", "u64"), ("who", "pubkey")]);
        let payer = symbols.account("payer").unwrap();
        assert!(payer.is_writable() && payer.can_sign() && !payer.pda);
        assert_eq!(&source[payer.span.start..payer.span.end], "payer");
        let state = symbols.account("state").unwrap();
        assert_eq!(state.flags, ["mut", "owned"]);
        assert!(state.pda && state.can_sign());
        let plain = symbols.account("plain").unwrap();
        assert!(!plain.is_writable() && !plain.can_sign());
        assert_eq!(symbols.callee("sys").unwrap().address, "11111111111111111111111111111111");
        let locals: Vec<(&str, bool)> = symbols.locals.iter().map(|l| (l.name.as_str(), l.mutable)).collect();
        assert_eq!(locals, [("fee", false), ("total", true)]);
        use LineClass::*;
        assert_eq!(classes, [Declaration, Declaration, Declaration, Declaration, Declaration, Declaration, Declaration, Statement, Statement]);
    }

    #[test]
    fn function_bodies_are_not_statements() {
        let source = "fn twice(x) = x + x\nfn net(amount, fee=0)\n    require amount >= fee\n    return amount-fee\nend\nfn add<T>(x:T, y:T) -> T\n    return x + y\nend\nrequire a > 0\nerror = 5\nerror TooLarge = 200\n";
        let (_, classes) = scan(source);
        use LineClass::*;
        assert_eq!(
            classes,
            [Declaration, Declaration, Declaration, Declaration, Declaration, Declaration, Declaration, Declaration, Statement, Statement, Declaration]
        );
    }

    #[test]
    fn understands_the_solana_library() {
        let source = "solana.custody_state(state)\nsolana.token_program(spl)\nsolana.authority_pda(state, vault, authority)\nsolana.token_transfer(spl, a, b, c, n)\n";
        let (symbols, classes) = scan(source);
        let state = symbols.account("state").unwrap();
        assert!(state.is_writable() && state.pda);
        assert_eq!(&source[state.span.start..state.span.end], "state");
        assert_eq!(symbols.callee("spl").unwrap().address, SPL_TOKEN);
        assert_eq!(classes[3], LineClass::Statement);
    }

    #[test]
    fn knows_reserved_names() {
        assert!(is_reserved("invoke") && is_reserved("lambda") && is_reserved("solana") && is_reserved("__rb24_x"));
        assert!(!is_reserved("memo") && !is_reserved("token_program"));
    }

    #[test]
    fn writes_the_readme_invoke() {
        let items: Vec<Item> = "Hello, World".bytes().map(Item::Byte).collect();
        assert_eq!(
            format_invoke("memo", &[], &items).unwrap(),
            "invoke(memo, [], [u8(72),u8(101),u8(108),u8(108),u8(111),u8(44),u8(32),u8(87),u8(111),u8(114),u8(108),u8(100)])"
        );
        let metas = [Meta { mode: MetaMode::new(true, false), account: "src".into() }, Meta { mode: MetaMode::new(false, true), account: "owner".into() }];
        assert_eq!(
            format_invoke("spl", &metas, &[Item::Byte(3), Item::U64("amount".into()), Item::Pubkey("owner.key".into())]).unwrap(),
            "invoke(spl, [write(src), sign(owner)], [u8(3),u64(amount),pubkey(owner.key)])"
        );
    }

    #[test]
    fn packs_bytes_only_when_rootbit_would_refuse_the_line() {
        // 61 bytes is the most RootBit accepts as individual u8 entries.
        let fits: Vec<Item> = (0..61).map(Item::Byte).collect();
        assert_eq!(format_invoke("m", &[], &fits).unwrap().matches("u8(").count(), 61);

        let bytes: Vec<u8> = (0..62).collect();
        let over: Vec<Item> = bytes.iter().copied().map(Item::Byte).collect();
        let line = format_invoke("m", &[], &over).unwrap();
        assert_eq!((line.matches("u64(").count(), line.matches("u8(").count()), (7, 6));
        assert!(line.starts_with(&format!("invoke(m, [], [u64({}),", u64::from_le_bytes(bytes[..8].try_into().unwrap()))));
        assert!(line.ends_with("u8(56),u8(57),u8(58),u8(59),u8(60),u8(61)])"));

        // Runtime values break runs but keep their place.
        let mut mixed: Vec<Item> = (0..40).map(Item::Byte).collect();
        mixed.push(Item::U64("amount".into()));
        mixed.extend((0..40).map(Item::Byte));
        let line = format_invoke("m", &[], &mixed).unwrap();
        assert_eq!(line.matches("u64(").count(), 11);
        assert!(line.contains(",u64(amount),"));

        // 488 bytes is the most that fits at all.
        let limit: Vec<Item> = std::iter::repeat_n(Item::Byte(1), 488).collect();
        assert!(format_invoke("m", &[], &limit).is_ok());
        let beyond: Vec<Item> = std::iter::repeat_n(Item::Byte(1), 496).collect();
        assert_eq!(format_invoke("m", &[], &beyond), Err(TooLarge { nodes: 257, data_len: 496 }));
    }

    #[test]
    fn realigns_words_when_that_is_what_makes_it_fit() {
        // One stray byte in front of many words: packing in place gains
        // nothing, re-aligning the bytes does.
        let mut items = vec![Item::Byte(7)];
        items.extend((0..60).map(|_| Item::Word(1)));
        items.extend((0..7).map(|_| Item::Byte(9)));
        let line = format_invoke("m", &[], &items).unwrap();
        assert_eq!((line.matches("u64(").count(), line.matches("u8(").count()), (61, 0));
    }

    #[test]
    fn counts_expression_nodes_like_python() {
        // Expected values are `sum(1 for _ in ast.walk(ast.parse(e, mode="eval").body))`.
        for (expr, nodes) in [
            ("amount", 2),
            ("7", 1),
            ("payer.key", 4),
            ("program_id()", 3),
            ("amount % 256", 5),
            ("amount / 256 % 256", 8),
            ("(state.n + 1) / 65536 % 256", 13),
            ("book.amounts[index]", 8),
            ("f(a, b)", 7),
            ("-x", 4),
            ("a == b", 6),
        ] {
            assert_eq!(expression_nodes(expr), nodes, "{expr}");
        }
    }
}
