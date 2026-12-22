//! Hover text (Markdown) for imports, program ids and instructions.

use std::fmt::Write as _;
use std::path::Path;

use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind};
use rootscript::idl::{AccountSpec, Instruction, Program, RemainingAccounts, SignerKind};
use rootscript::ImportInfo;

use crate::context::{target_at, Target};
use crate::convert::display_path;
use crate::document::Document;

pub fn hover(doc: &Document, offset: usize) -> Option<Hover> {
    let (text, span) = match target_at(&doc.text, &doc.analysis, offset)? {
        Target::Alias { import, span } => (program_markdown(import, doc.registry().dir.as_deref(), doc.dir()), span),
        Target::ProgramId { import } => (program_markdown(import, doc.registry().dir.as_deref(), doc.dir()), import.program_id_span),
        Target::Instruction { import, program, index, span, call } => {
            let lowered = call.and_then(|call| call.lowered.as_deref());
            (instruction_markdown(&import.alias, program, &program.instructions[index], lowered), span)
        }
    };
    Some(Hover { contents: HoverContents::Markup(markdown(text)), range: Some(doc.range(span)) })
}

pub fn markdown(value: String) -> MarkupContent {
    MarkupContent { kind: MarkupKind::Markdown, value }
}

/// What an import binds: the program's name, address, version and IDL.
/// `idls_dir` is the directory searched for IDLs and `doc_dir` the
/// document's own, for showing the IDL path relative to it.
pub fn program_markdown(import: &ImportInfo, idls_dir: Option<&Path>, doc_dir: Option<&Path>) -> String {
    let mut out = String::new();
    let Some(program) = &import.program else {
        let _ = writeln!(out, "**`{}`**: program without an IDL\n", import.alias);
        let _ = writeln!(out, "- **Address:** `{}`\n", import.program_id);
        match idls_dir {
            Some(dir) => {
                let _ = write!(out, "No IDL in `{}` describes this program id, so calls through `{}` cannot be checked.", display_path(dir, doc_dir), import.alias);
            }
            None => out.push_str("No `idls` directory was found next to this file or above it."),
        }
        return out;
    };
    let _ = write!(out, "**{}**: program", program.name);
    if program.name != import.alias {
        let _ = write!(out, ", imported as `{}`", import.alias);
    }
    out.push_str("\n\n");
    let _ = writeln!(out, "- **Address:** `{}`", program.address);
    if let Some(version) = &program.version {
        let _ = writeln!(out, "- **Version:** {version}");
    }
    let _ = writeln!(out, "- **IDL:** {}, `{}`", program.format, display_path(&program.source, doc_dir));
    if !program.docs.is_empty() {
        let _ = write!(out, "\n{}\n", program.docs.join("\n"));
    }
    if !program.instructions.is_empty() {
        let names: Vec<String> = program.instructions.iter().map(|ix| format!("`{}`", ix.name)).collect();
        let _ = write!(out, "\n**Instructions:** {}\n", names.join(", "));
    }
    out.trim_end().to_string()
}

/// An instruction's signature, documentation, arguments and accounts, and
/// the RootBit its call compiles to when that is known.
pub fn instruction_markdown(alias: &str, program: &Program, instruction: &Instruction, lowered: Option<&str>) -> String {
    let mut out = format!("```rootscript\n{alias}.{}\n```\n", instruction.signature());
    let details = instruction_details(program, instruction);
    if !details.is_empty() {
        let _ = write!(out, "\n{details}\n");
    }
    if let Some(lowered) = lowered {
        let _ = write!(out, "\n**Compiles to**\n\n```root\n{lowered}\n```\n");
    }
    out.trim_end().to_string()
}

/// Documentation, data arguments and accounts of an instruction.
pub fn instruction_details(program: &Program, instruction: &Instruction) -> String {
    let mut out = String::new();
    if !instruction.docs.is_empty() {
        let _ = write!(out, "{}\n\n", instruction.docs.join("\n"));
    }
    let params: Vec<_> = instruction.params().collect();
    if !params.is_empty() {
        out.push_str("**Arguments**\n\n");
        for param in params {
            let _ = write!(out, "- `{}`: `{}`", param.name, param.ty);
            if param.default.is_some() {
                out.push_str(" (optional, has a default)");
            }
            push_docs(&mut out, &param.docs);
        }
        out.push('\n');
    }
    if !instruction.accounts.is_empty() || !instruction.remaining_accounts.is_empty() {
        out.push_str("**Accounts**\n\n");
        for account in &instruction.accounts {
            let _ = write!(out, "- `{}`: {}", account.name, account_summary(account, program));
            push_docs(&mut out, &account.docs);
        }
        for group in &instruction.remaining_accounts {
            let _ = write!(out, "- `{}`: {}", group.name, remaining_summary(group));
            push_docs(&mut out, &group.docs);
        }
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("Takes no arguments and no accounts.");
    }
    out.trim_end().to_string()
}

fn push_docs(out: &mut String, docs: &[String]) {
    if !docs.is_empty() {
        let _ = write!(out, " ({})", docs.join(" "));
    }
    out.push('\n');
}

