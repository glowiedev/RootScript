//! Diagnostics and their terminal rendering.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::span::{LineIndex, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Warning,
    Error,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

/// One problem found while loading IDLs or compiling a source file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: String,
    /// Location in the RootScript source. `None` for problems that are not
    /// tied to a source location (for example a broken IDL file).
    pub span: Option<Span>,
    /// Set when the diagnostic is about a file other than the RootScript
    /// source, such as an IDL.
    pub path: Option<PathBuf>,
    /// Extra lines shown under the message (`help:` / `note:` text).
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn error(message: impl Into<String>, span: Span) -> Self {
        Diagnostic { severity: Severity::Error, message: message.into(), span: Some(span), path: None, notes: Vec::new() }
    }

    pub fn warning(message: impl Into<String>, span: Span) -> Self {
        Diagnostic { severity: Severity::Warning, message: message.into(), span: Some(span), path: None, notes: Vec::new() }
    }

    /// A diagnostic about another file (an IDL), with no source span.
    pub fn file(severity: Severity, path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Diagnostic { severity, message: message.into(), span: None, path: Some(path.into()), notes: Vec::new() }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    /// Renders the diagnostic in a compact rustc-like format.
    ///
    /// `source_name` and `source` describe the RootScript file that spans
    /// refer to. Set `color` to emit ANSI colours.
    pub fn render(&self, source_name: &str, source: &str, index: &LineIndex, color: bool) -> String {
        let paint = |code: &str, text: &str| {
            if color {
                format!("\x1b[{code}m{text}\x1b[0m")
            } else {
                text.to_string()
            }
        };
        let severity_color = match self.severity {
            Severity::Error => "1;31",
            Severity::Warning => "1;33",
        };
        let mut out = String::new();
        let _ = writeln!(out, "{}{}", paint(severity_color, self.severity.label()), paint("1", &format!(": {}", self.message)));

        match (self.span, &self.path) {
            (Some(span), _) => {
                let start = index.position(source, span.start);
                let line_span = index.line_span(source, start.line);
                let line_text = &source[line_span.start..line_span.end];
                let gutter = (start.line + 1).to_string();
                let pad = " ".repeat(gutter.len());
                let _ = writeln!(out, "{pad}{} {source_name}:{}:{}", paint("1;34", "-->"), start.line + 1, start.column + 1);
                let _ = writeln!(out, "{pad} {}", paint("1;34", "|"));
                let _ = writeln!(out, "{} {} {}", paint("1;34", &gutter), paint("1;34", "|"), line_text.replace('\t', " "));
                // Underline the part of the span that falls on the first line.
                let end = span.end.clamp(span.start, line_span.end);
                let width = source[span.start.min(line_span.end)..end].chars().count().max(1);
                let _ = writeln!(
                    out,
                    "{pad} {} {}{}",
                    paint("1;34", "|"),
                    " ".repeat(start.column),
                    paint(severity_color, &"^".repeat(width))
                );
                for note in &self.notes {
                    let _ = writeln!(out, "{pad} {} {note}", paint("1;34", "="));
                }
            }
            (None, Some(path)) => {
                let _ = writeln!(out, " {} {}", paint("1;34", "-->"), path.display());
                for note in &self.notes {
                    let _ = writeln!(out, "  {} {note}", paint("1;34", "="));
                }
            }
            (None, None) => {
                for note in &self.notes {
                    let _ = writeln!(out, "  {} {note}", paint("1;34", "="));
                }
            }
        }
        out
    }
}

/// Renders a list of diagnostics, each followed by a blank line.
pub fn render_all(diagnostics: &[Diagnostic], source_path: &Path, source: &str, color: bool) -> String {
    let index = LineIndex::new(source);
    let name = source_path.display().to_string();
    let mut out = String::new();
    for diagnostic in diagnostics {
        out.push_str(&diagnostic.render(&name, source, &index, color));
        out.push('\n');
    }
    out
}

/// Picks the candidate closest to `name`, if any is close enough to be a
/// plausible typo.
pub fn did_you_mean<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let lower = name.to_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        let distance = edit_distance(&lower, &candidate.to_lowercase());
        let limit = (name.chars().count().max(candidate.chars().count()) / 3).max(1);
        if distance <= limit && best.is_none_or(|(d, _)| distance < d) {
            best = Some((distance, candidate));
        }
    }
    best.map(|(_, candidate)| candidate)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous + usize::from(ca != cb);
            previous = row[j + 1];
            row[j + 1] = substitution.min(row[j] + 1).min(previous + 1);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_close_names_only() {
        let names = ["addMemo", "transfer", "transferChecked"];
        assert_eq!(did_you_mean("addMemoo", names), Some("addMemo"));
        assert_eq!(did_you_mean("ADDMEMO", names), Some("addMemo"));
        assert_eq!(did_you_mean("tranfer", names), Some("transfer"));
        assert_eq!(did_you_mean("initialize", names), None);
    }

    #[test]
    fn renders_source_snippet() {
        let source = "program hello\nmemo.addMemoo(\"hi\")\n";
        let index = LineIndex::new(source);
        let start = source.find("addMemoo").unwrap();
        let rendered = Diagnostic::error("unknown instruction `addMemoo`", Span::new(start, start + 8))
            .with_note("help: did you mean `addMemo`?")
            .render("main.rootscript", source, &index, false);
        assert_eq!(
            rendered,
            "error: unknown instruction `addMemoo`\n --> main.rootscript:2:6\n  |\n2 | memo.addMemoo(\"hi\")\n  |      ^^^^^^^^\n  = help: did you mean `addMemo`?\n"
        );
    }
}
