//! Conversions between the compiler's types (byte offsets, `Diagnostic`,
//! paths) and LSP's (UTF-16 positions, `lsp_types::Diagnostic`, URIs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use lsp_types::{DiagnosticRelatedInformation, DiagnosticSeverity, Location, NumberOrString, Position, Range, Uri};
use rootscript::{Diagnostic, ImportInfo, LineIndex, Severity, Span};
use serde_json::Value;

/// The largest char boundary at or before `offset`, clamped to the text.
pub fn floor_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The LSP position (line, UTF-16 column) of a byte offset.
pub fn position(index: &LineIndex, text: &str, offset: usize) -> Position {
    let position = index.position(text, floor_boundary(text, offset));
    Position::new(to_u32(position.line), to_u32(position.utf16))
}

pub fn range(index: &LineIndex, text: &str, span: Span) -> Range {
    let start = floor_boundary(text, span.start);
    let end = floor_boundary(text, span.end.max(start));
    Range::new(position(index, text, start), position(index, text, end))
}

/// The byte offset of an LSP position. Columns past the end of a line clamp
/// to the line end; lines past the end clamp to the end of the text.
pub fn offset(index: &LineIndex, text: &str, position: Position) -> usize {
    floor_boundary(text, index.offset_utf16(text, position.line as usize, position.character as usize))
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The local path of a `file:` URI. `None` for any other scheme, and for
/// `file:` URIs that name another host.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let text = uri.as_str();
    let rest = text.get(..5).filter(|scheme| scheme.eq_ignore_ascii_case("file:")).map(|_| &text[5..])?;
    let path = match rest.strip_prefix("//") {
        Some(after) => {
            let slash = after.find('/').unwrap_or(after.len());
            let host = &after[..slash];
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return None;
            }
            &after[slash..]
        }
        None => rest,
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let decoded = String::from_utf8(percent_decode(path)).ok()?;
    if decoded.is_empty() {
        return None;
    }
    if cfg!(windows) {
        // `/C:/dir/file` names `C:\dir\file`.
        let trimmed = match decoded.as_bytes() {
            [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => &decoded[1..],
            _ => &decoded[..],
        };
        return Some(PathBuf::from(trimmed.replace('/', "\\")));
    }
    Some(PathBuf::from(decoded))
}

/// A `file:` URI for an absolute path.
pub fn path_to_uri(path: &Path) -> Option<Uri> {
    if !path.is_absolute() {
        return None;
    }
    let text = path.to_str()?;
    let text = if cfg!(windows) { format!("/{}", text.replace('\\', "/")) } else { text.to_string() };
    let mut uri = String::from("file://");
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/!$&'()*+,;=:@".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    Uri::from_str(&uri).ok()
}

/// Percent-encodes what RFC 3986 does not allow in a URI, keeping valid
/// `%XX` escapes. `lsp_types::Uri` refuses such URIs, but clients send them:
/// Zed's file URIs leave `[`, `]`, `|` and `^` in paths as they are.
pub fn escape_uri(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    for (i, &byte) in bytes.iter().enumerate() {
        let escape = byte == b'%' && bytes.get(i + 1..i + 3).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit));
        if escape || byte.is_ascii_alphanumeric() || b"-._~:/?#@!$&'()*+,;=".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Rewrites every `"uri"` string in an incoming message that
/// `lsp_types::Uri` would refuse into its escaped form, remembering the
/// client's spelling in `originals` (escaped form to original).
pub fn normalize_uris(value: &mut Value, originals: &mut HashMap<String, String>) {
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                match item {
                    Value::String(text) if key == "uri" && Uri::from_str(text).is_err() => {
                        let escaped = escape_uri(text);
                        if Uri::from_str(&escaped).is_ok() {
                            let original = std::mem::replace(text, escaped.clone());
                            originals.insert(escaped, original);
                        }
                    }
                    _ => normalize_uris(item, originals),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| normalize_uris(item, originals)),
        _ => {}
    }
}

