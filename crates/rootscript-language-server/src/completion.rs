//! Completion and signature help.

use std::collections::HashSet;

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionTextEdit, Documentation, InsertTextFormat, ParameterInformation, ParameterLabel,
    SignatureHelp, SignatureInformation, TextEdit,
};
use rootscript::idl::{canonical_name, Instruction, Program, StructField, Type};
use rootscript::rootbit::KEYWORDS;
use rootscript::Span;

use crate::context::{cursor_context, enclosing_call, ArgPosition, CallContext, CursorContext};
use crate::document::Document;
use crate::hover::{account_summary, instruction_details, markdown, remaining_summary};

/// The characters that trigger completion. Each one only produces items in
/// the contexts listed in `triggered_here`; anywhere else it yields an
/// empty list, so typing it does not pop up unrelated suggestions.
pub const TRIGGER_CHARACTERS: [&str; 5] = [".", "\"", "{", ",", " "];

fn triggered_here(trigger: &str, context: &CursorContext) -> bool {
    match context {
        CursorContext::Instruction { .. } => trigger == ".",
        CursorContext::ProgramId { quoted: true, .. } => trigger == "\"",
        CursorContext::ProgramId { quoted: false, .. } => trigger == " ",
        CursorContext::Call(CallContext { position: ArgPosition::ObjectKey { .. }, .. }) => matches!(trigger, "{" | "," | " "),
        CursorContext::Call(CallContext { position: ArgPosition::ObjectValue { .. }, .. }) => matches!(trigger, "," | " "),
        _ => false,
    }
}

/// Completion items at `offset`. `trigger` is the character that triggered
/// the request, when one did. `snippets` says whether the client accepts
/// snippet syntax.
pub fn completion(doc: &Document, offset: usize, trigger: Option<&str>, snippets: bool) -> Vec<CompletionItem> {
    let analysis = &doc.analysis;
    let context = cursor_context(&doc.text, offset, |name| analysis.import(name).is_some());
    if trigger.is_some_and(|trigger| !triggered_here(trigger, &context)) {
        return Vec::new();
    }
    match context {
        CursorContext::Nothing => Vec::new(),
        CursorContext::Instruction { alias } => instruction_items(doc, &alias),
        CursorContext::ProgramId { quoted, start } => program_id_items(doc, offset, quoted, start),
        CursorContext::Call(call) => call_items(doc, &call, snippets),
        CursorContext::Statement => statement_items(doc, snippets),
    }
}

fn instruction_items(doc: &Document, alias: &str) -> Vec<CompletionItem> {
    let Some(program) = doc.analysis.import(alias).and_then(|import| import.program.as_ref()) else { return Vec::new() };
    program
        .instructions
        .iter()
        .map(|instruction| CompletionItem {
            label: instruction.name.clone(),
            kind: Some(CompletionItemKind::METHOD),
            detail: Some(instruction.signature()),
            documentation: Some(Documentation::MarkupContent(markdown(instruction_details(program, instruction)))),
            ..Default::default()
        })
        .collect()
}

