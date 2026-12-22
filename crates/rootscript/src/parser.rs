//! Turns RootScript source text into a [`SourceFile`].

use std::collections::VecDeque;

use crate::ast::*;
use crate::diagnostics::Diagnostic;
use crate::lexer::{comment_start, is_ident_continue, is_ident_start, Lexer, Token, TokenKind};
use crate::span::{LineIndex, Span};

/// Parses a whole file. Parsing never fails outright: lines that cannot be
/// understood are marked [`LineKind::Invalid`] and reported in the returned
/// diagnostics.
pub fn parse(source: &str) -> (SourceFile, Vec<Diagnostic>) {
    let index = LineIndex::new(source);
    let mut diagnostics = Vec::new();
    let mut lines: Vec<Line> = (0..index.line_count()).map(|number| scan_line(source, &index, number)).collect();

    let mut number = 0;
    while number < lines.len() {
        let code = lines[number].code;
        let text = &source[code.start..code.end];
        if leading_ident(text) == Some("import") && !text[6..].starts_with(is_ident_continue) {
            lines[number].kind = match parse_import(source, code, &mut diagnostics) {
                Some(import) => LineKind::Import(import),
                None => LineKind::Invalid,
            };
        } else if looks_like_call(text) && leading_ident(text) != Some("solana") {
            match parse_call(source, &index, code.start, &mut diagnostics) {
                Some(call) => {
                    let last = index.line_of(call.span.end);
                    lines[number].kind = LineKind::Call(call);
                    for line in &mut lines[number + 1..=last] {
                        line.kind = LineKind::Continuation;
                    }
                    number = last;
                }
                None => lines[number].kind = LineKind::Invalid,
            }
        }
        number += 1;
    }
    (SourceFile { lines }, diagnostics)
}

/// Splits one physical line into code and comment.
fn scan_line(source: &str, index: &LineIndex, number: usize) -> Line {
    let span = index.line_span(source, number);
    let text = &source[span.start..span.end];
    let comment_at = comment_start(text);
    let code_text = &text[..comment_at.unwrap_or(text.len())];
    let indent = code_text.len() - code_text.trim_start().len();
    let mut code = code_text.trim();
    if let Some(stripped) = code.strip_suffix(';') {
        code = stripped.trim_end();
    }
    let start = span.start + indent.min(code_text.len());
    Line {
        span,
        code: Span::new(start, start + code.len()),
        comment: comment_at.map(|at| Span::new(span.start + at, span.end)),
        kind: LineKind::Raw,
    }
}

fn leading_ident(text: &str) -> Option<&str> {
    if !text.starts_with(is_ident_start) {
        return None;
    }
    let len = text.find(|c| !is_ident_continue(c)).unwrap_or(text.len());
    Some(&text[..len])
}

/// Whether the line starts with `name.name(`, the shape of a program call.
/// No RootBit statement other than the `solana.` library forms has it.
fn looks_like_call(text: &str) -> bool {
    let Some(program) = leading_ident(text) else { return false };
    let rest = text[program.len()..].trim_start();
    let Some(rest) = rest.strip_prefix('.') else { return false };
    let rest = rest.trim_start();
    let Some(instruction) = leading_ident(rest) else { return false };
    rest[instruction.len()..].trim_start().starts_with('(')
}

fn parse_import(source: &str, code: Span, diagnostics: &mut Vec<Diagnostic>) -> Option<Import> {
    const SHAPE: &str = "help: write `import <name> from \"<program id>\"`";
    let mut lexer = Lexer::new(source, code.start, code.end);
    let keyword = lexer.next_token();
    let alias = lexer.next_token();
    let TokenKind::Ident(alias_name) = &alias.kind else {
        let span = if alias.kind == TokenKind::Eof { keyword.span } else { alias.span };
        diagnostics.push(Diagnostic::error("expected a name for the imported program", span).with_note(SHAPE));
        return None;
    };
    let from = lexer.next_token();
    if !from.is_ident("from") {
        let span = if from.kind == TokenKind::Eof { alias.span } else { from.span };
        diagnostics.push(Diagnostic::error("expected `from` after the import name", span).with_note(SHAPE));
        return None;
    }
    let id = lexer.next_token();
    let TokenKind::Str(program_id) = &id.kind else {
        let span = if id.kind == TokenKind::Eof { from.span } else { id.span };
        diagnostics.push(Diagnostic::error("expected the program id as a string", span).with_note(SHAPE));
        return None;
    };
    if !lexer.errors.is_empty() {
        diagnostics.append(&mut lexer.errors);
        return None;
    }
    let extra = lexer.next_token();
    if extra.kind != TokenKind::Eof {
        diagnostics.push(Diagnostic::error("unexpected text after import", Span::new(extra.span.start, code.end)));
        return None;
    }
    Some(Import {
        alias: Ident { name: alias_name.clone(), span: alias.span },
        program_id: StrLit { value: program_id.clone(), span: id.span },
        span: code,
    })
}

