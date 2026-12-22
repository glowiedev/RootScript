//! Works out what the cursor is in or on.
//!
//! Completion and signature help run while the user is typing, when the
//! line being edited usually does not parse (the parser marks it
//! `LineKind::Invalid` and the analysis has no call for it). So they read the
//! text before the cursor instead: line by line for comments and strings,
//! and with the compiler's lexer for bracket nesting, going back across
//! lines for calls written over several lines. Hover and go to definition
//! use the analysis where it covers the cursor and fall back to the same
//! kind of text reading where it does not.

use std::sync::Arc;

use rootscript::idl::Program;
use rootscript::lexer::{comment_start, is_ident_continue, is_ident_start, is_identifier, Lexer, TokenKind};
use rootscript::rootbit::KEYWORDS;
use rootscript::{Analysis, CallInfo, ImportInfo, Span};

use crate::convert::floor_boundary;

/// How many lines back to look for the start of a multi-line call.
const MAX_CALL_LINES: usize = 100;
/// How far past the cursor to look for keys already written in an object.
const LOOK_AHEAD: usize = 2048;

#[derive(Clone, Debug, PartialEq)]
pub enum CursorContext {
    /// In a comment or a string, or after a dot that is not an import's.
    Nothing,
    /// After `<alias>.`, where an instruction name goes.
    Instruction { alias: String },
    /// Where an import's program id goes. `start` is the offset of the
    /// first character a completion replaces; `quoted` says whether the
    /// cursor is already inside the string's quotes.
    ProgramId { quoted: bool, start: usize },
    /// Inside the parentheses of a program call.
    Call(CallContext),
    /// Anywhere else.
    Statement,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CallContext {
    pub alias: String,
    pub instruction: String,
    /// Index of the argument the cursor is in: the number of commas at the
    /// top level of the call before it.
    pub argument: usize,
    pub position: ArgPosition,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ArgPosition {
    /// Directly in the argument list.
    Argument,
    /// Where a key goes in an object literal that is an argument. `given`
    /// holds the keys already written, before or after the cursor.
    ObjectKey { given: Vec<String> },
    /// Where the value of a key goes, or inside a `[ ]` that is that value.
    ObjectValue { key: Option<String> },
    /// Anywhere else in the call: after a key but before its `:`, or
    /// deeper inside nested brackets.
    Other,
}

/// Works out the completion context at `offset`. `is_alias` says whether a
/// name is an import alias.
pub fn cursor_context(text: &str, offset: usize, is_alias: impl Fn(&str) -> bool) -> CursorContext {
    let offset = floor_boundary(text, offset);
    let line_start = line_start(text, offset);
    let prefix = &text[line_start..offset];
    match line_state(prefix) {
        LineState::Comment => return CursorContext::Nothing,
        LineState::String { quote } if is_import_from(&prefix[..quote]) => {
            return CursorContext::ProgramId { quoted: true, start: line_start + quote + 1 };
        }
        LineState::String { .. } => return CursorContext::Nothing,
        LineState::Code => {}
    }

    let word = ident_before(prefix);
    let before_word = &prefix[..prefix.len() - word.len()];
    if before_word.ends_with([' ', '\t']) && is_import_from(before_word) {
        return CursorContext::ProgramId { quoted: false, start: offset - word.len() };
    }
    if let Some(before_dot) = before_word.trim_end_matches([' ', '\t']).strip_suffix('.') {
        return match receiver(before_dot) {
            Some(alias) if is_alias(alias) => CursorContext::Instruction { alias: alias.to_string() },
            _ => CursorContext::Nothing,
        };
    }
    match enclosing_call(text, offset) {
        Some(call) => CursorContext::Call(call),
        None => CursorContext::Statement,
    }
}

/// The program call whose parentheses contain `offset`, if any.
pub fn enclosing_call(text: &str, offset: usize) -> Option<CallContext> {
    let offset = floor_boundary(text, offset);
    let mut start = line_start(text, offset);
    let mut end = offset;
    for lines_back in 0..MAX_CALL_LINES {
        let line = &text[start..end];
        if lines_back > 0 && ends_call_search(code_of(line)) {
            return None;
        }
        if let Some(call) = call_start(line) {
            return scan_call(text, start + call.open, offset, call.alias, call.instruction);
        }
        if start == 0 {
            return None;
        }
        end = start - 1;
        start = line_start(text, end);
    }
    None
}

/// What hover and go to definition act on.
#[derive(Debug)]
pub enum Target<'a> {
    /// An import alias, wherever it is written. `span` is that occurrence.
    Alias { import: &'a ImportInfo, span: Span },
    /// The program id string of an import.
    ProgramId { import: &'a ImportInfo },
    /// An instruction name after `<alias>.`. `call` is the parsed call it
    /// belongs to, when the line parses.
    Instruction { import: &'a ImportInfo, program: &'a Arc<Program>, index: usize, span: Span, call: Option<&'a CallInfo> },
}

pub fn target_at<'a>(text: &str, analysis: &'a Analysis, offset: usize) -> Option<Target<'a>> {
    let offset = floor_boundary(text, offset);
    for import in &analysis.imports {
        if import.program_id_span.touches(offset) {
            return Some(Target::ProgramId { import });
        }
        if import.alias_span.touches(offset) {
            return Some(Target::Alias { import, span: import.alias_span });
        }
    }
    for call in &analysis.calls {
        if call.instruction_span.touches(offset) {
            let import = analysis.import(&call.alias)?;
            let (program, index) = (call.program.as_ref()?, call.instruction?);
            return Some(Target::Instruction { import, program, index, span: call.instruction_span, call: Some(call) });
        }
        if call.alias_span.touches(offset) {
            return analysis.import(&call.alias).map(|import| Target::Alias { import, span: call.alias_span });
        }
    }

    // Not on anything the analysis knows: read the word under the cursor.
    let start_of_line = line_start(text, offset);
    let end_of_line = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    let start = offset - ident_before(&text[start_of_line..offset]).len();
    let end = offset + text[offset..end_of_line].find(|c| !is_ident_continue(c)).unwrap_or(end_of_line - offset);
    let word = &text[start..end];
    if !word.starts_with(is_ident_start) || line_state(&text[start_of_line..start]) != LineState::Code {
        return None;
    }
    let span = Span::new(start, end);
    if let Some(before_dot) = text[start_of_line..start].trim_end_matches([' ', '\t']).strip_suffix('.') {
        let import = analysis.import(receiver(before_dot)?)?;
        let program = import.program.as_ref()?;
        let instruction = program.instruction(word)?;
        let index = program.instructions.iter().position(|ix| std::ptr::eq(ix, instruction))?;
        return Some(Target::Instruction { import, program, index, span, call: None });
    }
    analysis.import(word).map(|import| Target::Alias { import, span })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineState {
    Code,
    Comment,
    /// Inside a string literal that starts at byte `quote` of the line.
    String { quote: usize },
}

/// What the end of `prefix`, the start of a line, is inside. Follows the
/// lexer: `#` and `//` start comments, `"` and `'` start strings, strings
/// end at the end of the line.
fn line_state(prefix: &str) -> LineState {
    let bytes = prefix.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => return LineState::Comment,
            b'/' if bytes.get(i + 1) == Some(&b'/') => return LineState::Comment,
            quote @ (b'"' | b'\'') => {
                let start = i;
                i += 1;
                loop {
                    match bytes.get(i) {
                        None => return LineState::String { quote: start },
                        Some(b'\\') => i += 2,
                        Some(&byte) if byte == quote => {
                            i += 1;
                            break;
                        }
                        Some(_) => i += 1,
                    }
                }
            }
            _ => i += 1,
        }
    }
    LineState::Code
}

fn line_start(text: &str, offset: usize) -> usize {
    text[..offset].rfind('\n').map_or(0, |i| i + 1)
}

/// The identifier characters at the end of `text`.
fn ident_before(text: &str) -> &str {
    // Identifier characters are ASCII, so counting bytes stays on a char
    // boundary: no byte of a multi-byte character is ASCII.
    let len = text.bytes().rev().take_while(|&byte| is_ident_continue(byte as char)).count();
    &text[text.len() - len..]
}

/// The name before a dot (`text` ends just before the dot), unless it is
/// itself after a dot, like `b` in `a.b.`.
fn receiver(text: &str) -> Option<&str> {
    let text = text.trim_end_matches([' ', '\t']);
    let name = ident_before(text);
    let chained = text[..text.len() - name.len()].trim_end_matches([' ', '\t']).ends_with('.');
    (name.starts_with(is_ident_start) && !chained).then_some(name)
}

/// Whether `text` is `import <name> from`.
fn is_import_from(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    matches!(words.as_slice(), ["import", alias, "from"] if is_identifier(alias))
}

/// A line's code: without indentation, comment or trailing whitespace.
fn code_of(line: &str) -> &str {
    line[..comment_start(line).unwrap_or(line.len())].trim()
}

/// Whether a line above the cursor shows that the cursor cannot be inside a
/// call that starts further up: an import, or a RootBit statement such as
/// `account x`, `let y = 1` or `accept`. A keyword followed by `:` or `,`
/// is an object key (accounts can be called `token` or `signer`).
fn ends_call_search(code: &str) -> bool {
    let word = code.split(|c: char| !is_ident_continue(c)).next().unwrap_or("");
    if word.is_empty() {
        return false;
    }
    let rest = &code[word.len()..];
    if word == "import" {
        return rest.starts_with([' ', '\t']);
    }
    if !KEYWORDS.contains(&word) {
        return false;
    }
    match rest.trim_start().chars().next() {
        None => matches!(word, "accept" | "end" | "done" | "else"),
        Some(':' | ',' | '}' | ']' | ')') => false,
        Some('(') => word == "invoke",
        Some(_) => rest.starts_with([' ', '\t']),
    }
}

struct CallStart<'a> {
    alias: &'a str,
    instruction: &'a str,
    /// Offset of the `(` in the line.
    open: usize,
}

