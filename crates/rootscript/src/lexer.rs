//! Tokens for RootScript's own constructs (imports and program calls).
//!
//! Lines that RootScript passes through to RootBit untouched are never fed to
//! this lexer for validation; RootBit remains the authority on those.

use crate::diagnostics::Diagnostic;
use crate::span::Span;

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Ident(String),
    /// A numeric literal, kept as written (`42`, `0xff`, `1_000`, `1.5`).
    Number(String),
    /// A string literal with escapes already decoded.
    Str(String),
    /// Punctuation or an operator, one or two characters long.
    Punct(&'static str),
    /// A character RootScript has no use for. It is kept so that RootBit
    /// expressions inside call arguments survive verbatim.
    Other(char),
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn is_punct(&self, text: &str) -> bool {
        matches!(&self.kind, TokenKind::Punct(p) if *p == text)
    }

    pub fn is_ident(&self, text: &str) -> bool {
        matches!(&self.kind, TokenKind::Ident(name) if name == text)
    }
}

const PUNCTUATION: &[&str] = &[
    "==", "!=", "<=", ">=", "::", "->", "(", ")", "[", "]", "{", "}", ",", ":", ";", ".", "=", "<", ">", "+", "-",
    "*", "/", "%", "&", "|", "^", "!",
];

pub fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

pub fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Whether `text` is a plain ASCII identifier.
pub fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(is_ident_start) && chars.all(is_ident_continue)
}

/// Returns the byte offset at which a comment (`#` or `//`) starts on `line`,
/// ignoring comment markers inside string literals.
pub fn comment_start(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => return Some(i),
            b'/' if bytes.get(i + 1) == Some(&b'/') => return Some(i),
            quote @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// A lexer over a region of the source. Whitespace, newlines and comments
/// are skipped; comment spans are recorded so callers can preserve them.
pub struct Lexer<'a> {
    source: &'a str,
    pos: usize,
    end: usize,
    pub comments: Vec<Span>,
    pub errors: Vec<Diagnostic>,
}

impl<'a> Lexer<'a> {
    /// Lexes `source[start..end]`. Spans are relative to the whole `source`.
    pub fn new(source: &'a str, start: usize, end: usize) -> Self {
        Lexer { source, pos: start, end, comments: Vec::new(), errors: Vec::new() }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    fn rest(&self) -> &'a str {
        &self.source[self.pos..self.end]
    }

    fn skip_trivia(&mut self) {
        loop {
            let rest = self.rest();
            let trimmed = rest.trim_start();
            self.pos += rest.len() - trimmed.len();
            if trimmed.starts_with('#') || trimmed.starts_with("//") {
                let len = trimmed.find('\n').unwrap_or(trimmed.len());
                let text = trimmed[..len].trim_end_matches('\r');
                self.comments.push(Span::new(self.pos, self.pos + text.len()));
                self.pos += len;
            } else {
                return;
            }
        }
    }

    pub fn next_token(&mut self) -> Token {
        self.skip_trivia();
        let start = self.pos;
        let rest = self.rest();
        let Some(first) = rest.chars().next() else {
            return Token { kind: TokenKind::Eof, span: Span::new(start, start) };
        };

        if is_ident_start(first) {
            let len = rest.find(|c| !is_ident_continue(c)).unwrap_or(rest.len());
            self.pos += len;
            return Token { kind: TokenKind::Ident(rest[..len].to_string()), span: Span::new(start, self.pos) };
        }
        if first.is_ascii_digit() {
            let len = number_len(rest);
            self.pos += len;
            return Token { kind: TokenKind::Number(rest[..len].to_string()), span: Span::new(start, self.pos) };
        }
        if first == '"' || first == '\'' {
            return self.string(first);
        }
        for punct in PUNCTUATION {
            if rest.starts_with(punct) {
                self.pos += punct.len();
                return Token { kind: TokenKind::Punct(punct), span: Span::new(start, self.pos) };
            }
        }
        self.pos += first.len_utf8();
        Token { kind: TokenKind::Other(first), span: Span::new(start, self.pos) }
    }