fn parse_call(source: &str, index: &LineIndex, start: usize, diagnostics: &mut Vec<Diagnostic>) -> Option<Call> {
    let first_line_end = index.line_span(source, index.line_of(start)).end;
    let mut parser = CallParser { source, lexer: Lexer::new(source, start, source.len()), peeked: VecDeque::new(), errors: Vec::new(), depth: 0 };

    let program = parser.next();
    parser.next(); // `.`
    let instruction = parser.next();
    let open = parser.next();
    let (TokenKind::Ident(program_name), TokenKind::Ident(instruction_name)) = (&program.kind, &instruction.kind) else {
        unreachable!("looks_like_call checked the shape");
    };

    let mut args = Vec::new();
    let close = loop {
        let token = parser.peek(0).clone();
        match &token.kind {
            TokenKind::Punct(")") => break Some(parser.next()),
            TokenKind::Eof => break None,
            TokenKind::Punct(",") => {
                parser.errors.push(Diagnostic::error("expected a value before `,`", token.span));
                parser.next();
                continue;
            }
            TokenKind::Punct("]" | "}") => {
                parser.errors.push(Diagnostic::error(format!("unmatched `{}`", &source[token.span.start..token.span.end]), token.span));
                parser.next();
                continue;
            }
            _ => {}
        }
        if let Some(value) = parser.value() {
            args.push(value);
        }
        let after = parser.peek(0).clone();
        match &after.kind {
            TokenKind::Punct(",") => {
                parser.next();
            }
            TokenKind::Punct(")") | TokenKind::Eof => {}
            _ => {
                parser.errors.push(Diagnostic::error("expected `,` or `)`", after.span));
                parser.skip_to_delimiter();
            }
        }
    };

    let mut errors = std::mem::take(&mut parser.lexer.errors);
    errors.append(&mut parser.errors);

    let Some(close) = close else {
        // Without a closing parenthesis there is no telling where the call
        // was meant to end, so only the first line is blamed.
        errors.retain(|error| error.span.is_some_and(|span| span.start <= first_line_end));
        errors.push(
            Diagnostic::error("this `(` is never closed", open.span).with_note("help: add the matching `)`"),
        );
        errors.sort_by_key(|error| error.span.map(|span| span.start));
        diagnostics.append(&mut errors);
        return None;
    };

    // Nothing but an optional `;` and a comment may follow on the last line.
    let line_end = index.line_span(source, index.line_of(close.span.end)).end;
    let rest = &source[close.span.end..line_end];
    let rest = &rest[..comment_start(rest).unwrap_or(rest.len())];
    let trimmed = rest.trim();
    let trimmed = trimmed.strip_prefix(';').unwrap_or(trimmed).trim();
    if !trimmed.is_empty() {
        let at = close.span.end + rest.find(trimmed).unwrap_or(0);
        errors.push(
            Diagnostic::error("unexpected text after program call", Span::new(at, at + trimmed.len()))
                .with_note("note: a program call is a whole statement; it produces no value"),
        );
    }

    let failed = !errors.is_empty();
    errors.sort_by_key(|error| error.span.map(|span| span.start));
    diagnostics.append(&mut errors);
    if failed {
        return None;
    }
    Some(Call {
        program: Ident { name: program_name.clone(), span: program.span },
        instruction: Ident { name: instruction_name.clone(), span: instruction.span },
        args,
        span: program.span.to(close.span),
        args_span: Span::new(open.span.end, close.span.start),
    })
}

/// How deeply arrays and objects may nest inside a call's arguments. No
/// IDL type comes close, and the limit keeps hostile input from exhausting
/// the stack.
const MAX_NESTING: usize = 64;