fn program_id_items(doc: &Document, offset: usize, quoted: bool, start: usize) -> Vec<CompletionItem> {
    let text = &doc.text;
    // Replace the whole id being written, including any part after the cursor.
    let end = offset + text[offset..].find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(text.len() - offset);
    let needs_close = quoted && !text[end..].starts_with('"');
    let range = doc.range(Span::new(start, end));
    let imported: HashSet<&str> = doc.analysis.imports.iter().map(|import| import.program_id.as_str()).collect();
    doc.registry()
        .programs()
        .iter()
        .map(|program| {
            let address = &program.address;
            let new_text = match (quoted, needs_close) {
                (true, false) => address.clone(),
                (true, true) => format!("{address}\""),
                (false, _) => format!("\"{address}\""),
            };
            let mut about = format!("**{}**", program.name);
            if let Some(version) = &program.version {
                about.push_str(&format!(" {version}"));
            }
            about.push_str(&format!("\n\n{} IDL `{}`", program.format, crate::convert::display_path(&program.source, doc.dir())));
            CompletionItem {
                label: address.clone(),
                label_details: Some(CompletionItemLabelDetails { detail: None, description: Some(program.name.clone()) }),
                kind: Some(CompletionItemKind::MODULE),
                detail: Some(program.name.clone()),
                documentation: Some(Documentation::MarkupContent(markdown(about))),
                // Programs not imported yet first; typing the name finds the id too.
                sort_text: Some(format!("{}{}", u8::from(imported.contains(address.as_str())), program.name)),
                filter_text: Some(if quoted { format!("{address} {}", program.name) } else { format!("\"{address}\" {}", program.name) }),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
                ..Default::default()
            }
        })
        .collect()
}

/// The program and instruction a call names, when both are known.
fn resolve<'d>(doc: &'d Document, call: &CallContext) -> Option<(&'d Program, &'d Instruction)> {
    let program = doc.analysis.import(&call.alias)?.program.as_deref()?;
    Some((program, program.instruction(&call.instruction)?))
}

fn call_items(doc: &Document, call: &CallContext, snippets: bool) -> Vec<CompletionItem> {
    let resolved = resolve(doc, call);
    let accounts_object = resolved.is_some_and(|(program, instruction)| program.object_is_accounts(instruction, call.argument));
    match (&call.position, resolved) {
        (ArgPosition::ObjectKey { given }, Some((program, instruction))) => {
            if accounts_object {
                account_key_items(doc, program, instruction, given, snippets)
            } else {
                struct_field_items(program, instruction, call.argument, given)
            }
        }
        (ArgPosition::ObjectValue { key }, Some((_, instruction))) if accounts_object => account_value_items(doc, instruction, key.as_deref()),
        (ArgPosition::Argument | ArgPosition::ObjectValue { .. }, _) => value_items(doc),
        _ => Vec::new(),
    }
}

/// The fields of a struct type, looking through names and wrappers.
fn struct_fields<'p>(ty: &'p Type, program: &'p Program, depth: usize) -> Option<&'p [StructField]> {
    if depth > 32 {
        return None;
    }
    match ty {
        Type::Struct(fields) => Some(fields),
        Type::Defined(name) => struct_fields(program.types.get(name)?, program, depth + 1),
        Type::Option { item, .. } | Type::RemainderOption(item) | Type::ZeroableOption(item) => struct_fields(item, program, depth + 1),
        Type::FixedSize { inner, .. } | Type::SizePrefix { inner, .. } | Type::Wrapped { inner, .. } => struct_fields(inner, program, depth + 1),
        _ => None,
    }
}