    fn string(&mut self, quote: char) -> Token {
        let start = self.pos;
        let rest = self.rest();
        let mut value = String::new();
        let mut chars = rest.char_indices().skip(1).peekable();
        let mut closed = None;
        while let Some((i, c)) = chars.next() {
            match c {
                '\n' | '\r' => break,
                c if c == quote => {
                    closed = Some(i + c.len_utf8());
                    break;
                }
                '\\' => {
                    let Some((_, escape)) = chars.next() else { break };
                    match escape {
                        'n' => value.push('\n'),
                        'r' => value.push('\r'),
                        't' => value.push('\t'),
                        '0' => value.push('\0'),
                        '\\' | '"' | '\'' | '/' => value.push(escape),
                        'x' | 'u' => {
                            let mut hex = String::new();
                            if escape == 'u' && chars.peek().is_some_and(|&(_, c)| c == '{') {
                                chars.next();
                                for (_, c) in chars.by_ref() {
                                    if c == '}' {
                                        break;
                                    }
                                    hex.push(c);
                                }
                            } else {
                                for _ in 0..if escape == 'x' { 2 } else { 4 } {
                                    if let Some(&(_, c)) = chars.peek() {
                                        if c.is_ascii_hexdigit() {
                                            hex.push(c);
                                            chars.next();
                                        }
                                    }
                                }
                            }
                            let decoded = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
                            let complete = escape == 'u' || hex.len() == 2;
                            match decoded {
                                Some(c) if complete => value.push(c),
                                _ => self.errors.push(Diagnostic::error(
                                    format!("invalid `\\{escape}` escape in string literal"),
                                    Span::new(start + i, start + i + 2),
                                )),
                            }
                        }
                        other => self.errors.push(
                            Diagnostic::error(
                                format!("unknown escape `\\{other}` in string literal"),
                                Span::new(start + i, start + i + 1 + other.len_utf8()),
                            )
                            .with_note("help: supported escapes are \\n \\r \\t \\0 \\\\ \\\" \\' \\xHH \\uHHHH \\u{H…}"),
                        ),
                    }
                }
                c => value.push(c),
            }
        }
        match closed {
            Some(len) => {
                self.pos += len;
            }
            None => {
                let len = rest.find(['\n', '\r']).unwrap_or(rest.len());
                self.pos += len;
                self.errors.push(Diagnostic::error("unterminated string literal", Span::new(start, self.pos)));
            }
        }
        Token { kind: TokenKind::Str(value), span: Span::new(start, self.pos) }
    }
}

/// Length of the numeric literal at the start of `text`.
fn number_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let digits = |from: usize, ok: fn(u8) -> bool| {
        let mut i = from;
        while i < bytes.len() && (ok(bytes[i]) || bytes[i] == b'_') {
            i += 1;
        }
        i
    };
    if bytes.len() > 1 && bytes[0] == b'0' && matches!(bytes[1], b'x' | b'X') {
        return digits(2, |b| b.is_ascii_hexdigit());
    }
    if bytes.len() > 1 && bytes[0] == b'0' && matches!(bytes[1], b'b' | b'B') {
        return digits(2, |b| b == b'0' || b == b'1');
    }
    let mut i = digits(0, |b| b.is_ascii_digit());
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i = digits(i + 1, |b| b.is_ascii_digit());
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(bytes.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if bytes.get(j).is_some_and(u8::is_ascii_digit) {
            i = digits(j, |b| b.is_ascii_digit());
        }
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<TokenKind> {
        let mut lexer = Lexer::new(source, 0, source.len());
        let mut out = Vec::new();
        loop {
            let token = lexer.next_token();
            if token.kind == TokenKind::Eof {
                break;
            }
            out.push(token.kind);
        }
        assert!(lexer.errors.is_empty(), "{:?}", lexer.errors);
        out
    }

    #[test]
    fn lexes_a_call() {
        use TokenKind::*;
        assert_eq!(
            kinds("memo.addMemo(\"Hello, World\", 0x1F, 1_000) // done"),
            vec![
                Ident("memo".into()),
                Punct("."),
                Ident("addMemo".into()),
                Punct("("),
                Str("Hello, World".into()),
                Punct(","),
                Number("0x1F".into()),
                Punct(","),
                Number("1_000".into()),
                Punct(")"),
            ]
        );
    }

    #[test]
    fn decodes_escapes_and_both_quote_styles() {
        assert_eq!(kinds(r#""a\n\"b\" \u{1F680} \x41""#), vec![TokenKind::Str("a\n\"b\" 🚀 A".into())]);
        assert_eq!(kinds(r#"'it\'s # not a comment'"#), vec![TokenKind::Str("it's # not a comment".into())]);
    }

    #[test]
    fn reports_unterminated_strings() {
        let source = "\"abc\nnext";
        let mut lexer = Lexer::new(source, 0, source.len());
        assert_eq!(lexer.next_token().kind, TokenKind::Str("abc".into()));
        assert_eq!(lexer.errors.len(), 1);
        assert_eq!(lexer.next_token().kind, TokenKind::Ident("next".into()));
    }

    #[test]
    fn finds_comment_starts_outside_strings() {
        assert_eq!(comment_start("accept"), None);
        assert_eq!(comment_start("accept # done"), Some(7));
        assert_eq!(comment_start("a // b # c"), Some(2));
        assert_eq!(comment_start(r#"memo.addMemo("see https://x.y #1") // note"#), Some(35));
        assert_eq!(comment_start(r#"f("a\"b // c")"#), None);
    }

    #[test]
    fn records_comments_while_skipping() {
        let source = "a, // first\n b # second\n";
        let mut lexer = Lexer::new(source, 0, source.len());
        while lexer.next_token().kind != TokenKind::Eof {}
        let texts: Vec<&str> = lexer.comments.iter().map(|s| &source[s.start..s.end]).collect();
        assert_eq!(texts, ["// first", "# second"]);
    }
}