/// Recognises a line that starts a call: `<name>.<name>(`, like the parser.
fn call_start(line: &str) -> Option<CallStart<'_>> {
    let leading = |at: usize| {
        let rest = &line[at..];
        let len = rest.find(|c| !is_ident_continue(c)).unwrap_or(rest.len());
        (len > 0 && rest.starts_with(is_ident_start)).then(|| &rest[..len])
    };
    let skip_blanks = |at: usize| at + line[at..].len() - line[at..].trim_start_matches([' ', '\t']).len();
    let alias_at = skip_blanks(0);
    let alias = leading(alias_at)?;
    if alias == "solana" {
        return None;
    }
    let dot = skip_blanks(alias_at + alias.len());
    if !line[dot..].starts_with('.') {
        return None;
    }
    let instruction_at = skip_blanks(dot + 1);
    let instruction = leading(instruction_at)?;
    let open = skip_blanks(instruction_at + instruction.len());
    line[open..].starts_with('(').then_some(CallStart { alias, instruction, open })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Key,
    AfterKey,
    Value,
}

struct Frame {
    open: char,
    commas: usize,
    slot: Slot,
    key: Option<String>,
    keys: Vec<String>,
}

/// Follows the brackets from the call's `(` at `open` to the cursor.
/// `None` when the call is closed before the cursor.
fn scan_call(text: &str, open: usize, cursor: usize, alias: &str, instruction: &str) -> Option<CallContext> {
    let mut lexer = Lexer::new(text, open, cursor);
    let mut stack: Vec<Frame> = Vec::new();
    loop {
        let token = lexer.next_token();
        match &token.kind {
            TokenKind::Eof => break,
            TokenKind::Punct(bracket @ ("(" | "[" | "{")) => {
                let open = bracket.chars().next().unwrap_or('(');
                let slot = if open == '{' { Slot::Key } else { Slot::Value };
                stack.push(Frame { open, commas: 0, slot, key: None, keys: Vec::new() });
            }
            TokenKind::Punct(")" | "]" | "}") => {
                stack.pop();
                if stack.is_empty() {
                    return None;
                }
            }
            TokenKind::Punct(",") => {
                if let Some(top) = stack.last_mut() {
                    top.commas += 1;
                    top.slot = Slot::Key;
                    top.key = None;
                }
            }
            TokenKind::Punct(":") => {
                if let Some(top) = stack.last_mut().filter(|top| top.open == '{') {
                    top.slot = Slot::Value;
                }
            }
            // A word that ends at the cursor is the one being typed.
            TokenKind::Ident(name) if token.span.end < cursor => {
                if let Some(top) = stack.last_mut().filter(|top| top.open == '{' && top.slot == Slot::Key) {
                    top.keys.push(name.clone());
                    top.key = Some(name.clone());
                    top.slot = Slot::AfterKey;
                }
            }
            _ => {}
        }
    }

    let argument = stack.first()?.commas;
    let position = match stack.as_slice() {
        [_] => ArgPosition::Argument,
        [_, object] if object.open == '{' => match object.slot {
            Slot::Key => {
                let mut given = object.keys.clone();
                given.extend(keys_after(text, cursor));
                ArgPosition::ObjectKey { given }
            }
            Slot::AfterKey => ArgPosition::Other,
            Slot::Value => ArgPosition::ObjectValue { key: object.key.clone() },
        },
        [_, object, list] if object.open == '{' && object.slot == Slot::Value && list.open == '[' => ArgPosition::ObjectValue { key: object.key.clone() },
        _ => ArgPosition::Other,
    };
    Some(CallContext { alias: alias.to_string(), instruction: instruction.to_string(), argument, position })
}