struct CallParser<'a> {
    source: &'a str,
    lexer: Lexer<'a>,
    peeked: VecDeque<Token>,
    errors: Vec<Diagnostic>,
    /// Arrays and objects currently open around the value being parsed.
    depth: usize,
}

impl CallParser<'_> {
    fn peek(&mut self, n: usize) -> &Token {
        while self.peeked.len() <= n {
            let token = self.lexer.next_token();
            self.peeked.push_back(token);
        }
        &self.peeked[n]
    }

    fn next(&mut self) -> Token {
        self.peek(0);
        self.peeked.pop_front().expect("peek filled the buffer")
    }

    fn is_delimiter(token: &Token) -> bool {
        matches!(token.kind, TokenKind::Punct("," | ")" | "]" | "}") | TokenKind::Eof)
    }

    /// Skips the rest of the current argument.
    fn skip_to_delimiter(&mut self) {
        let mut depth = 0usize;
        loop {
            let token = self.peek(0);
            match token.kind {
                TokenKind::Eof => return,
                TokenKind::Punct("(" | "[" | "{") => depth += 1,
                TokenKind::Punct(")" | "]" | "}") if depth == 0 => return,
                TokenKind::Punct(")" | "]" | "}") => depth -= 1,
                TokenKind::Punct(",") if depth == 0 => return,
                _ => {}
            }
            self.next();
        }
    }

    /// Skips the rest of a parenthesised item, including its `)`.
    fn skip_past_close(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek(0).kind {
                TokenKind::Eof => return,
                TokenKind::Punct("(" | "[" | "{") => depth += 1,
                TokenKind::Punct(")") if depth == 0 => {
                    self.next();
                    return;
                }
                TokenKind::Punct(")" | "]" | "}") => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.next();
        }
    }

    fn value(&mut self) -> Option<Value> {
        let first = self.peek(0).clone();
        match &first.kind {
            TokenKind::Str(text) => {
                self.next();
                if !Self::is_delimiter(self.peek(0)) {
                    let span = self.peek(0).span;
                    self.errors.push(Diagnostic::error("unexpected text after string literal", span));
                    self.skip_to_delimiter();
                    return None;
                }
                Some(Value { kind: ValueKind::Str(text.clone()), span: first.span })
            }
            TokenKind::Punct("[" | "{") if self.depth >= MAX_NESTING => {
                self.errors.push(Diagnostic::error(format!("values are nested more than {MAX_NESTING} levels deep"), first.span));
                self.skip_to_delimiter();
                None
            }
            TokenKind::Punct("[") => self.nested(Self::array),
            TokenKind::Punct("{") => self.nested(Self::object),
            TokenKind::Number(raw) if Self::is_delimiter(self.peek(1)) => {
                self.next();
                self.number(raw, false, first.span)
            }
            TokenKind::Punct("-") if matches!(self.peek(1).kind, TokenKind::Number(_)) && Self::is_delimiter(self.peek(2)) => {
                self.next();
                let number = self.next();
                let TokenKind::Number(raw) = &number.kind else { unreachable!() };
                self.number(raw, true, first.span.to(number.span))
            }
            TokenKind::Ident(word) if matches!(word.as_str(), "true" | "false" | "null") && Self::is_delimiter(self.peek(1)) => {
                self.next();
                let kind = match word.as_str() {
                    "true" => ValueKind::Bool(true),
                    "false" => ValueKind::Bool(false),
                    _ => ValueKind::Null,
                };
                Some(Value { kind, span: first.span })
            }
            TokenKind::Ident(word) if word == "raw" && self.peek(1).is_punct("(") => self.raw(),
            _ => self.expression(),
        }
    }

    /// `raw(u8(a), u64(b), pubkey(c))`: RootBit data items, kept as written.
    fn raw(&mut self) -> Option<Value> {
        const SHAPE: &str = "note: `raw(...)` takes RootBit data items, which go into the instruction data as they are";
        let keyword = self.next();
        let open = self.next();
        let mut items = Vec::new();
        let mut ok = true;
        let close = loop {
            let token = self.peek(0).clone();
            match &token.kind {
                TokenKind::Punct(")") => break self.next(),
                TokenKind::Eof | TokenKind::Punct("]" | "}") => {
                    self.errors.push(Diagnostic::error("this `(` is never closed", open.span));
                    return None;
                }
                TokenKind::Punct(",") => {
                    self.errors.push(Diagnostic::error("expected a value before `,`", token.span));
                    self.next();
                    ok = false;
                    continue;
                }
                _ => {}
            }
            let kind = match &token.kind {
                TokenKind::Ident(name) if self.peek(1).is_punct("(") => RawKind::from_name(name),
                _ => None,
            };
            match kind {
                Some(kind) => {
                    self.next();
                    self.next(); // `(`
                    let expr = self.expression();
                    let end = self.peek(0).clone();
                    if end.is_punct(")") {
                        self.next();
                        match expr {
                            Some(Value { kind: ValueKind::Expr(expr), .. }) => items.push(RawItem { kind, expr, span: token.span.to(end.span) }),
                            _ => ok = false,
                        }
                    } else {
                        // `expression` stopped at a comma or a stray bracket.
                        // It has already reported an empty item itself.
                        if expr.is_some() {
                            self.errors.push(Diagnostic::error("expected `)`", end.span).with_note("note: a data item holds one expression"));
                        }
                        self.skip_past_close();
                        ok = false;
                    }
                }
                None => {
                    self.errors.push(Diagnostic::error("expected `u8(…)`, `u64(…)` or `pubkey(…)`", token.span).with_note(SHAPE));
                    self.skip_to_delimiter();
                    ok = false;
                }
            }
            let after = self.peek(0).clone();
            match after.kind {
                TokenKind::Punct(",") => {
                    self.next();
                }
                TokenKind::Punct(")" | "]" | "}") | TokenKind::Eof => {}
                _ => {
                    self.errors.push(Diagnostic::error("expected `,` or `)`", after.span));
                    self.skip_to_delimiter();
                    ok = false;
                }
            }
        };
        if !Self::is_delimiter(self.peek(0)) {
            let span = self.peek(0).span;
            self.errors.push(Diagnostic::error("unexpected text after `raw(…)`", span).with_note(SHAPE));
            self.skip_to_delimiter();
            return None;
        }
        ok.then_some(Value { kind: ValueKind::Raw(items), span: keyword.span.to(close.span) })
    }

    fn nested(&mut self, parse: fn(&mut Self) -> Option<Value>) -> Option<Value> {
        self.depth += 1;
        let value = parse(self);
        self.depth -= 1;
        value
    }

    fn number(&mut self, raw: &str, negative: bool, span: Span) -> Option<Value> {
        match parse_number(raw, negative) {
            Ok(kind) => Some(Value { kind, span }),
            Err(message) => {
                self.errors.push(Diagnostic::error(message, span));
                None
            }
        }
    }

    fn array(&mut self) -> Option<Value> {
        let open = self.next();
        let mut items = Vec::new();
        let mut ok = true;
        loop {
            let token = self.peek(0).clone();
            match token.kind {
                TokenKind::Punct("]") => {
                    self.next();
                    return ok.then_some(Value { kind: ValueKind::Array(items), span: open.span.to(token.span) });
                }
                TokenKind::Eof | TokenKind::Punct(")" | "}") => {
                    self.errors.push(Diagnostic::error("this `[` is never closed", open.span));
                    return None;
                }
                TokenKind::Punct(",") => {
                    self.errors.push(Diagnostic::error("expected a value before `,`", token.span));
                    self.next();
                    ok = false;
                    continue;
                }
                _ => {}
            }
            match self.value() {
                Some(value) => items.push(value),
                None => ok = false,
            }
            let after = self.peek(0).clone();
            match after.kind {
                TokenKind::Punct(",") => {
                    self.next();
                }
                TokenKind::Punct("]") | TokenKind::Eof | TokenKind::Punct(")" | "}") => {}
                _ => {
                    self.errors.push(Diagnostic::error("expected `,` or `]`", after.span));
                    self.skip_to_delimiter();
                    ok = false;
                }
            }
        }
    }

    fn object(&mut self) -> Option<Value> {
        let open = self.next();
        let mut fields: Vec<Field> = Vec::new();
        let mut ok = true;
        loop {
            let token = self.next();
            let key = match &token.kind {
                TokenKind::Punct("}") => {
                    return ok.then_some(Value { kind: ValueKind::Object(fields), span: open.span.to(token.span) });
                }
                TokenKind::Ident(name) => Ident { name: name.clone(), span: token.span },
                TokenKind::Eof | TokenKind::Punct(")" | "]") => {
                    self.errors.push(Diagnostic::error("this `{` is never closed", open.span));
                    if token.kind != TokenKind::Eof {
                        self.peeked.push_front(token);
                    }
                    return None;
                }
                _ => {
                    self.errors.push(
                        Diagnostic::error("expected a field name", token.span)
                            .with_note("help: object entries look like `name: value`, or just `name`"),
                    );
                    self.skip_to_delimiter();
                    if self.peek(0).is_punct(",") {
                        self.next();
                    }
                    ok = false;
                    continue;
                }
            };
            if let Some(previous) = fields.iter().find(|field| field.key.name == key.name) {
                let _ = previous;
                self.errors.push(Diagnostic::error(format!("`{}` is given twice", key.name), key.span));
                ok = false;
            }
            if self.peek(0).is_punct(":") {
                self.next();
                if Self::is_delimiter(self.peek(0)) {
                    self.errors.push(Diagnostic::error(format!("expected a value for `{}`", key.name), key.span));
                    ok = false;
                } else {
                    match self.value() {
                        Some(value) => fields.push(Field { key, value, shorthand: false }),
                        None => ok = false,
                    }
                }
            } else {
                let value = Value { kind: ValueKind::Expr(key.name.clone()), span: key.span };
                fields.push(Field { key, value, shorthand: true });
            }
            let after = self.peek(0).clone();
            match after.kind {
                TokenKind::Punct(",") => {
                    self.next();
                }
                TokenKind::Punct("}") | TokenKind::Eof | TokenKind::Punct(")" | "]") => {}
                _ => {
                    self.errors.push(Diagnostic::error("expected `,` or `}`", after.span));
                    self.skip_to_delimiter();
                    if self.peek(0).is_punct(",") {
                        self.next();
                    }
                    ok = false;
                }
            }
        }
    }

    /// A RootBit expression: every token up to the next `,` or closing
    /// bracket at this nesting level, kept as written.
    fn expression(&mut self) -> Option<Value> {
        let mut text = String::new();
        let mut span: Option<Span> = None;
        let mut depth = 0usize;
        loop {
            let token = self.peek(0).clone();
            match token.kind {
                TokenKind::Eof => break,
                TokenKind::Punct("(" | "[" | "{") => depth += 1,
                TokenKind::Punct(")" | "]" | "}") if depth == 0 => break,
                TokenKind::Punct(")" | "]" | "}") => depth -= 1,
                TokenKind::Punct(",") if depth == 0 => break,
                _ => {}
            }
            self.next();
            if let Some(previous) = span {
                if token.span.start > previous.end {
                    text.push(' ');
                }
            }
            match &token.kind {
                // RootBit has no digit separators.
                TokenKind::Number(raw) => text.push_str(&raw.replace('_', "")),
                _ => text.push_str(&self.source[token.span.start..token.span.end]),
            }
            span = Some(span.map_or(token.span, |s| s.to(token.span)));
        }
        match span {
            Some(span) => Some(Value { kind: ValueKind::Expr(text), span }),
            None => {
                let at = self.peek(0).span;
                self.errors.push(Diagnostic::error("expected a value", at));
                None
            }
        }
    }
}

