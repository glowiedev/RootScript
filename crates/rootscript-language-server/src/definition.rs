//! Go to definition: from an alias to its import, and from a program id or
//! instruction to the IDL that describes it.

use std::path::Path;

use lsp_types::Location;
use rootscript::{LineIndex, Span};

use crate::context::{target_at, Target};
use crate::convert;
use crate::document::Document;

pub fn definition(doc: &Document, offset: usize) -> Option<Location> {
    match target_at(&doc.text, &doc.analysis, offset)? {
        // An alias anywhere but its own import goes to that import.
        Target::Alias { import, span } if span != import.alias_span => Some(Location::new(doc.uri.clone(), doc.range(import.alias_span))),
        Target::Alias { import, .. } | Target::ProgramId { import } => {
            let program = import.program.as_ref()?;
            idl_location(&program.source, |json| find_string(json, &program.address))
        }
        Target::Instruction { program, index, .. } => {
            let name = &program.instructions[index].name;
            idl_location(&program.source, |json| instruction_name(json, name))
        }
    }
}

/// A location in an IDL file: what `locate` finds in its text, or the top
/// of the file when it finds nothing or the file cannot be read.
fn idl_location(path: &Path, locate: impl FnOnce(&str) -> Option<Span>) -> Option<Location> {
    let uri = convert::path_to_uri(path)?;
    let range = std::fs::read_to_string(path)
        .ok()
        .and_then(|json| {
            let span = locate(&json)?;
            Some(convert::range(&LineIndex::new(&json), &json, span))
        })
        .unwrap_or_default();
    Some(Location::new(uri, range))
}

/// The contents of the first JSON string equal to `value`.
fn find_string(json: &str, value: &str) -> Option<Span> {
    let at = json.find(&format!("\"{value}\""))?;
    Some(Span::new(at + 1, at + 1 + value.len()))
}

/// The value of `"name": "<name>"` in an object that is an element of an
/// `"instructions"` array (Codama's `program.instructions[i].name`, and
/// Anchor's `instructions[i].name`). Names of arguments and accounts, which
/// sit deeper, are not matched.
pub fn instruction_name(json: &str, name: &str) -> Option<Span> {
    enum Frame {
        /// `key` is the key read last; `expect_key` is true after `{` or `,`.
        Object { key: Option<String>, expect_key: bool },
        /// `key` is the key the array is the value of.
        Array { key: Option<String> },
    }
    let bytes = json.as_bytes();
    let mut stack: Vec<Frame> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let start = i + 1;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                let end = i.min(bytes.len());
                let content = json.get(start..end).unwrap_or("");
                let in_instructions = stack.len() >= 2 && matches!(&stack[stack.len() - 2], Frame::Array { key: Some(key) } if key == "instructions");
                if let Some(Frame::Object { key, expect_key }) = stack.last_mut() {
                    if *expect_key {
                        *key = Some(content.to_string());
                        *expect_key = false;
                    } else if key.as_deref() == Some("name") && content == name && in_instructions {
                        return Some(Span::new(start, end));
                    }
                }
            }
            b'{' => stack.push(Frame::Object { key: None, expect_key: true }),
            b'[' => {
                let key = match stack.last() {
                    Some(Frame::Object { key, .. }) => key.clone(),
                    _ => None,
                };
                stack.push(Frame::Array { key });
            }
            b'}' | b']' => {
                stack.pop();
            }
            b',' => {
                if let Some(Frame::Object { expect_key, .. }) = stack.last_mut() {
                    *expect_key = true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idls::IdlCache;
    use crate::test_support::{temp_dir, MEMO_ID, MEMO_IDL, VAULT_IDL};

    #[test]
    fn finds_instruction_names_not_argument_names() {
        let json = r#"{"program":{"name":"memo","instructions":[{"arguments":[{"name":"addMemo"}],"accounts":[],"name":"addMemo"}]},
            "name":"addMemo","other":["addMemo"]}"#;
        let span = instruction_name(json, "addMemo").unwrap();
        assert_eq!(&json[span.start..span.end], "addMemo");
        assert_eq!(&json[span.start - 8..span.start], "\"name\":\"");
        assert!(json[..span.start].contains("\"accounts\":[]"), "matched the argument instead");
        assert_eq!(instruction_name(json, "missing"), None);

        // Codama: the instruction's name comes after its arguments.
        let span = instruction_name(MEMO_IDL, "addMemo").unwrap();
        let line = MEMO_IDL[..span.start].lines().count();
        assert_eq!(MEMO_IDL.lines().nth(line - 1).unwrap().trim(), "\"name\": \"addMemo\",");
        assert!(instruction_name(VAULT_IDL, "ping").is_some());
        // Escaped quotes do not end strings early.
        assert!(instruction_name(r#"{"instructions":[{"docs":"say \"hi\", \"name\": \"x\"","name":"x"}]}"#, "x").is_some_and(|span| span.start > 40));
    }

    #[test]
    fn goes_to_the_import_and_to_the_idl() {
        let root = temp_dir("definition");
        std::fs::create_dir(root.join("idls")).unwrap();
        std::fs::write(root.join("idls/memo.json"), MEMO_IDL).unwrap();
        let path = root.join("main.rootscript");
        let uri = convert::path_to_uri(&path).unwrap();
        let text = format!("import memo from \"{MEMO_ID}\"\nmemo.addMemo(\"hi\")\ninvoke(memo, [], [])\n");
        let mut cache = IdlCache::default();
        let doc = Document::new(uri.clone(), 1, text.clone(), &mut cache);

        // Alias in a call or in RootBit: the alias in the import line.
        for at in [text.find("memo.add").unwrap() + 1, text.find("invoke(memo").unwrap() + 8] {
            let location = definition(&doc, at).unwrap();
            assert_eq!(location.uri, uri);
            assert_eq!(location.range, lsp_types::Range::new(lsp_types::Position::new(0, 7), lsp_types::Position::new(0, 11)));
        }

        // Instruction: its name in the IDL.
        let location = definition(&doc, text.find("addMemo").unwrap() + 2).unwrap();
        assert!(location.uri.as_str().ends_with("/idls/memo.json"), "{}", location.uri.as_str());
        let line = MEMO_IDL.lines().nth(location.range.start.line as usize).unwrap();
        assert_eq!(line.trim(), "\"name\": \"addMemo\",");

        // Program id: the address in the IDL.
        let location = definition(&doc, text.find("Memo").unwrap() + 3).unwrap();
        let line = MEMO_IDL.lines().nth(location.range.start.line as usize).unwrap();
        assert!(line.contains(&format!("\"publicKey\": \"{MEMO_ID}\"")), "{line}");

        assert!(definition(&doc, text.find("hi").unwrap()).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
