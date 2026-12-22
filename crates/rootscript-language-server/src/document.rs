//! An open document and what is known about it.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lsp_types::Uri;
use rootscript::{analyze, Analysis, Diagnostic, IdlRegistry, LineIndex, Span};

use crate::convert;
use crate::idls::{IdlCache, Idls};

pub struct Document {
    pub uri: Uri,
    pub version: i32,
    pub text: String,
    /// Where the document lives on disk; `None` unless it has a `file:` URI.
    pub path: Option<PathBuf>,
    pub index: LineIndex,
    pub idls: Arc<Idls>,
    pub analysis: Analysis,
}

impl Document {
    pub fn new(uri: Uri, version: i32, text: String, cache: &mut IdlCache) -> Self {
        let path = convert::uri_to_path(&uri);
        let index = LineIndex::new(&text);
        let idls = cache.for_source(path.as_deref());
        let analysis = analyse(&text, &idls.registry);
        Document { uri, version, text, path, index, idls, analysis }
    }

    pub fn set_text(&mut self, version: i32, text: String, cache: &mut IdlCache) {
        self.version = version;
        self.text = text;
        self.index = LineIndex::new(&self.text);
        self.reanalyse(cache);
    }

    /// Analyses the text again, picking up IDL changes.
    pub fn reanalyse(&mut self, cache: &mut IdlCache) {
        self.idls = cache.for_source(self.path.as_deref());
        self.analysis = analyse(&self.text, &self.idls.registry);
    }

    pub fn dir(&self) -> Option<&Path> {
        self.path.as_deref().and_then(Path::parent)
    }

    pub fn registry(&self) -> &IdlRegistry {
        &self.idls.registry
    }

    pub fn lsp_diagnostics(&self) -> Vec<lsp_types::Diagnostic> {
        let source = convert::DiagnosticSource { text: &self.text, index: &self.index, imports: &self.analysis.imports, dir: self.dir() };
        convert::diagnostics(&source, &self.analysis.diagnostics, &self.idls.diagnostics)
    }

    pub fn range(&self, span: Span) -> lsp_types::Range {
        convert::range(&self.index, &self.text, span)
    }

    pub fn offset(&self, position: lsp_types::Position) -> usize {
        convert::offset(&self.index, &self.text, position)
    }
}

/// Runs the analyser, turning a crash into a diagnostic instead of taking
/// the server down with it.
fn analyse(text: &str, registry: &IdlRegistry) -> Analysis {
    match catch_unwind(AssertUnwindSafe(|| analyze(text, registry))) {
        Ok(analysis) => analysis,
        Err(_) => {
            log!("internal error: the RootScript analyser panicked; reporting an empty analysis");
            let mut analysis = analyze("", &IdlRegistry::empty());
            analysis.diagnostics.push(Diagnostic::error(
                "internal error: the RootScript analyser crashed on this file; please report it (the server log has details)",
                Span::new(0, 0),
            ));
            analysis.output = None;
            analysis
        }
    }
}

/// Applies an LSP content change to `text`. A change without a range
/// replaces everything.
pub fn apply_change(text: &mut String, change: lsp_types::TextDocumentContentChangeEvent) {
    match change.range {
        None => *text = change.text,
        Some(range) => {
            let index = LineIndex::new(text);
            let start = convert::offset(&index, text, range.start);
            let end = convert::offset(&index, text, range.end).max(start);
            text.replace_range(start..end, &change.text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Position, Range, TextDocumentContentChangeEvent};

    #[test]
    fn absurd_nesting_is_a_diagnostic_not_a_crash() {
        // The compiler's parser limits nesting itself, so even a hundred
        // thousand open brackets come back as an ordinary error.
        let text = format!("program x\np.ix({}1{})\n", "[".repeat(100_000), "]".repeat(100_000));
        let analysis = analyse(&text, &IdlRegistry::empty());
        assert!(analysis.diagnostics.iter().any(|d| d.message.starts_with("values are nested more than")), "{:?}", analysis.diagnostics.first());
        assert!(analysis.output.is_none());
    }

    #[test]
    fn applies_full_and_ranged_changes() {
        let mut text = String::from("program a\naccept\n");
        apply_change(&mut text, TextDocumentContentChangeEvent { range: None, range_length: None, text: "program b\n🚀x\n".into() });
        assert_eq!(text, "program b\n🚀x\n");
        let range = Range::new(Position::new(1, 2), Position::new(1, 3));
        apply_change(&mut text, TextDocumentContentChangeEvent { range: Some(range), range_length: None, text: "yz".into() });
        assert_eq!(text, "program b\n🚀yz\n");
        // Out-of-range positions clamp instead of panicking.
        let range = Range::new(Position::new(9, 9), Position::new(1, 0));
        apply_change(&mut text, TextDocumentContentChangeEvent { range: Some(range), range_length: None, text: "!".into() });
        assert_eq!(text, "program b\n🚀yz\n!");
    }
}