fn account_key_items(doc: &Document, program: &Program, instruction: &Instruction, given: &[String], snippets: bool) -> Vec<CompletionItem> {
    let given: HashSet<String> = given.iter().map(|key| canonical_name(key)).collect();
    let symbols = &doc.analysis.symbols;
    // `{ source }` is short for `{ source: source }`, which works when
    // something of that name is declared.
    let declared = |name: &str| symbols.account(name).is_some() || symbols.callee(name).is_some() || doc.analysis.import(name).is_some();
    let field = |name: &str, list: bool| match (declared(name), list, snippets) {
        (true, _, _) => (name.to_string(), InsertTextFormat::PLAIN_TEXT),
        (false, true, true) => (format!("{name}: [$0]"), InsertTextFormat::SNIPPET),
        (false, false, true) => (format!("{name}: $0"), InsertTextFormat::SNIPPET),
        (false, _, false) => (format!("{name}: "), InsertTextFormat::PLAIN_TEXT),
    };

    let mut items = Vec::new();
    for (index, account) in instruction.accounts.iter().enumerate() {
        if given.contains(&canonical_name(&account.name)) {
            continue;
        }
        let (insert, format) = field(&account.name, false);
        items.push(CompletionItem {
            label: account.name.clone(),
            kind: Some(CompletionItemKind::FIELD),
            detail: Some(account_summary(account, program)),
            documentation: (!account.docs.is_empty()).then(|| Documentation::String(account.docs.join("\n"))),
            // Required accounts first, then in the IDL's order.
            sort_text: Some(format!("{}{index:04}", u8::from(!account.is_required()))),
            insert_text: Some(insert),
            insert_text_format: Some(format),
            ..Default::default()
        });
    }
    for (index, group) in instruction.remaining_accounts.iter().enumerate() {
        if given.contains(&canonical_name(&group.name)) {
            continue;
        }
        let (insert, format) = field(&group.name, true);
        items.push(CompletionItem {
            label: group.name.clone(),
            kind: Some(CompletionItemKind::FIELD),
            detail: Some(remaining_summary(group)),
            documentation: (!group.docs.is_empty()).then(|| Documentation::String(group.docs.join("\n"))),
            sort_text: Some(format!("{}{:04}", u8::from(group.optional), instruction.accounts.len() + index)),
            insert_text: Some(insert),
            insert_text_format: Some(format),
            ..Default::default()
        });
    }
    items
}

/// Declared accounts for the value of an account key, those that meet the
/// account's requirements (writable, signer) first; then programs, which
/// can be passed as read-only accounts.
fn account_value_items(doc: &Document, instruction: &Instruction, key: Option<&str>) -> Vec<CompletionItem> {
    use rootscript::idl::SignerKind;
    let (writable, signer) = key
        .and_then(|key| {
            let account = instruction.account(key).map(|account| (account.writable, account.signer));
            account.or_else(|| instruction.remaining(key).map(|group| (group.writable, group.signer)))
        })
        .unwrap_or((false, SignerKind::No));
    let wanted = key.map(canonical_name);
    let symbols = &doc.analysis.symbols;
    let mut items: Vec<CompletionItem> = symbols
        .accounts
        .iter()
        .enumerate()
        .map(|(index, account)| {
            let fits = (!writable || account.is_writable()) && (signer != SignerKind::Yes || account.can_sign());
            let mut detail = String::from("account");
            for flag in &account.flags {
                detail.push(' ');
                detail.push_str(flag);
            }
            if account.pda {
                detail.push_str(" (pda)");
            }
            CompletionItem {
                label: account.name.clone(),
                kind: Some(CompletionItemKind::VARIABLE),
                detail: Some(detail),
                sort_text: Some(format!("{}{index:04}", u8::from(!fits))),
                preselect: wanted.as_deref().is_some_and(|wanted| canonical_name(&account.name) == wanted).then_some(true),
                ..Default::default()
            }
        })
        .collect();
    if !writable && signer != SignerKind::Yes {
        let programs = symbols.callees.iter().map(|callee| callee.name.as_str()).chain(doc.analysis.imports.iter().map(|import| import.alias.as_str()));
        items.extend(programs.map(|name| CompletionItem {
            label: name.to_string(),
            kind: Some(CompletionItemKind::MODULE),
            detail: Some("program".into()),
            sort_text: Some(format!("2{name}")),
            ..Default::default()
        }));
    }
    items
}

fn struct_field_items(program: &Program, instruction: &Instruction, argument: usize, given: &[String]) -> Vec<CompletionItem> {
    let Some(fields) = instruction.params().nth(argument).and_then(|param| struct_fields(&param.ty, program, 0)) else { return Vec::new() };
    fields
        .iter()
        .filter(|field| !given.iter().any(|key| key == &field.name))
        .map(|field| CompletionItem {
            label: field.name.clone(),
            kind: Some(CompletionItemKind::FIELD),
            detail: Some(field.ty.to_string()),
            insert_text: Some(format!("{}: ", field.name)),
            ..Default::default()
        })
        .collect()
}