/// Keys written after the cursor in the object it is in, up to the
/// object's `}`. A word starting right at the cursor is the rest of the one
/// being typed and does not count.
fn keys_after(text: &str, cursor: usize) -> Vec<String> {
    let end = floor_boundary(text, cursor.saturating_add(LOOK_AHEAD));
    let mut lexer = Lexer::new(text, cursor, end);
    let mut keys = Vec::new();
    let mut depth = 0usize;
    let mut slot = Slot::Key;
    loop {
        let token = lexer.next_token();
        match &token.kind {
            TokenKind::Eof => break,
            TokenKind::Punct("(" | "[" | "{") => depth += 1,
            TokenKind::Punct(")" | "]" | "}") if depth == 0 => break,
            TokenKind::Punct(")" | "]" | "}") => depth -= 1,
            TokenKind::Punct(",") if depth == 0 => slot = Slot::Key,
            TokenKind::Punct(":") if depth == 0 => slot = Slot::Value,
            TokenKind::Ident(name) if depth == 0 && slot == Slot::Key => {
                if token.span.start != cursor {
                    keys.push(name.clone());
                }
                slot = Slot::AfterKey;
            }
            _ => {}
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::at_cursor;

    fn context(marked: &str) -> CursorContext {
        let cursor = marked.find('|').unwrap();
        let text = marked.replacen('|', "", 1);
        cursor_context(&text, cursor, |name| matches!(name, "memo" | "vault" | "spl"))
    }

    fn call(alias: &str, instruction: &str, argument: usize, position: ArgPosition) -> CursorContext {
        CursorContext::Call(CallContext { alias: alias.into(), instruction: instruction.into(), argument, position })
    }

    fn keys(given: &[&str]) -> ArgPosition {
        ArgPosition::ObjectKey { given: given.iter().map(|key| key.to_string()).collect() }
    }

    fn value(key: &str) -> ArgPosition {
        ArgPosition::ObjectValue { key: Some(key.to_string()) }
    }

    #[test]
    fn instruction_after_an_alias_and_a_dot() {
        let instruction = CursorContext::Instruction { alias: "memo".into() };
        assert_eq!(context("memo.|"), instruction);
        assert_eq!(context("program x\n  memo.add|"), instruction);
        assert_eq!(context("memo . ad|"), instruction);
        assert_eq!(context("memo.add|Memo(\"x\")"), instruction);
        assert_eq!(context("state.|"), CursorContext::Nothing);
        assert_eq!(context("x.memo.|"), CursorContext::Nothing);
        assert_eq!(context("1.|"), CursorContext::Nothing);
    }

    #[test]
    fn nothing_in_comments_and_ordinary_strings() {
        assert_eq!(context("# memo.|"), CursorContext::Nothing);
        assert_eq!(context("accept // memo.|"), CursorContext::Nothing);
        assert_eq!(context("memo.addMemo(\"memo.|"), CursorContext::Nothing);
        assert_eq!(context("memo.addMemo('it''s |"), CursorContext::Nothing);
        assert_eq!(context("memo.addMemo(\"a \\\" # b|"), CursorContext::Nothing);
    }

    #[test]
    fn program_id_in_an_import() {
        assert_eq!(context("import memo from \"|"), CursorContext::ProgramId { quoted: true, start: 18 });
        assert_eq!(context("import memo from \"Memo|\""), CursorContext::ProgramId { quoted: true, start: 18 });
        assert_eq!(context("  import memo from\"|"), CursorContext::ProgramId { quoted: true, start: 19 });
        assert_eq!(context("import memo from |"), CursorContext::ProgramId { quoted: false, start: 17 });
        assert_eq!(context("import memo from Me|"), CursorContext::ProgramId { quoted: false, start: 17 });
        assert_eq!(context("import memo fro|"), CursorContext::Statement);
        assert_eq!(context("let x = \"|"), CursorContext::Nothing);
    }

    #[test]
    fn arguments_of_a_call() {
        assert_eq!(context("memo.addMemo(|"), call("memo", "addMemo", 0, ArgPosition::Argument));
        assert_eq!(context("memo.addMemo(\"a, b\", |"), call("memo", "addMemo", 1, ArgPosition::Argument));
        assert_eq!(context("memo.addMemo(f(a, b), [1, 2], |)"), call("memo", "addMemo", 2, ArgPosition::Argument));
        assert_eq!(context("memo.addMemo(\"x\")|"), CursorContext::Statement);
        assert_eq!(context("memo.addMemo(\"x\")\n|"), CursorContext::Statement);
        assert_eq!(context("memo.addMemo|"), CursorContext::Instruction { alias: "memo".into() });
        assert_eq!(context("memo.addMemo([1, |"),call("memo", "addMemo", 0, ArgPosition::Other));
    }

    #[test]
    fn keys_and_values_of_the_accounts_object() {
        assert_eq!(context("vault.transfer(1, {|"), call("vault", "transfer", 1, keys(&[])));
        assert_eq!(context("vault.transfer(1, {|})"), call("vault", "transfer", 1, keys(&[])));
        assert_eq!(context("vault.transfer(1, { source, dest|"), call("vault", "transfer", 1, keys(&["source"])));
        assert_eq!(context("vault.transfer(1, { source: a, extras: [b], |"), call("vault", "transfer", 1, keys(&["source", "extras"])));
        assert_eq!(context("vault.transfer(1, { source: |"), call("vault", "transfer", 1, value("source")));
        assert_eq!(context("vault.transfer(1, { source: au|"), call("vault", "transfer", 1, value("source")));
        assert_eq!(context("vault.transfer(1, { extras: [a, |"), call("vault", "transfer", 1, value("extras")));
        assert_eq!(context("vault.transfer(1, { source |"), call("vault", "transfer", 1, ArgPosition::Other));
        assert_eq!(context("vault.transfer(1, { extras: [a], source: x }, |"), call("vault", "transfer", 2, ArgPosition::Argument));
    }

    #[test]
    fn keys_after_the_cursor_count_as_given() {
        assert_eq!(context("vault.transfer(1, { |, source, note: x, extras: [a, b] })"), call("vault", "transfer", 1, keys(&["source", "note", "extras"])));
        assert_eq!(context("vault.transfer(1, { sou|rce, authority })"), call("vault", "transfer", 1, keys(&["authority"])));
        assert_eq!(context("vault.transfer(1, { | source })"), call("vault", "transfer", 1, keys(&["source"])));
        assert_eq!(context("vault.transfer(1, { a, | }) // b, c"), call("vault", "transfer", 1, keys(&["a"])));
    }

    #[test]
    fn calls_over_several_lines() {
        let source = "program x\nvault.transfer(\n    amount, # the amount (in lamports\n    {\n        source,\n        token: t,\n        dest|\n    }\n)\naccept";
        assert_eq!(context(source), call("vault", "transfer", 1, keys(&["source", "token"])));
        // Keys named like RootBit keywords do not end the search...
        assert_eq!(context("spl.transfer(1, {\n    token,\n    signer,\n    |"), call("spl", "transfer", 1, keys(&["token", "signer"])));
        // ...but RootBit statements do.
        assert_eq!(context("memo.addMemo(\"x\"\naccount payer signer\n|"), CursorContext::Statement);
        assert_eq!(context("memo.addMemo(\"x\"\naccept\n|"), CursorContext::Statement);
        assert_eq!(context("memo.addMemo(\"x\"\nimport spl from \"S\"\n|"), CursorContext::Statement);
        // A call that closed above the cursor.
        assert_eq!(context("memo.addMemo(\n  \"x\"\n)\n|"), CursorContext::Statement);
    }

    #[test]
    fn finds_targets_from_the_analysis_and_from_the_text() {
        let check = |marked: &str| {
            let (text, cursor, analysis) = at_cursor(marked);
            match target_at(&text, &analysis, cursor) {
                Some(Target::Alias { import, span }) => format!("alias {} {}", import.alias, &text[span.start..span.end]),
                Some(Target::ProgramId { import }) => format!("id {}", import.alias),
                Some(Target::Instruction { program, index, call, .. }) => {
                    format!("ix {} {}", program.instructions[index].name, if call.is_some() { "parsed" } else { "text" })
                }
                None => "none".into(),
            }
        };
        let import = "import memo from \"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\"\n";
        assert_eq!(check(&format!("{import}memo.add|Memo(\"x\")")), "ix addMemo parsed");
        assert_eq!(check(&format!("{import}me|mo.addMemo(\"x\")")), "alias memo memo");
        assert_eq!(check(&format!("{import}memo.add_m|emo(\"x\"")), "ix addMemo text");
        assert_eq!(check(&format!("{import}invoke(me|mo, [], [])")), "alias memo memo");
        assert_eq!(check(&format!("{import}# me|mo.addMemo")), "none");
        assert_eq!(check(&format!("{import}let s = \"me|mo\"")), "none");
        assert_eq!(check(&format!("{import}memo.nothing|Here(\"x\")")), "none");
        assert_eq!(check("import me|mo from \"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\""), "alias memo memo");
        assert_eq!(check("import memo from \"Memo|Sq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\""), "id memo");
        assert_eq!(check(&format!("{import}accept|")), "none");
    }
}