/// E.g. `writable, signer` or `read-only, optional`.
pub fn account_summary(account: &AccountSpec, program: &Program) -> String {
    let mut parts = vec![if account.writable { "writable" } else { "read-only" }.to_string()];
    match account.signer {
        SignerKind::Yes => parts.push("signer".into()),
        SignerKind::Either => parts.push("may sign".into()),
        SignerKind::No => {}
    }
    if account.optional {
        parts.push("optional".into());
    }
    if let Some(address) = &account.default_address {
        if *address == program.address {
            parts.push("defaults to this program".into());
        } else {
            parts.push(format!("defaults to `{address}`"));
        }
    }
    parts.join(", ")
}

/// E.g. `list of accounts, signer, optional`.
pub fn remaining_summary(group: &RemainingAccounts) -> String {
    let mut parts = vec!["list of accounts".to_string()];
    if group.writable {
        parts.push("writable".into());
    }
    match group.signer {
        SignerKind::Yes => parts.push("signer".into()),
        SignerKind::Either => parts.push("may sign".into()),
        SignerKind::No => {}
    }
    if group.optional {
        parts.push("optional".into());
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{at_cursor, registry, MEMO_ID, VAULT_ID};

    #[test]
    fn describes_a_resolved_program() {
        let (_, _, analysis) = at_cursor(&format!("import m from \"{MEMO_ID}\"\nimport vault from \"{VAULT_ID}\"|"));
        let text = program_markdown(&analysis.imports[0], Some(Path::new("/p/idls")), Some(Path::new("/p")));
        assert_eq!(
            text,
            format!(
                "**memo**: program, imported as `m`\n\n- **Address:** `{MEMO_ID}`\n- **Version:** 3.0.1\n- **IDL:** Codama, `{}`\n\n**Instructions:** `addMemo`",
                Path::new("idls/memo.json").display()
            )
        );
        // Program docs, and no "imported as" when the alias is the name.
        let text = program_markdown(&analysis.imports[1], Some(Path::new("/p/idls")), None);
        assert!(text.starts_with("**vault**: program\n\n"), "{text}");
        assert!(text.contains("- **IDL:** Codama, `/p/idls/vault.json`\n\nA test vault.\n\n**Instructions:** `transfer`, `configure`, `ping`"), "{text}");
    }

    #[test]
    fn describes_an_unresolved_program() {
        let (_, _, analysis) = at_cursor("import x from \"11111111111111111111111111111111\"|");
        let text = program_markdown(&analysis.imports[0], Some(Path::new("/p/idls")), Some(Path::new("/p")));
        assert!(text.starts_with("**`x`**: program without an IDL\n\n- **Address:** `11111111111111111111111111111111`"), "{text}");
        assert!(text.contains(&format!("No IDL in `{}` describes this program id", Path::new("idls").display())), "{text}");
        let text = program_markdown(&analysis.imports[0], None, None);
        assert!(text.ends_with("No `idls` directory was found next to this file or above it."), "{text}");
    }

    #[test]
    fn describes_an_instruction_and_what_it_compiles_to() {
        let registry = registry();
        let memo = registry.get(MEMO_ID).unwrap();
        let text = instruction_markdown("memo", memo, &memo.instructions[0], Some("invoke(memo, [], [u8(104),u8(105)])"));
        assert_eq!(
            text,
            "```rootscript\nmemo.addMemo(memo: string, { signers?: [] })\n```\n\n**Arguments**\n\n- `memo`: `string`\n\n**Accounts**\n\n- `signers`: list of accounts, signer, optional\n\n**Compiles to**\n\n```root\ninvoke(memo, [], [u8(104),u8(105)])\n```"
        );

        let vault = registry.get(VAULT_ID).unwrap();
        let transfer = vault.instruction("transfer").unwrap();
        let text = instruction_markdown("vault", vault, transfer, None);
        assert_eq!(
            text,
            "```rootscript\nvault.transfer(amount: u64, { source, destination, authority, note?, systemProgram?, extras?: [] })\n```\n\nMoves lamports.\n\n\
             **Arguments**\n\n- `amount`: `u64` (In lamports.)\n\n\
             **Accounts**\n\n- `source`: writable (Where from.)\n- `destination`: writable\n- `authority`: read-only, signer\n- `note`: read-only, optional\n\
             - `systemProgram`: read-only, defaults to `11111111111111111111111111111111`\n- `extras`: list of accounts, writable, optional"
        );
        let ping = vault.instruction("ping").unwrap();
        assert_eq!(instruction_details(vault, ping), "Takes no arguments and no accounts.");
    }

    #[test]
    fn hovers_from_a_document() {
        use crate::idls::IdlCache;
        let mut cache = IdlCache::default();
        let uri: lsp_types::Uri = "untitled:Untitled-1".parse().unwrap();
        let text = format!("import memo from \"{MEMO_ID}\"\nmemo.addMemo(\"hi\")\n");
        let doc = Document::new(uri, 1, text.clone(), &mut cache);
        // No IDLs for an untitled document: the alias hover says so.
        let hover = hover(&doc, text.find("memo.").unwrap() + 1).unwrap();
        let HoverContents::Markup(content) = hover.contents else { panic!() };
        assert!(content.value.contains("program without an IDL"), "{}", content.value);
        assert_eq!(hover.range.unwrap().start, lsp_types::Position::new(1, 0));
        assert!(super::hover(&doc, text.find("hi").unwrap()).is_none());
    }
}