/// Names a RootBit expression can use.
fn value_items(doc: &Document) -> Vec<CompletionItem> {
    let symbols = &doc.analysis.symbols;
    let mut items = Vec::new();
    let mut add = |label: &str, kind: CompletionItemKind, detail: String| {
        items.push(CompletionItem { label: label.to_string(), kind: Some(kind), detail: Some(detail), ..Default::default() });
    };
    for input in &symbols.inputs {
        add(&input.name, CompletionItemKind::VARIABLE, format!("input: {}", input.ty));
    }
    for local in &symbols.locals {
        add(&local.name, CompletionItemKind::VARIABLE, if local.mutable { "var".into() } else { "let".into() });
    }
    for account in &symbols.accounts {
        add(&account.name, CompletionItemKind::VARIABLE, "account".into());
    }
    for literal in ["true", "false", "null"] {
        add(literal, CompletionItemKind::KEYWORD, "literal".into());
    }
    add("raw", CompletionItemKind::KEYWORD, "raw(u8(…), u64(…), pubkey(…)): data passed as written".into());
    items
}

/// At the start of a statement or in a RootBit expression: `import`,
/// RootBit's keywords, the import aliases and the declared names.
fn statement_items(doc: &Document, snippets: bool) -> Vec<CompletionItem> {
    let mut items = vec![CompletionItem {
        label: "import".into(),
        kind: Some(CompletionItemKind::KEYWORD),
        detail: Some("import <name> from \"<program id>\"".into()),
        insert_text: snippets.then(|| "import ${1:name} from \"$0\"".to_string()),
        insert_text_format: snippets.then_some(InsertTextFormat::SNIPPET),
        ..Default::default()
    }];
    items.extend(KEYWORDS.iter().map(|keyword| CompletionItem { label: keyword.to_string(), kind: Some(CompletionItemKind::KEYWORD), ..Default::default() }));
    for import in &doc.analysis.imports {
        let detail = match &import.program {
            Some(program) => format!("program {}", program.name),
            None => format!("program {}", import.program_id),
        };
        items.push(CompletionItem { label: import.alias.clone(), kind: Some(CompletionItemKind::MODULE), detail: Some(detail), ..Default::default() });
    }
    let symbols = &doc.analysis.symbols;
    let names = symbols.accounts.iter().map(|account| (&account.name, "account")).chain(symbols.callees.iter().map(|callee| (&callee.name, "callee")));
    let names = names.chain(symbols.inputs.iter().map(|input| (&input.name, "input"))).chain(symbols.locals.iter().map(|local| (&local.name, "local")));
    let mut seen: HashSet<String> = items.iter().map(|item| item.label.clone()).collect();
    for (name, what) in names {
        if seen.insert(name.clone()) {
            items.push(CompletionItem { label: name.clone(), kind: Some(CompletionItemKind::VARIABLE), detail: Some(what.into()), ..Default::default() });
        }
    }
    items
}