/// Parses a numeric literal as written in RootScript.
pub fn parse_number(raw: &str, negative: bool) -> Result<ValueKind, String> {
    let clean = raw.replace('_', "");
    let lower = clean.to_ascii_lowercase();
    let integer = if let Some(hex) = lower.strip_prefix("0x") {
        u128::from_str_radix(hex, 16)
    } else if let Some(binary) = lower.strip_prefix("0b") {
        u128::from_str_radix(binary, 2)
    } else if lower.contains(['.', 'e']) {
        return match clean.parse::<f64>() {
            Ok(value) if value.is_finite() => Ok(ValueKind::Float(if negative { -value } else { value })),
            _ => Err(format!("`{raw}` is not a valid number")),
        };
    } else {
        clean.parse::<u128>()
    };
    match integer {
        Ok(magnitude) => Ok(ValueKind::Int { negative: negative && magnitude != 0, magnitude }),
        Err(_) => Err(format!("`{raw}` is not a valid number or does not fit in 128 bits")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(source: &str) -> SourceFile {
        let (file, diagnostics) = parse(source);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        file
    }

    fn first_error(source: &str) -> String {
        let (_, diagnostics) = parse(source);
        diagnostics.first().map(|d| d.message.clone()).unwrap_or_default()
    }

    #[test]
    fn parses_the_vision_example() {
        let source = "program hello\nimport memo from \"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\"\nmemo.addMemo(\"Hello, World\")\naccept\n";
        let file = parse_ok(source);
        assert_eq!(file.lines.len(), 5);
        assert_eq!(file.lines[0].kind, LineKind::Raw);
        let import = file.imports().next().unwrap();
        assert_eq!(import.alias.name, "memo");
        assert_eq!(import.program_id.value, "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr");
        let call = file.calls().next().unwrap();
        assert_eq!((call.program.name.as_str(), call.instruction.name.as_str()), ("memo", "addMemo"));
        assert_eq!(call.args.len(), 1);
        assert_eq!(call.args[0].kind, ValueKind::Str("Hello, World".into()));
        assert_eq!(&source[call.args_span.start..call.args_span.end], "\"Hello, World\"");
        assert_eq!(file.lines[3].kind, LineKind::Raw);
    }

    #[test]
    fn parses_every_value_form() {
        let file = parse_ok("p.ix(1_000, -5, 0xff, 1.5, true, null, amount, state.total + f(1, 2), [1, [x]], { a, b: 2, c: { d: \"e\" } },)");
        let call = file.calls().next().unwrap();
        let kinds: Vec<&ValueKind> = call.args.iter().map(|v| &v.kind).collect();
        assert_eq!(kinds[0], &ValueKind::Int { negative: false, magnitude: 1000 });
        assert_eq!(kinds[1], &ValueKind::Int { negative: true, magnitude: 5 });
        assert_eq!(kinds[2], &ValueKind::Int { negative: false, magnitude: 255 });
        assert_eq!(kinds[3], &ValueKind::Float(1.5));
        assert_eq!(kinds[4], &ValueKind::Bool(true));
        assert_eq!(kinds[5], &ValueKind::Null);
        assert_eq!(kinds[6], &ValueKind::Expr("amount".into()));
        assert_eq!(kinds[7], &ValueKind::Expr("state.total + f(1, 2)".into()));
        let ValueKind::Array(items) = kinds[8] else { panic!() };
        assert_eq!(items.len(), 2);
        let ValueKind::Object(fields) = kinds[9] else { panic!() };
        assert_eq!(fields.len(), 3);
        assert!(fields[0].shorthand);
        assert_eq!(fields[0].value.kind, ValueKind::Expr("a".into()));
        assert_eq!(fields[1].value.kind, ValueKind::Int { negative: false, magnitude: 2 });
        assert_eq!(call.args.len(), 10);
    }

    #[test]
    fn parses_raw_data() {
        let file = parse_ok("p.ix(raw(u8(7), u64(data[0]), pubkey(owner.key), u64(f(a, b) + 1_0)), raw(), raw (u8(x),), raw)");
        let call = file.calls().next().unwrap();
        let ValueKind::Raw(items) = &call.args[0].kind else { panic!("{:?}", call.args[0]) };
        let written: Vec<(RawKind, &str)> = items.iter().map(|item| (item.kind, item.expr.as_str())).collect();
        assert_eq!(written, [(RawKind::U8, "7"), (RawKind::U64, "data[0]"), (RawKind::Pubkey, "owner.key"), (RawKind::U64, "f(a, b) + 10")]);
        assert_eq!(call.args[1].kind, ValueKind::Raw(Vec::new()));
        assert!(matches!(&call.args[2].kind, ValueKind::Raw(items) if items.len() == 1));
        // Without parentheses `raw` is an ordinary name.
        assert_eq!(call.args[3].kind, ValueKind::Expr("raw".into()));
        assert_eq!(call.args.len(), 4);
    }

    #[test]
    fn reports_malformed_raw_data() {
        assert_eq!(first_error("a.b(raw(1))"), "expected `u8(…)`, `u64(…)` or `pubkey(…)`");
        assert_eq!(first_error("a.b(raw(u32(x)))"), "expected `u8(…)`, `u64(…)` or `pubkey(…)`");
        assert_eq!(first_error("a.b(raw(u64()))"), "expected a value");
        assert_eq!(first_error("a.b(raw(u64(x) u8(y)))"), "expected `,` or `)`");
        assert_eq!(first_error("a.b(raw(u64(x)) + 1)"), "unexpected text after `raw(…)`");
        let (_, diagnostics) = parse("a.b(raw(u64(x, y), u8(1)), 2)");
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(messages, ["expected `)`"]);
        assert_eq!(first_error("a.b(raw(u64(x)"), "this `(` is never closed");
    }

    #[test]
    fn literals_inside_expressions_stay_expressions() {
        let file = parse_ok("p.ix(1 + x, true_flag, 1_0 * 2)");
        let call = file.calls().next().unwrap();
        assert_eq!(call.args[0].kind, ValueKind::Expr("1 + x".into()));
        assert_eq!(call.args[1].kind, ValueKind::Expr("true_flag".into()));
        assert_eq!(call.args[2].kind, ValueKind::Expr("10 * 2".into()));
    }

    #[test]
    fn multi_line_calls_claim_their_lines() {
        let source = "token.transfer(amount, { // go\n    source, # from\n    destination,\n}); // done\naccept";
        let file = parse_ok(source);
        assert!(matches!(file.lines[0].kind, LineKind::Call(_)));
        assert_eq!(file.lines[1].kind, LineKind::Continuation);
        assert_eq!(file.lines[3].kind, LineKind::Continuation);
        assert_eq!(file.lines[4].kind, LineKind::Raw);
        let comments: Vec<&str> = file.lines.iter().filter_map(|l| l.comment).map(|s| &source[s.start..s.end]).collect();
        assert_eq!(comments, ["// go", "# from", "// done"]);
    }

    #[test]
    fn rootbit_lines_pass_through() {
        let source = "state.amount = twice(state.amount);\nsolana.token_program(spl)\ninvoke(memo, [], [u8(1)])\nlet important = 1\n";
        let file = parse_ok(source);
        assert!(file.lines.iter().all(|line| line.kind == LineKind::Raw));
        assert_eq!(&source[file.lines[0].code.start..file.lines[0].code.end], "state.amount = twice(state.amount)");
    }

    #[test]
    fn reports_malformed_imports() {
        assert_eq!(first_error("import"), "expected a name for the imported program");
        assert_eq!(first_error("import memo"), "expected `from` after the import name");
        assert_eq!(first_error("import memo from Memo"), "expected the program id as a string");
        assert_eq!(first_error("import memo from \"x\" y"), "unexpected text after import");
        assert_eq!(first_error("import { a } from \"x\""), "expected a name for the imported program");
        assert_eq!(first_error("import memo from \"abc"), "unterminated string literal");
    }

    #[test]
    fn reports_malformed_calls() {
        assert_eq!(first_error("a.b(\"x\" y)"), "unexpected text after string literal");
        assert_eq!(first_error("a.b(1,, 2)"), "expected a value before `,`");
        assert_eq!(first_error("a.b({ 1: 2 })"), "expected a field name");
        assert_eq!(first_error("a.b({ x: 1, x: 2 })"), "`x` is given twice");
        assert_eq!(first_error("a.b(1) + 2"), "unexpected text after program call");
        assert_eq!(first_error("a.b([1, 2)"), "this `[` is never closed");
        assert_eq!(first_error("a.b(999999999999999999999999999999999999999999)"), "`999999999999999999999999999999999999999999` is not a valid number or does not fit in 128 bits");
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_stack_overflow() {
        let nested = |depth: usize| format!("a.b({}1{})", "[".repeat(depth), "]".repeat(depth));
        assert!(parse(&nested(MAX_NESTING)).1.is_empty());
        assert_eq!(first_error(&nested(MAX_NESTING + 1)), "values are nested more than 64 levels deep");
        let (_, diagnostics) = parse(&nested(200_000));
        assert_eq!(diagnostics[0].message, "values are nested more than 64 levels deep");
        let objects = format!("a.b({}1{})", "{ x: ".repeat(100_000), " }".repeat(100_000));
        assert_eq!(first_error(&objects), "values are nested more than 64 levels deep");
    }

    #[test]
    fn an_unclosed_call_only_claims_its_own_line() {
        let source = "a.b(\"x\"\nimport memo from \"y\"\naccept";
        let (file, diagnostics) = parse(source);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].message, "this `(` is never closed");
        assert_eq!(file.lines[0].kind, LineKind::Invalid);
        assert!(matches!(file.lines[1].kind, LineKind::Import(_)));
    }
}