/// Puts the client's own spelling back into the `"uri"` strings of an
/// outgoing message.
pub fn restore_uris(value: &mut Value, originals: &HashMap<String, String>) {
    if originals.is_empty() {
        return;
    }
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                match item {
                    Value::String(text) if key == "uri" => {
                        if let Some(original) = originals.get(text.as_str()) {
                            text.clone_from(original);
                        }
                    }
                    _ => restore_uris(item, originals),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| restore_uris(item, originals)),
        _ => {}
    }
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|hex| std::str::from_utf8(hex).ok()).and_then(|hex| u8::from_str_radix(hex, 16).ok());
            if let Some(byte) = hex {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn severity(severity: Severity) -> DiagnosticSeverity {
    match severity {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
    }
}

/// The message with its `help:` / `note:` lines appended.
fn message(diagnostic: &Diagnostic) -> String {
    let mut text = diagnostic.message.clone();
    for note in &diagnostic.notes {
        text.push('\n');
        text.push_str(note);
    }
    text
}

/// Everything needed to place a document's diagnostics.
pub struct DiagnosticSource<'a> {
    pub text: &'a str,
    pub index: &'a LineIndex,
    pub imports: &'a [ImportInfo],
    /// The document's directory, for showing IDL paths relative to it.
    pub dir: Option<&'a Path>,
}

/// Converts the analysis diagnostics, then the IDL diagnostics.
pub fn diagnostics(source: &DiagnosticSource, analysis: &[Diagnostic], idl: &[Diagnostic]) -> Vec<lsp_types::Diagnostic> {
    let mut out = Vec::new();
    for diagnostic in analysis.iter().filter(|diagnostic| diagnostic.span.is_some() || diagnostic.path.is_none()) {
        out.push(lsp_diagnostic(diagnostic, range(source.index, source.text, diagnostic.span.unwrap_or_default()), message(diagnostic), None));
    }
    // IDL problems, and anything else without a span.
    for diagnostic in idl.iter().chain(analysis.iter().filter(|diagnostic| diagnostic.span.is_none() && diagnostic.path.is_some())) {
        let text = match &diagnostic.path {
            Some(path) => format!("{}: {}", display_path(path, source.dir), message(diagnostic)),
            None => message(diagnostic),
        };
        let related = diagnostic.path.as_deref().and_then(path_to_uri).map(|uri| {
            vec![DiagnosticRelatedInformation { location: Location::new(uri, Range::default()), message: diagnostic.message.clone() }]
        });
        let targets = idl_targets(diagnostic, source.imports);
        if targets.is_empty() {
            let first_line = source.index.line_span(source.text, 0);
            out.push(lsp_diagnostic(diagnostic, range(source.index, source.text, first_line), text, related));
        } else {
            for import in targets {
                out.push(lsp_diagnostic(diagnostic, range(source.index, source.text, import.span), text.clone(), related.clone()));
            }
        }
    }
    out
}

fn lsp_diagnostic(diagnostic: &Diagnostic, range: Range, message: String, related: Option<Vec<DiagnosticRelatedInformation>>) -> lsp_types::Diagnostic {
    lsp_types::Diagnostic {
        range,
        severity: Some(severity(diagnostic.severity)),
        code: None::<NumberOrString>,
        source: Some("rootscript".into()),
        message,
        related_information: related,
        ..Default::default()
    }
}

/// The import lines an IDL diagnostic is shown on: the imports of a program
/// id it mentions, else the imports resolved from that file, else the
/// imports that found no IDL (the broken file may be the one they need),
/// else the first import. Empty when the document imports nothing.
pub fn idl_targets<'a>(diagnostic: &Diagnostic, imports: &'a [ImportInfo]) -> Vec<&'a ImportInfo> {
    // Real program ids are 32 to 44 base58 characters; a shorter (invalid)
    // id could match any message by accident.
    let mentions = |import: &&ImportInfo| {
        import.program_id.len() >= 32 && (diagnostic.message.contains(&import.program_id) || diagnostic.notes.iter().any(|note| note.contains(&import.program_id)))
    };
    let from_file = |import: &&ImportInfo| match (&import.program, &diagnostic.path) {
        (Some(program), Some(path)) => program.source == *path,
        _ => false,
    };
    let unresolved = |import: &&ImportInfo| import.program.is_none();
    for rule in [&mentions as &dyn Fn(&&ImportInfo) -> bool, &from_file, &unresolved] {
        let matched: Vec<&ImportInfo> = imports.iter().filter(rule).collect();
        if !matched.is_empty() {
            return matched;
        }
    }
    imports.first().into_iter().collect()
}

