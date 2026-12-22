//! Semantic tokens: the only syntax colouring a RootScript file gets in Zed,
//! which has no grammar for the language.
//!
//! Only standard token types are used, because those are the ones editor
//! themes colour without extra configuration.

use lsp_types::{SemanticToken, SemanticTokenType, SemanticTokensLegend};
use rootscript::{HighlightKind, HighlightToken, LineIndex};

use crate::convert::floor_boundary;

/// Token types in legend order; a token's type is its index here.
const TYPES: [(HighlightKind, SemanticTokenType); 10] = [
    (HighlightKind::Keyword, SemanticTokenType::KEYWORD),
    (HighlightKind::Comment, SemanticTokenType::COMMENT),
    (HighlightKind::String, SemanticTokenType::STRING),
    (HighlightKind::Number, SemanticTokenType::NUMBER),
    (HighlightKind::Operator, SemanticTokenType::OPERATOR),
    (HighlightKind::Type, SemanticTokenType::TYPE),
    (HighlightKind::Namespace, SemanticTokenType::NAMESPACE),
    (HighlightKind::Function, SemanticTokenType::FUNCTION),
    (HighlightKind::Property, SemanticTokenType::PROPERTY),
    (HighlightKind::Variable, SemanticTokenType::VARIABLE),
];

pub fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend { token_types: TYPES.iter().map(|(_, ty)| ty.clone()).collect(), token_modifiers: Vec::new() }
}

fn type_index(kind: HighlightKind) -> u32 {
    TYPES.iter().position(|(k, _)| *k == kind).unwrap_or(TYPES.len() - 1) as u32
}

/// Encodes tokens in LSP's relative format, with UTF-16 columns and
/// lengths. Tokens are sorted first; empty and overlapping tokens are
/// dropped, and a token that runs past the end of its line is cut there.
pub fn encode(text: &str, index: &LineIndex, tokens: &[HighlightToken]) -> Vec<SemanticToken> {
    let mut sorted: Vec<&HighlightToken> = tokens.iter().collect();
    sorted.sort_by_key(|token| (token.span.start, token.span.end));

    let mut out = Vec::with_capacity(sorted.len());
    let (mut previous_line, mut previous_start) = (0u32, 0u32);
    let mut covered_to = 0usize;
    for token in sorted {
        let start = floor_boundary(text, token.span.start);
        if start < covered_to {
            continue;
        }
        let start_position = index.position(text, start);
        let line_end = index.line_span(text, start_position.line).end;
        let end = floor_boundary(text, token.span.end.min(line_end));
        if end <= start {
            continue;
        }
        covered_to = end;
        let line = start_position.line as u32;
        let column = start_position.utf16 as u32;
        let length: usize = text[start..end].chars().map(char::len_utf16).sum();
        let delta_line = line - previous_line;
        let delta_start = if delta_line == 0 { column - previous_start } else { column };
        out.push(SemanticToken { delta_line, delta_start, length: length as u32, token_type: type_index(token.kind), token_modifiers_bitset: 0 });
        previous_line = line;
        previous_start = column;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rootscript::{analyze, highlight, IdlRegistry, Span};

    /// Decodes back to (line, column, length, type name) for readable asserts.
    fn decode(tokens: &[SemanticToken]) -> Vec<(u32, u32, u32, String)> {
        let legend = legend();
        let (mut line, mut column) = (0, 0);
        tokens
            .iter()
            .map(|token| {
                if token.delta_line > 0 {
                    line += token.delta_line;
                    column = token.delta_start;
                } else {
                    column += token.delta_start;
                }
                (line, column, token.length, legend.token_types[token.token_type as usize].as_str().to_string())
            })
            .collect()
    }

    #[test]
    fn legend_uses_only_standard_types() {
        let names: Vec<String> = legend().token_types.iter().map(|ty| ty.as_str().to_string()).collect();
        assert_eq!(names, ["keyword", "comment", "string", "number", "operator", "type", "namespace", "function", "property", "variable"]);
    }

    #[test]
    fn encodes_relative_utf16_positions() {
        let text = "program hello # hi\nimport memo from \"Memo\"\nmemo.addMemo(\"🚀é\", { signers: [a] }) // done\n";
        let analysis = analyze(text, &IdlRegistry::empty());
        let tokens = highlight(text, &analysis);
        let index = LineIndex::new(text);
        let decoded = decode(&encode(text, &index, &tokens));
        let expected: Vec<(u32, u32, u32, &str)> = vec![
            (0, 0, 7, "keyword"),
            (0, 8, 5, "variable"),
            (0, 14, 4, "comment"),
            (1, 0, 6, "keyword"),
            (1, 7, 4, "namespace"),
            (1, 12, 4, "keyword"),
            (1, 17, 6, "string"),
            (2, 0, 4, "namespace"),
            (2, 5, 7, "function"),
            // "🚀é" is 4 UTF-16 units plus two quotes (7 bytes plus two).
            (2, 13, 5, "string"),
            (2, 22, 7, "property"),
            (2, 32, 1, "variable"),
            (2, 38, 7, "comment"),
        ];
        let actual: Vec<(u32, u32, u32, &str)> = decoded.iter().map(|(l, c, n, t)| (*l, *c, *n, t.as_str())).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn drops_overlaps_and_clamps_to_the_line() {
        let text = "abc\ndef";
        let index = LineIndex::new(text);
        let token = |start, end, kind| HighlightToken { span: Span::new(start, end), kind };
        let tokens = [
            token(4, 7, HighlightKind::Variable),
            token(0, 6, HighlightKind::Comment), // runs onto the next line
            token(1, 2, HighlightKind::Number),  // inside the previous token
            token(3, 3, HighlightKind::Number),  // empty
            token(5, 99, HighlightKind::Number), // overlaps, and past the end
        ];
        let decoded = decode(&encode(text, &index, &tokens));
        assert_eq!(decoded, [(0, 0, 3, "comment".to_string()), (1, 0, 3, "variable".to_string())]);
    }
}