/// Signature help inside a call's parentheses: the instruction's signature
/// with one parameter per data argument and one for the accounts object.
pub fn signature_help(doc: &Document, offset: usize) -> Option<SignatureHelp> {
    let call = enclosing_call(&doc.text, offset)?;
    let (program, instruction) = resolve(doc, &call)?;
    let label = instruction.signature();

    let mut parts: Vec<(String, Option<Documentation>)> = instruction
        .params()
        .map(|param| {
            let text = format!("{}{}: {}", param.name, if param.default.is_some() { "?" } else { "" }, param.ty);
            (text, (!param.docs.is_empty()).then(|| Documentation::String(param.docs.join("\n"))))
        })
        .collect();
    let data_params = parts.len();
    let takes_accounts = !instruction.accounts.is_empty() || !instruction.remaining_accounts.is_empty();
    if takes_accounts {
        let optional = |required: bool| if required { "" } else { "?" };
        let mut names: Vec<String> = instruction.accounts.iter().map(|account| format!("{}{}", account.name, optional(account.is_required()))).collect();
        names.extend(instruction.remaining_accounts.iter().map(|group| format!("{}?: []", group.name)));
        let mut about = String::new();
        for account in &instruction.accounts {
            about.push_str(&format!("- `{}`: {}\n", account.name, account_summary(account, program)));
        }
        for group in &instruction.remaining_accounts {
            about.push_str(&format!("- `{}`: {}\n", group.name, remaining_summary(group)));
        }
        parts.push((format!("{{ {} }}", names.join(", ")), Some(Documentation::MarkupContent(markdown(about.trim_end().to_string())))));
    }

    // Point each parameter at its text in the label, in order.
    let utf16 = |text: &str| text.chars().map(char::len_utf16).sum::<usize>() as u32;
    let mut from = label.find('(').map_or(0, |open| open + 1);
    let parameters: Vec<ParameterInformation> = parts
        .into_iter()
        .map(|(text, documentation)| {
            let label = match label[from..].find(&text) {
                Some(at) => {
                    let start = from + at;
                    from = start + text.len();
                    ParameterLabel::LabelOffsets([utf16(&label[..start]), utf16(&label[..from])])
                }
                None => ParameterLabel::Simple(text),
            };
            ParameterInformation { label, documentation }
        })
        .collect();

    let in_object = matches!(call.position, ArgPosition::ObjectKey { .. } | ArgPosition::ObjectValue { .. });
    let mut active = call.argument;
    if takes_accounts && (active >= data_params || (in_object && program.object_is_accounts(instruction, call.argument))) {
        active = data_params;
    }
    let active = (!parameters.is_empty()).then(|| active.min(parameters.len() - 1) as u32);
    let documentation = (!instruction.docs.is_empty()).then(|| Documentation::String(instruction.docs.join("\n")));
    Some(SignatureHelp {
        signatures: vec![SignatureInformation { label, documentation, parameters: Some(parameters), active_parameter: active }],
        active_signature: Some(0),
        active_parameter: active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idls::IdlCache;
    use crate::test_support::{temp_dir, MEMO_ID, MEMO_IDL, VAULT_ID, VAULT_IDL};

    /// A document in a project whose `idls` folder holds the memo and
    /// vault IDLs, with the `|` cursor marker removed.
    fn document(marked: &str) -> (Document, usize) {
        let root = temp_dir("completion");
        std::fs::create_dir(root.join("idls")).unwrap();
        std::fs::write(root.join("idls/memo.json"), MEMO_IDL).unwrap();
        std::fs::write(root.join("idls/vault.json"), VAULT_IDL).unwrap();
        let uri = crate::convert::path_to_uri(&root.join("main.rootscript")).unwrap();
        let cursor = marked.find('|').unwrap();
        let doc = Document::new(uri, 1, marked.replacen('|', "", 1), &mut IdlCache::default());
        std::fs::remove_dir_all(&root).unwrap();
        (doc, cursor)
    }

    fn header() -> String {
        format!("program p\nimport memo from \"{MEMO_ID}\"\nimport vault from \"{VAULT_ID}\"\naccount payer signer mut\naccount box mut\naccount owner signer\n")
    }

    fn labels(items: &[CompletionItem]) -> Vec<&str> {
        let mut items: Vec<&CompletionItem> = items.iter().collect();
        items.sort_by(|a, b| a.sort_text.as_deref().unwrap_or(&a.label).cmp(b.sort_text.as_deref().unwrap_or(&b.label)));
        items.iter().map(|item| item.label.as_str()).collect()
    }

    fn complete(marked: &str, trigger: Option<&str>) -> Vec<CompletionItem> {
        let (doc, cursor) = document(marked);
        completion(&doc, cursor, trigger, true)
    }

    #[test]
    fn instructions_after_an_alias() {
        let items = complete(&format!("{}memo.|", header()), Some("."));
        assert_eq!(labels(&items), ["addMemo"]);
        assert_eq!(items[0].detail.as_deref(), Some("addMemo(memo: string, { signers?: [] })"));
        let items = complete(&format!("{}vault.con|\naccept", header()), None);
        assert_eq!(labels(&items), ["configure", "ping", "transfer"]);
        // A dot after anything else offers nothing.
        assert!(complete(&format!("{}payer.|", header()), Some(".")).is_empty());
    }

    #[test]
    fn program_ids_in_an_import() {
        let items = complete("import m from \"|\"", Some("\""));
        assert_eq!(items.len(), 2);
        let memo = items.iter().find(|item| item.label == MEMO_ID).unwrap();
        assert_eq!(memo.detail.as_deref(), Some("memo"));
        let Some(CompletionTextEdit::Edit(edit)) = &memo.text_edit else { panic!() };
        assert_eq!(edit.new_text, MEMO_ID);
        assert_eq!((edit.range.start.character, edit.range.end.character), (15, 15));

        // Unterminated: the edit closes the string. Unquoted: it adds quotes.
        let items = complete("import m from \"Mem|", None);
        let Some(CompletionTextEdit::Edit(edit)) = &items.iter().find(|item| item.label == MEMO_ID).unwrap().text_edit else { panic!() };
        assert_eq!((edit.new_text.as_str(), edit.range.start.character, edit.range.end.character), (format!("{MEMO_ID}\"").as_str(), 15, 18));
        let items = complete("import m from |", Some(" "));
        let Some(CompletionTextEdit::Edit(edit)) = &items.iter().find(|item| item.label == MEMO_ID).unwrap().text_edit else { panic!() };
        assert_eq!(edit.new_text, format!("\"{MEMO_ID}\""));
    }

    #[test]
    fn account_keys_not_yet_given() {
        let items = complete(&format!("{}vault.transfer(1, {{ source: payer, |", header()), Some(" "));
        assert_eq!(labels(&items), ["destination", "authority", "note", "systemProgram", "extras"]);
        let authority = items.iter().find(|item| item.label == "authority").unwrap();
        assert_eq!(authority.detail.as_deref(), Some("read-only, signer"));
        assert_eq!(authority.insert_text.as_deref(), Some("authority: $0"));
        let extras = items.iter().find(|item| item.label == "extras").unwrap();
        assert_eq!(extras.insert_text.as_deref(), Some("extras: [$0]"));

        // Across lines, with keys after the cursor and in another casing.
        let source = format!("{}vault.transfer(\n  1,\n  {{\n    |\n    destination: box,\n    system_program: vault,\n  }}\n)\naccept", header());
        assert_eq!(labels(&complete(&source, None)), ["source", "authority", "note", "extras"]);
        // A declared account of the same name completes as shorthand.
        let items = complete(&format!("{}account source mut\nvault.transfer(1, {{|", header()), Some("{"));
        assert_eq!(items.iter().find(|item| item.label == "source").unwrap().insert_text.as_deref(), Some("source"));
        // The memo call: only its list of signers.
        assert_eq!(labels(&complete(&format!("{}memo.addMemo(\"hi\", {{ |", header()), None)), ["signers"]);
    }

    #[test]
    fn account_values_that_fit_first() {
        let items = complete(&format!("{}vault.transfer(1, {{ authority: |", header()), Some(" "));
        assert_eq!(labels(&items), ["payer", "owner", "box"]);
        let items = complete(&format!("{}vault.transfer(1, {{ note: |", header()), Some(" "));
        assert_eq!(labels(&items), ["payer", "box", "owner", "memo", "vault"]);
        let items = complete(&format!("{}memo.addMemo(\"hi\", {{ signers: [payer, |", header()), Some(","));
        assert_eq!(labels(&items), ["payer", "owner", "box"]);
    }

    #[test]
    fn struct_fields_for_an_object_argument() {
        let items = complete(&format!("{}vault.configure({{ limit: 5, |", header()), None);
        assert_eq!(labels(&items), ["open"]);
        // The object after the struct argument is the accounts object.
        let items = complete(&format!("{}vault.configure({{ limit: 5, open: true }}, {{ |", header()), None);
        assert_eq!(labels(&items), ["admin"]);
    }

    #[test]
    fn statements_and_quiet_triggers() {
        let items = complete(&format!("{}acc|", header()), None);
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        for expected in ["import", "account", "accept", "invoke", "memo", "vault", "payer"] {
            assert!(labels.contains(&expected), "{expected} missing from {labels:?}");
        }
        assert_eq!(labels.iter().filter(|label| **label == "payer").count(), 1);
        // Trigger characters outside their contexts produce nothing.
        assert!(complete(&format!("{}let x = 1|", header()), Some(" ")).is_empty());
        assert!(complete(&format!("{}memo.addMemo(\"a\", |", header()), Some(",")).is_empty());
        assert!(complete(&format!("{}let s = \"|", header()), Some("\"")).is_empty());
        assert!(complete(&format!("{}# memo.|", header()), Some(".")).is_empty());
        assert!(complete(&format!("{}x = {{|", header()), Some("{")).is_empty());
    }

    fn help(marked: &str) -> Option<(String, Vec<String>, Option<u32>)> {
        let (doc, cursor) = document(marked);
        let help = signature_help(&doc, cursor)?;
        let signature = &help.signatures[0];
        let parameters = signature
            .parameters
            .iter()
            .flatten()
            .map(|parameter| match &parameter.label {
                ParameterLabel::LabelOffsets([start, end]) => signature.label.chars().skip(*start as usize).take((*end - *start) as usize).collect(),
                ParameterLabel::Simple(text) => format!("simple:{text}"),
            })
            .collect();
        Some((signature.label.clone(), parameters, help.active_parameter))
    }

    #[test]
    fn signature_help_tracks_the_active_parameter() {
        let transfer = "transfer(amount: u64, { source, destination, authority, note?, systemProgram?, extras?: [] })".to_string();
        let params = vec!["amount: u64".to_string(), "{ source, destination, authority, note?, systemProgram?, extras?: [] }".to_string()];
        assert_eq!(help(&format!("{}vault.transfer(|", header())), Some((transfer.clone(), params.clone(), Some(0))));
        assert_eq!(help(&format!("{}vault.transfer(f(1, 2), |", header())), Some((transfer.clone(), params.clone(), Some(1))));
        assert_eq!(help(&format!("{}vault.transfer(1, {{ source: a, |", header())).unwrap().2, Some(1));
        // An accounts object written in the first slot is still the accounts.
        assert_eq!(help(&format!("{}vault.transfer({{ |", header())).unwrap().2, Some(1));
        // Too many arguments: the last parameter stays active.
        assert_eq!(help(&format!("{}vault.transfer(1, {{}}, 3, |", header())).unwrap().2, Some(1));
        let memo = help(&format!("{}memo.addMemo(\"a, b\", |", header())).unwrap();
        assert_eq!(memo, ("addMemo(memo: string, { signers?: [] })".to_string(), vec!["memo: string".to_string(), "{ signers?: [] }".to_string()], Some(1)));
        // In a string argument, over several lines.
        assert_eq!(help(&format!("{}memo.addMemo(\n  \"hel|", header())).unwrap().2, Some(0));
        assert_eq!(help(&format!("{}vault.ping(|", header())), Some(("ping()".to_string(), vec![], None)));
        assert_eq!(help(&format!("{}nope.ping(|", header())), None);
        assert_eq!(help(&format!("{}vault.transfer(1)|", header())), None);
    }
}