/// `path` relative to `base` when it is inside it, else as given.
pub fn display_path(path: &Path, base: Option<&Path>) -> String {
    if let Some(base) = base {
        if let Ok(relative) = path.strip_prefix(base) {
            return relative.display().to_string();
        }
        // IDL paths are canonical (see `find_idls_dir`); the document's may not be.
        if let Ok(canonical) = std::fs::canonicalize(base) {
            if let Ok(relative) = path.strip_prefix(&canonical) {
                return relative.display().to_string();
            }
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn converts_offsets_to_utf16_positions_and_back() {
        let text = "ab\r\ncé🚀d\nlast";
        let index = LineIndex::new(text);
        let d = text.find('d').unwrap();
        assert_eq!(position(&index, text, d), Position::new(1, 4));
        assert_eq!(offset(&index, text, Position::new(1, 4)), d);
        // Inside the rocket's surrogate pair: never a broken char boundary.
        let rocket = text.find('🚀').unwrap();
        assert_eq!(position(&index, text, rocket + 2), Position::new(1, 2));
        assert!(text.is_char_boundary(offset(&index, text, Position::new(1, 3))));
        // Out of range clamps.
        assert_eq!(offset(&index, text, Position::new(1, 99)), d + 1);
        assert_eq!(offset(&index, text, Position::new(42, 0)), text.len());
        assert_eq!(position(&index, text, 999), Position::new(2, 4));
        assert_eq!(range(&index, text, Span::new(rocket, d + 1)), Range::new(Position::new(1, 2), Position::new(1, 5)));
    }

    #[test]
    fn maps_file_uris_to_paths_and_back() {
        let uri = Uri::from_str("file:///Users/me/My%20Project/main.rootscript").unwrap();
        let path = uri_to_path(&uri).unwrap();
        if cfg!(windows) {
            return;
        }
        assert_eq!(path, PathBuf::from("/Users/me/My Project/main.rootscript"));
        assert_eq!(path_to_uri(&path).unwrap().as_str(), "file:///Users/me/My%20Project/main.rootscript");
        assert_eq!(uri_to_path(&Uri::from_str("file://localhost/tmp/x%C3%A9.rootscript").unwrap()), Some(PathBuf::from("/tmp/xé.rootscript")));
        assert_eq!(uri_to_path(&Uri::from_str("untitled:Untitled-1").unwrap()), None);
        assert_eq!(uri_to_path(&Uri::from_str("file://server/share/x").unwrap()), None);
        assert_eq!(path_to_uri(Path::new("relative/path")), None);
        let odd = Path::new("/tmp/a b#c%d/é.json");
        assert_eq!(uri_to_path(&path_to_uri(odd).unwrap()).unwrap(), odd);
    }

    fn import(alias: &str, id: &str, line: usize, start: usize, program: Option<Arc<rootscript::idl::Program>>) -> ImportInfo {
        let span = Span::new(start, start + 10);
        ImportInfo { alias: alias.into(), alias_span: span, program_id: id.into(), program_id_span: span, span, line, program }
    }

    #[test]
    fn accepts_the_uris_zed_sends() {
        // `url::Url::from_file_path` leaves these characters unescaped.
        let raw = "file:///Users/me/Projects [old]/a|b^c/café/main.rootscript";
        assert!(Uri::from_str(raw).is_err());
        let escaped = escape_uri(raw);
        assert_eq!(escaped, "file:///Users/me/Projects%20%5Bold%5D/a%7Cb%5Ec/caf%C3%A9/main.rootscript");
        assert_eq!(escape_uri("file:///a%20b%zz"), "file:///a%20b%25zz");
        if !cfg!(windows) {
            assert_eq!(uri_to_path(&Uri::from_str(&escaped).unwrap()).unwrap(), Path::new("/Users/me/Projects [old]/a|b^c/café/main.rootscript"));
        }

        let mut message = serde_json::json!({ "textDocument": { "uri": raw, "text": "uri" }, "changes": [{ "uri": "file:///fine.json" }] });
        let mut originals = HashMap::new();
        normalize_uris(&mut message, &mut originals);
        assert_eq!(message["textDocument"]["uri"], escaped.as_str());
        assert_eq!(message["textDocument"]["text"], "uri");
        assert_eq!(message["changes"][0]["uri"], "file:///fine.json");
        assert_eq!(originals.len(), 1);
        let mut outgoing = serde_json::json!({ "uri": escaped, "diagnostics": [{ "relatedInformation": [{ "location": { "uri": escaped } }] }] });
        restore_uris(&mut outgoing, &originals);
        assert_eq!(outgoing["uri"], raw);
        assert_eq!(outgoing["diagnostics"][0]["relatedInformation"][0]["location"]["uri"], raw);
    }

    fn aliases(targets: Vec<&ImportInfo>) -> Vec<String> {
        targets.iter().map(|import| import.alias.clone()).collect()
    }

    #[test]
    fn places_idl_diagnostics_on_the_import_they_concern() {
        const MEMO: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";
        const TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
        let (registry, _) = rootscript::IdlRegistry::from_sources([(PathBuf::from("/p/idls/memo.json"), crate::test_support::MEMO_IDL.to_string())]);
        let memo = registry.get(MEMO).cloned();
        let imports = [import("memo", MEMO, 1, 10, memo), import("token", TOKEN, 2, 30, None), import("other", "x", 3, 50, None)];
        let duplicate = Diagnostic::file(Severity::Error, "/p/idls/b.json", format!("duplicate program id `{TOKEN}`: both `a.json` and `b.json` describe it"));
        assert_eq!(aliases(idl_targets(&duplicate, &imports)), ["token"]);
        let warning = Diagnostic::file(Severity::Warning, "/p/idls/memo.json", "something odd");
        assert_eq!(aliases(idl_targets(&warning, &imports)), ["memo"]);
        // The message contains `x`, the (invalid) id of `other`, which must
        // not count as a mention.
        let broken = Diagnostic::file(Severity::Error, "/p/idls/x.json", "invalid IDL `x.json`: not valid JSON");
        assert_eq!(aliases(idl_targets(&broken, &imports)), ["token", "other"]);
        assert_eq!(aliases(idl_targets(&broken, &imports[..1])), ["memo"]);
        assert!(idl_targets(&broken, &[]).is_empty());
    }

    #[test]
    fn converts_diagnostics_with_notes_and_idl_paths() {
        let text = "program hello\nimport memo from \"Memo\"\nmemo.addMemoo(\"é\")\n";
        let index = LineIndex::new(text);
        let start = text.find("addMemoo").unwrap();
        let analysis = [Diagnostic::error("program `memo` has no instruction `addMemoo`", Span::new(start, start + 8)).with_note("help: did you mean `addMemo`?")];
        let import_start = text.find("import").unwrap();
        let imports = [import("memo", "Memo", 1, import_start, None)];
        let idl = [Diagnostic::file(Severity::Warning, "/proj/idls/package.json", "ignoring `package.json`: not an IDL")];
        let source = DiagnosticSource { text, index: &index, imports: &imports, dir: Some(Path::new("/proj")) };
        let out = diagnostics(&source, &analysis, &idl);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].range, Range::new(Position::new(2, 5), Position::new(2, 13)));
        assert_eq!(out[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(out[0].message, "program `memo` has no instruction `addMemoo`\nhelp: did you mean `addMemo`?");
        assert_eq!(out[1].range.start, Position::new(1, 0));
        assert_eq!(out[1].severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(out[1].message, format!("{}: ignoring `package.json`: not an IDL", Path::new("idls/package.json").display()));

        // No imports: line 0.
        let source = DiagnosticSource { text, index: &index, imports: &[], dir: None };
        let out = diagnostics(&source, &[], &idl);
        assert_eq!(out[0].range, Range::new(Position::new(0, 0), Position::new(0, 13)));
        assert!(out[0].message.starts_with("/proj/idls/package.json: ") || cfg!(windows));
    }
}
