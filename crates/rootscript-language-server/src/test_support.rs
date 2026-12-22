//! Fixtures shared by the unit tests.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use rootscript::{analyze, Analysis, IdlRegistry};

pub const MEMO_ID: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";
pub const MEMO_IDL: &str = include_str!("../../../examples/memo/idls/memo.json");

pub const VAULT_ID: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
/// A program with fixed accounts (one optional, one with a default
/// address), a hidden discriminator, a struct-typed argument and a list of
/// remaining accounts.
pub const VAULT_IDL: &str = r#"{"kind":"rootNode","standard":"codama","version":"1.0.0","additionalPrograms":[],
 "program":{"kind":"programNode","name":"vault","publicKey":"TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA","version":"1.2.0","docs":["A test vault."],
  "accounts":[],"errors":[],"pdas":[],
  "definedTypes":[{"kind":"definedTypeNode","name":"config","type":{"kind":"structTypeNode","fields":[
    {"kind":"structFieldTypeNode","name":"limit","type":{"kind":"numberTypeNode","format":"u64","endian":"le"}},
    {"kind":"structFieldTypeNode","name":"open","type":{"kind":"booleanTypeNode"}}]}}],
  "instructions":[
   {"kind":"instructionNode","name":"transfer","docs":["Moves lamports."],"optionalAccountStrategy":"omitted",
    "accounts":[
      {"kind":"instructionAccountNode","name":"source","isWritable":true,"isSigner":false,"docs":["Where from."]},
      {"kind":"instructionAccountNode","name":"destination","isWritable":true,"isSigner":false},
      {"kind":"instructionAccountNode","name":"authority","isWritable":false,"isSigner":true},
      {"kind":"instructionAccountNode","name":"note","isWritable":false,"isSigner":false,"isOptional":true},
      {"kind":"instructionAccountNode","name":"systemProgram","isWritable":false,"isSigner":false,
       "defaultValue":{"kind":"publicKeyValueNode","publicKey":"11111111111111111111111111111111"}}],
    "arguments":[
      {"kind":"instructionArgumentNode","name":"discriminator","type":{"kind":"numberTypeNode","format":"u8","endian":"le"},
       "defaultValue":{"kind":"numberValueNode","number":3},"defaultValueStrategy":"omitted"},
      {"kind":"instructionArgumentNode","name":"amount","docs":["In lamports."],"type":{"kind":"numberTypeNode","format":"u64","endian":"le"}}],
    "remainingAccounts":[{"kind":"instructionRemainingAccountsNode","value":{"kind":"argumentValueNode","name":"extras"},"isOptional":true,"isWritable":true}]},
   {"kind":"instructionNode","name":"configure","optionalAccountStrategy":"omitted",
    "accounts":[{"kind":"instructionAccountNode","name":"admin","isWritable":false,"isSigner":true}],
    "arguments":[{"kind":"instructionArgumentNode","name":"config","type":{"kind":"definedTypeLinkNode","name":"config"}}]},
   {"kind":"instructionNode","name":"ping","accounts":[],"arguments":[]}
  ]}}"#;

pub fn registry() -> IdlRegistry {
    let (registry, diagnostics) =
        IdlRegistry::from_sources([(PathBuf::from("/p/idls/memo.json"), MEMO_IDL.to_string()), (PathBuf::from("/p/idls/vault.json"), VAULT_IDL.to_string())]);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(registry.programs().len(), 2);
    registry
}

/// The source with its `|` cursor marker removed, the cursor offset, and
/// the analysis of the source.
pub fn at_cursor(marked: &str) -> (String, usize, Analysis) {
    let cursor = marked.find('|').expect("the source needs a `|` cursor marker");
    let text = marked.replacen('|', "", 1);
    let analysis = analyze(&text, &registry());
    (text, cursor, analysis)
}

/// A fresh, empty directory under the system temp directory.
pub fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("rootscript-lsp-{name}-{}-{nanos}-{count}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    dir
}
