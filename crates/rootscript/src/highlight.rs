//! Classifies the tokens of a RootScript file for syntax highlighting.
//!
//! This covers the whole file, including the RootBit lines that RootScript
//! passes through, so an editor needs no separate grammar.

use crate::ast::LineKind;
use crate::lexer::{Lexer, Token, TokenKind};
use crate::rootbit::{BUILTINS, KEYWORDS, TYPES};
use crate::span::Span;
use crate::transpile::Analysis;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HighlightKind {
    Keyword,
    Comment,
    String,
    Number,
    Operator,
    /// A built-in type name such as `u64`.
    Type,
    /// An imported program, e.g. `memo` in `memo.addMemo(...)`.
    Namespace,
    /// An instruction or function being called.
    Function,
    /// A field after a dot, or a key in an object literal.
    Property,
    Variable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighlightToken {
    pub span: Span,
    pub kind: HighlightKind,
}

/// Returns the highlighted tokens of `source` in order. Tokens never
/// overlap and never span more than one line.
pub fn highlight(source: &str, analysis: &Analysis) -> Vec<HighlightToken> {
    let mut out = Vec::new();
    for line in &analysis.file.lines {
        // The code span has no trailing `;`, which needs no colour anyway.
        let mut lexer = Lexer::new(source, line.code.start, line.code.end);
        let mut tokens: Vec<Token> = Vec::new();
        loop {
            let token = lexer.next_token();
            if token.kind == TokenKind::Eof {
                break;
            }
            tokens.push(token);
        }
        let rootscript_line = !matches!(line.kind, LineKind::Raw);
        for (i, token) in tokens.iter().enumerate() {
            let previous = i.checked_sub(1).map(|p| &tokens[p]);
            let next = tokens.get(i + 1);
            let kind = match &token.kind {
                TokenKind::Str(_) => HighlightKind::String,
                TokenKind::Number(_) => HighlightKind::Number,
                TokenKind::Punct("(" | ")" | "[" | "]" | "{" | "}" | "," | ";" | "." | ":") => continue,
                TokenKind::Punct(_) | TokenKind::Other(_) => HighlightKind::Operator,
                TokenKind::Ident(name) => {
                    let name = name.as_str();
                    let after_dot = previous.is_some_and(|p| p.is_punct("."));
                    let before_paren = next.is_some_and(|n| n.is_punct("("));
                    let is_import_keyword = matches!(line.kind, LineKind::Import(_)) && matches!(name, "import" | "from");
                    let is_literal = rootscript_line && matches!(name, "true" | "false" | "null") && !before_paren;
                    if after_dot {
                        if before_paren {
                            HighlightKind::Function
                        } else {
                            HighlightKind::Property
                        }
                    } else if analysis.import(name).is_some() {
                        HighlightKind::Namespace
                    } else if is_import_keyword || is_literal {
                        HighlightKind::Keyword
                    } else if rootscript_line && next.is_some_and(|n| n.is_punct(":")) {
                        HighlightKind::Property
                    } else if TYPES.contains(&name) {
                        HighlightKind::Type
                    } else if before_paren && (BUILTINS.contains(&name) || !KEYWORDS.contains(&name)) {
                        HighlightKind::Function
                    } else if KEYWORDS.contains(&name) && !rootscript_line {
                        HighlightKind::Keyword
                    } else {
                        HighlightKind::Variable
                    }
                }
                TokenKind::Eof => continue,
            };
            out.push(HighlightToken { span: token.span, kind });
        }
        if let Some(comment) = line.comment {
            out.push(HighlightToken { span: comment, kind: HighlightKind::Comment });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idl::IdlRegistry;
    use crate::transpile::analyze;

    fn kinds(source: &str) -> Vec<(&str, HighlightKind)> {
        let analysis = analyze(source, &IdlRegistry::empty());
        highlight(source, &analysis).into_iter().map(|token| (&source[token.span.start..token.span.end], token.kind)).collect()
    }

    #[test]
    fn highlights_rootscript_and_rootbit_lines() {
        use HighlightKind::*;
        let source = "program hello // greet\nimport memo from \"Memo\"\naccount payer signer mut\nlet fee:u64 = amount * 2\nmemo.addMemo(\"Hi\", { signers: [payer], flag: true })\ninvoke(memo, [sign(payer)], [u8(1)])\n";
        assert_eq!(
            kinds(source),
            [
                ("program", Keyword),
                ("hello", Variable),
                ("// greet", Comment),
                ("import", Keyword),
                ("memo", Namespace),
                ("from", Keyword),
                ("\"Memo\"", String),
                ("account", Keyword),
                ("payer", Variable),
                ("signer", Keyword),
                ("mut", Keyword),
                ("let", Keyword),
                ("fee", Variable),
                ("u64", Type),
                ("=", Operator),
                ("amount", Variable),
                ("*", Operator),
                ("2", Number),
                ("memo", Namespace),
                ("addMemo", Function),
                ("\"Hi\"", String),
                ("signers", Property),
                ("payer", Variable),
                ("flag", Property),
                ("true", Keyword),
                ("invoke", Keyword),
                ("memo", Namespace),
                ("sign", Function),
                ("payer", Variable),
                ("u8", Type),
                ("1", Number),
            ]
        );
    }

    #[test]
    fn tokens_are_ordered_and_stay_on_their_line() {
        let source = "a.b(1, { // one\n  c, # two\n}) // three\nstate.total = state.total + 1\n";
        let analysis = analyze(source, &IdlRegistry::empty());
        let tokens = highlight(source, &analysis);
        assert!(tokens.windows(2).all(|pair| pair[0].span.end <= pair[1].span.start));
        assert!(tokens.iter().all(|token| !source[token.span.start..token.span.end].contains('\n')));
        let comments = tokens.iter().filter(|token| token.kind == HighlightKind::Comment).count();
        assert_eq!(comments, 3);
        let properties: Vec<&str> =
            tokens.iter().filter(|t| t.kind == HighlightKind::Property).map(|t| &source[t.span.start..t.span.end]).collect();
        assert_eq!(properties, ["total", "total"]);
    }
}
