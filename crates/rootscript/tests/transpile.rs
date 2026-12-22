//! End-to-end tests: RootScript source in, RootBit text (or diagnostics) out.

use std::path::{Path, PathBuf};

use rootscript::{analyze, compile_file, Analysis, IdlRegistry, Severity};

const MEMO_ID: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";
const SYSTEM_ID: &str = "11111111111111111111111111111111";
const DEMO_ID: &str = "Stake11111111111111111111111111111111111111";

/// A program made up to exercise accounts, defaults and argument types.
const DEMO_IDL: &str = r#"{
  "kind": "rootNode", "standard": "codama", "version": "1.0.0", "additionalPrograms": [],
  "program": {
    "kind": "programNode", "name": "demo", "publicKey": "Stake11111111111111111111111111111111111111", "version": "0.1.0",
    "accounts": [], "pdas": [], "errors": [],
    "definedTypes": [
      {"kind": "definedTypeNode", "name": "side", "type": {"kind": "enumTypeNode",
        "variants": [{"kind": "enumEmptyVariantTypeNode", "name": "buy"}, {"kind": "enumEmptyVariantTypeNode", "name": "sell"}],
        "size": {"kind": "numberTypeNode", "format": "u8", "endian": "le"}}},
      {"kind": "definedTypeNode", "name": "settings", "type": {"kind": "structTypeNode", "fields": [
        {"kind": "structFieldTypeNode", "name": "fee", "type": {"kind": "numberTypeNode", "format": "u16", "endian": "le"}},
        {"kind": "structFieldTypeNode", "name": "enabled", "type": {"kind": "booleanTypeNode", "size": {"kind": "numberTypeNode", "format": "u8", "endian": "le"}}}]}}
    ],
    "instructions": [
      {"kind": "instructionNode", "name": "deposit", "docs": ["Moves lamports into the vault."],
       "accounts": [
         {"kind": "instructionAccountNode", "name": "payer", "isWritable": true, "isSigner": true},
         {"kind": "instructionAccountNode", "name": "vault", "isWritable": true, "isSigner": false},
         {"kind": "instructionAccountNode", "name": "owner", "isWritable": false, "isSigner": "either"},
         {"kind": "instructionAccountNode", "name": "systemProgram", "isWritable": false, "isSigner": false,
          "defaultValue": {"kind": "publicKeyValueNode", "publicKey": "11111111111111111111111111111111"}}],
       "arguments": [
         {"kind": "instructionArgumentNode", "name": "discriminator", "type": {"kind": "numberTypeNode", "format": "u8", "endian": "le"},
          "defaultValue": {"kind": "numberValueNode", "number": 7}, "defaultValueStrategy": "omitted"},
         {"kind": "instructionArgumentNode", "name": "amount", "type": {"kind": "numberTypeNode", "format": "u64", "endian": "le"}},
         {"kind": "instructionArgumentNode", "name": "note", "type": {"kind": "sizePrefixTypeNode",
           "type": {"kind": "stringTypeNode", "encoding": "utf8"}, "prefix": {"kind": "numberTypeNode", "format": "u32", "endian": "le"}},
          "defaultValue": {"kind": "stringValueNode", "string": ""}}]},
      {"kind": "instructionNode", "name": "configure", "optionalAccountStrategy": "omitted",
       "accounts": [
         {"kind": "instructionAccountNode", "name": "admin", "isWritable": false, "isSigner": true},
         {"kind": "instructionAccountNode", "name": "config", "isWritable": true, "isSigner": false},
         {"kind": "instructionAccountNode", "name": "feeReceiver", "isWritable": false, "isSigner": false, "isOptional": true}],
       "arguments": [
         {"kind": "instructionArgumentNode", "name": "discriminator",
          "type": {"kind": "fixedSizeTypeNode", "size": 8, "type": {"kind": "bytesTypeNode"}},
          "defaultValue": {"kind": "bytesValueNode", "data": "0102030405060708", "encoding": "base16"}, "defaultValueStrategy": "omitted"},
         {"kind": "instructionArgumentNode", "name": "settings", "type": {"kind": "definedTypeLinkNode", "name": "settings"}},
         {"kind": "instructionArgumentNode", "name": "side", "type": {"kind": "definedTypeLinkNode", "name": "side"}}]},
      {"kind": "instructionNode", "name": "sweep",
       "accounts": [{"kind": "instructionAccountNode", "name": "admin", "isWritable": false, "isSigner": true}],
       "arguments": [{"kind": "instructionArgumentNode", "name": "limit", "type": {"kind": "numberTypeNode", "format": "u32", "endian": "le"}}],
       "remainingAccounts": [{"kind": "instructionRemainingAccountsNode", "value": {"kind": "argumentValueNode", "name": "targets"}, "isWritable": true}]},
      {"kind": "instructionNode", "name": "close", "optionalAccountStrategy": "programId",
       "accounts": [
         {"kind": "instructionAccountNode", "name": "admin", "isWritable": false, "isSigner": true},
         {"kind": "instructionAccountNode", "name": "refund", "isWritable": true, "isSigner": false, "isOptional": true}],
       "arguments": []},
      {"kind": "instructionNode", "name": "ping", "accounts": [], "arguments": []}
    ]
  }
}"#;

fn example(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples").join(path)
}

fn registry() -> IdlRegistry {
    let memo = std::fs::read_to_string(example("memo/idls/memo.json")).unwrap();
    let token = std::fs::read_to_string(example("token-transfer/idls/token.json")).unwrap();
    let (registry, diagnostics) = IdlRegistry::from_sources([
        (PathBuf::from("idls/memo.json"), memo),
        (PathBuf::from("idls/token.json"), token),
        (PathBuf::from("idls/demo.json"), DEMO_IDL.to_string()),
    ]);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    registry
}

fn run(source: &str) -> Analysis {
    analyze(source, &registry())
}

/// Transpiles `source`, which must be valid, and returns the RootBit text.
fn rootbit(source: &str) -> String {
    let analysis = run(source);
    assert!(analysis.diagnostics.is_empty(), "{:#?}", analysis.diagnostics);
    analysis.output.expect("no errors, so there is output")
}

/// Wraps statements in a program that imports `demo`, pins the System
/// Program and declares a handful of accounts, and returns only the lines
/// the statements produce.
fn demo(statements: &str) -> Result<String, Vec<String>> {
    let header = format!(
        "program test\nimport demo from \"{DEMO_ID}\"\ncallee system \"{SYSTEM_ID}\"\ninput amount:u64 flag:u8 who:pubkey\n\
         account payer signer mut\naccount vault mut\naccount reader\naccount admin signer\naccount config mut owned fee:u64\n"
    );
    let analysis = run(&format!("{header}{statements}\naccept\n"));
    if analysis.diagnostics.is_empty() {
        let output = analysis.output.unwrap();
        let lines: Vec<&str> = output.lines().collect();
        Ok(lines[header.lines().count()..lines.len() - 1].join("\n"))
    } else {
        assert!(analysis.has_errors() == analysis.output.is_none());
        Err(analysis.diagnostics.iter().map(|d| d.message.clone()).collect())
    }
}

fn errors(statements: &str) -> Vec<String> {
    demo(statements).expect_err("expected diagnostics")
}

#[test]
fn memo_example_matches_the_readme() {
    let compilation = compile_file(&example("memo/main.rootscript"), None).unwrap();
    assert!(compilation.diagnostics().next().is_none());
    assert_eq!(compilation.idls_dir.as_deref().and_then(|dir| dir.file_name()).and_then(|name| name.to_str()), Some("idls"));
    let output = compilation.output().unwrap();
    // The RootBit program from the README's vision section, minus its
    // hand-written comment line.
    assert_eq!(
        output,
        "program hello\n\
         callee memo \"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\"\n\
         invoke(memo, [], [u8(72),u8(101),u8(108),u8(108),u8(111),u8(44),u8(32),u8(87),u8(111),u8(114),u8(108),u8(100)])\n\
         accept\n"
    );
    assert_eq!(output, std::fs::read_to_string(example("memo/main.root")).unwrap(), "examples/memo/main.root is out of date");
}

#[test]
fn token_transfer_example_is_up_to_date() {
    let compilation = compile_file(&example("token-transfer/main.rootscript"), None).unwrap();
    assert!(compilation.diagnostics().next().is_none());
    let output = compilation.output().unwrap();
    assert!(output.contains("\ninvoke(spl, [write(source), write(destination), sign(authority)], [u8(3),u64(amount)])\n"));
    assert_eq!(output, std::fs::read_to_string(example("token-transfer/main.root")).unwrap(), "examples/token-transfer/main.root is out of date");
}

#[test]
fn output_is_line_for_line() {
    let source = "program p // name\r\n\
                  import memo from 'MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr'; # pinned\r\n\
                  \taccount a signer\r\n\
                  \r\n\
                  // comment only\r\n\
                  if 1 == 1\r\n\
                  \x20   memo.addMemo(   // why\r\n\
                  \x20       \"hi\",       # what\r\n\
                  \x20       { signers: [a] }\r\n\
                  \x20   );              // done\r\n\
                  end;\r\n\
                  accept";
    assert_eq!(
        rootbit(source),
        "program p # name\n\
         callee memo \"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\" # pinned\n\
         \taccount a signer\n\
         \n\
         # comment only\n\
         if 1 == 1\n\
         \x20   invoke(memo, [sign(a)], [u8(104),u8(105)]) # why\n\
         \x20       # what\n\
         \n\
         \x20   # done\n\
         end\n\
         accept"
    );
    assert_eq!(source.lines().count(), rootbit(source).lines().count());
}

#[test]
fn rootbit_is_passed_through_untouched() {
    let source = "program vault\n\
                  enum Kind Empty Portfolio\n\
                  struct Portfolio kind:Kind balances:u64[4]\n\
                  account state signer mut owned :Portfolio\n\
                  callee spl \"TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA\"\n\
                  solana.token_program(other)\n\
                  pda state = [\"va#ult // x\", state.key]\n\
                  require state.kind == Kind.Portfolio else 99\n\
                  for i in 0..4\n\
                  \x20   state.balances[i] = state.balances[i] + 2\n\
                  done\n\
                  invoke(spl, [write(state)], [u8(3), u64(1)])\n\
                  accept\n";
    assert_eq!(rootbit(source), source);
}

#[test]
fn lowers_accounts_and_arguments_from_the_idl() {
    // Hidden discriminator, runtime u64, optional string left to its default,
    // and `systemProgram` filled in from the import with the same address.
    assert_eq!(
        demo("demo.deposit(amount, { payer, vault, owner: reader })").unwrap(),
        "invoke(demo, [write_sign(payer), write(vault), read(reader), read(system)], [u8(7),u64(amount),u8(0),u8(0),u8(0),u8(0)])"
    );
    // An "either" signer signs when the account passed is able to.
    assert_eq!(
        demo("demo.deposit(amount * 2, \"hi\", { payer, vault, owner: admin, systemProgram: system })").unwrap(),
        "invoke(demo, [write_sign(payer), write(vault), sign(admin), read(system)], [u8(7),u64(amount * 2),u8(2),u8(0),u8(0),u8(0),u8(104),u8(105)])"
    );
    // Literal numbers are range checked and written as constants.
    assert_eq!(
        demo("demo.deposit(1_000_000, { payer, vault, owner: reader })").unwrap(),
        "invoke(demo, [write_sign(payer), write(vault), read(reader), read(system)], [u8(7),u64(1000000),u8(0),u8(0),u8(0),u8(0)])"
    );
    // Struct and enum arguments, an omitted optional account, snake_case names.
    assert_eq!(
        demo("demo.configure({ fee: 300, enabled: true }, \"sell\", { admin, config })").unwrap(),
        "invoke(demo, [sign(admin), write(config)], [u8(1),u8(2),u8(3),u8(4),u8(5),u8(6),u8(7),u8(8),u8(44),u8(1),u8(1),u8(1)])"
    );
    assert_eq!(
        demo("demo.configure({ fee: amount, enabled: flag }, flag, { admin, config, fee_receiver: reader })").unwrap(),
        "invoke(demo, [sign(admin), write(config), read(reader)], [u8(1),u8(2),u8(3),u8(4),u8(5),u8(6),u8(7),u8(8),u8(amount % 256),u8(amount / 256),u8(flag),u8(flag)])"
    );
    // Remaining accounts and a split 32-bit runtime value.
    assert_eq!(
        demo("demo.sweep(amount, { admin, targets: [vault, config] })").unwrap(),
        "invoke(demo, [sign(admin), write(vault), write(config)], [u8(amount % 256),u8(amount / 256 % 256),u8(amount / 65536 % 256),u8(amount / 16777216)])"
    );
    assert_eq!(demo("demo.ping()").unwrap(), "invoke(demo, [], [])");
    assert_eq!(demo("demo.close({ admin, refund: vault })").unwrap(), "invoke(demo, [sign(admin), write(vault)], [])");
}

#[test]
fn the_called_program_can_be_one_of_its_own_accounts() {
    // As Anchor's event CPI wants. Whether RootBit accepts it is up to RootBit.
    assert_eq!(
        demo("demo.deposit(amount, { payer, vault, owner: demo })").unwrap(),
        "invoke(demo, [write_sign(payer), write(vault), read(demo), read(system)], [u8(7),u64(amount),u8(0),u8(0),u8(0),u8(0)])"
    );
}

#[test]
fn raw_data_goes_into_the_call_as_written() {
    // Each `raw(...)` stands for one argument: here the u64, then the string
    // with a length prefix of its own making.
    assert_eq!(
        demo("demo.deposit(raw(u64(amount + 1)), raw(u8(flag), u8(0), u8(0), u8(0), pubkey(who)), { payer, vault, owner: reader })").unwrap(),
        "invoke(demo, [write_sign(payer), write(vault), read(reader), read(system)], [u8(7),u64(amount + 1),u8(flag),u8(0),u8(0),u8(0),pubkey(who)])"
    );
    // An argument left out still gets its default after the raw one, and an
    // empty `raw()` is how to say that the bytes before it already cover it.
    assert_eq!(
        demo("demo.deposit(raw(u64(amount), u64(12)), { payer, vault, owner: reader })").unwrap(),
        "invoke(demo, [write_sign(payer), write(vault), read(reader), read(system)], [u8(7),u64(amount),u64(12),u8(0),u8(0),u8(0),u8(0)])"
    );
    assert_eq!(
        demo("demo.deposit(raw(u64(amount), u64(12)), raw(), { payer, vault, owner: reader })").unwrap(),
        "invoke(demo, [write_sign(payer), write(vault), read(reader), read(system)], [u8(7),u64(amount),u64(12)])"
    );
    // Part of a struct can be raw too.
    assert_eq!(
        demo("demo.configure({ fee: raw(u8(flag), u8(1)), enabled: true }, \"buy\", { admin, config })").unwrap(),
        "invoke(demo, [sign(admin), write(config)], [u8(1),u8(2),u8(3),u8(4),u8(5),u8(6),u8(7),u8(8),u8(flag),u8(1),u8(1),u8(0)])"
    );
    assert_eq!(errors("demo.deposit(raw(u8(300)), { payer, vault, owner: reader })"), ["`300` does not fit in `u8`"]);
}

#[test]
fn a_pda_can_sign() {
    let program = |authority: &str| {
        format!(
            "program p\nimport demo from \"{DEMO_ID}\"\ncallee sys \"{SYSTEM_ID}\"\naccount user signer mut\naccount vault mut\naccount authority\n\
             {authority}demo.deposit(5, {{ payer: user, vault, owner: authority }})\naccept\n"
        )
    };
    // `owner` may sign or not. A plain account does not...
    assert!(rootbit(&program("")).contains("invoke(demo, [write_sign(user), write(vault), read(authority), read(sys)], "));
    // ...but once a `pda` line derives it, the program can sign for it.
    assert!(rootbit(&program("pda authority = [\"auth\", user.key]\n")).contains("invoke(demo, [write_sign(user), write(vault), sign(authority), read(sys)], "));

    // A PDA also satisfies an account that must sign.
    let source = format!(
        "program p\nimport demo from \"{DEMO_ID}\"\naccount user signer\naccount vault mut\npda vault = [\"vault\", user.key]\naccount spare mut\n\
         demo.sweep(1, {{ admin: vault, targets: [spare] }})\naccept\n"
    );
    assert!(rootbit(&source).contains("invoke(demo, [sign(vault), write(spare)], [u8(1),u8(0),u8(0),u8(0)])"));
    let unsigned = source.replace("pda vault = [\"vault\", user.key]\n", "");
    let messages: Vec<String> = run(&unsigned).diagnostics.iter().map(|d| d.message.clone()).collect();
    assert_eq!(messages, ["`admin` must sign, but `vault` is neither declared `signer` nor derived with `pda`"]);
}

#[test]
fn reports_unknown_programs_and_instructions() {
    assert_eq!(errors("dem.ping()"), ["unknown program `dem`"]);
    assert_eq!(errors("other.ping()"), ["unknown program `other`"]);
    assert_eq!(errors("demo.pong()"), ["program `demo` has no instruction `pong`"]);
    let analysis = run(&format!("program p\nimport demo from \"{DEMO_ID}\"\ndemo.depositt(1)\naccept\n"));
    assert_eq!(analysis.diagnostics[0].notes, ["help: did you mean `deposit`?"]);
    let analysis = run("program p\ncallee memo \"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\"\nmemo.addMemo(\"x\")\naccept\n");
    assert_eq!(analysis.diagnostics[0].message, "unknown program `memo`");
    assert!(analysis.diagnostics[0].notes[0].contains("`memo` is a `callee`"));
}

#[test]
fn reports_argument_problems() {
    assert_eq!(errors("demo.deposit({ payer, vault, owner: reader })"), ["missing argument `amount`"]);
    assert_eq!(errors("demo.deposit(1, \"a\", 3, { payer, vault, owner: reader })"), ["`deposit` takes 2 arguments but 3 were given"]);
    assert_eq!(errors("demo.ping(1)"), ["`ping` takes 0 arguments but 1 were given"]);
    assert_eq!(errors("demo.ping({ payer })"), ["`ping` takes 0 arguments but 1 were given"]);
    assert_eq!(errors("demo.deposit(\"five\", { payer, vault, owner: reader })"), ["expected a number (`u64`), found a string"]);
    assert_eq!(errors("demo.deposit(18446744073709551616, { payer, vault, owner: reader })"), ["`18446744073709551616` does not fit in `u64`"]);
    assert_eq!(errors("demo.deposit(1, amount, { payer, vault, owner: reader })"), ["expected a string literal, found an expression"]);
    assert_eq!(errors("demo.configure({ fee: 1 }, \"buy\", { admin, config })"), ["missing field `enabled`"]);
    assert_eq!(errors("demo.configure({ fee: 1, enabled: true }, \"hold\", { admin, config })"), ["unknown variant `hold`"]);
    assert_eq!(errors("demo.sweep(4294967296, { admin, targets: [] })"), ["`4294967296` does not fit in `u32`"]);
    // Several problems in one call are all reported.
    assert_eq!(
        errors("demo.deposit(\"five\", 6, { payer, vault })"),
        ["expected a number (`u64`), found a string", "expected a string literal, found a number", "missing account `owner`"]
    );
}

#[test]
fn reports_account_problems() {
    assert_eq!(errors("demo.deposit(1)"), ["missing accounts `payer`, `vault`, `owner`"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault })"), ["missing account `owner`"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault, owner: reader, extra: reader })"), ["`deposit` takes no account named `extra`"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault, owner: nobody })"), ["unknown account `nobody`"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault: reader, owner: reader })"), ["`vault` must be writable, but `reader` is not declared `mut`", "account `reader` is passed twice"]);
    assert_eq!(errors("demo.deposit(1, { payer: vault, vault: payer, owner: reader })"), ["`payer` must sign, but `vault` is neither declared `signer` nor derived with `pda`"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault, owner: payer })"), ["account `payer` is passed twice"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault: demo, owner: reader })"), ["`vault` must be writable, but `demo` is a program"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault, owner: raw(u8(1)) })"), ["`owner` takes the name of a declared account, found raw data"]);
    // `system` is also what `systemProgram` defaults to, hence the second report.
    assert_eq!(
        errors("demo.deposit(1, { payer, vault: system, owner: reader })"),
        ["account `system` is passed twice", "`vault` must be writable, but `system` is a program"]
    );
    assert_eq!(errors("demo.sweep(1, { admin, targets: [system] })"), ["`targets` must be writable, but `system` is a program"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault, owner: reader.key })"), ["`owner` takes the account itself, not its key"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault, owner: \"reader\" })"), ["`owner` takes the name of a declared account, found a string"]);
    assert_eq!(errors("demo.deposit(1, { payer, vault, owner: null })"), ["account `owner` is required and cannot be `null`"]);
    assert_eq!(errors("demo.sweep(1, { admin })"), ["missing account `targets`"]);
    assert_eq!(errors("demo.sweep(1, { admin, targets: vault })"), ["`targets` is a list of accounts, found an expression"]);
    // This program wants its own id in place of a missing optional account,
    // which RootBit cannot express.
    assert_eq!(errors("demo.close({ admin })"), ["optional account `refund` has to be passed"]);
    // With the "omitted" strategy an optional account may simply be left out.
    assert!(demo("demo.configure({ fee: 1, enabled: false }, \"buy\", { admin, config, feeReceiver: null })").is_ok());
}

#[test]
fn a_default_address_needs_a_declared_program() {
    let source = format!("program p\nimport demo from \"{DEMO_ID}\"\naccount payer signer mut\naccount vault mut\naccount reader\ndemo.deposit(1, {{ payer, vault, owner: reader }})\naccept\n");
    let analysis = run(&source);
    assert_eq!(analysis.diagnostics.len(), 1);
    assert_eq!(analysis.diagnostics[0].message, format!("account `systemProgram` is fixed to `{SYSTEM_ID}`, which this program does not declare"));
    assert!(analysis.diagnostics[0].notes[0].contains(&format!("import <name> from \"{SYSTEM_ID}\"")));
}

#[test]
fn reports_import_problems() {
    let message = |source: &str| run(source).diagnostics.iter().map(|d| d.message.clone()).collect::<Vec<_>>();
    assert_eq!(message("import memo from \"Vote111111111111111111111111111111111111111\""), ["no IDL found for program `Vote111111111111111111111111111111111111111`"]);
    assert_eq!(message("import memo from \"not-base58!\""), ["`not-base58!` is not a valid program id"]);
    assert_eq!(message(&format!("import invoke from \"{MEMO_ID}\"")), ["`invoke` cannot be used as an import name"]);
    assert_eq!(message(&format!("import solana from \"{MEMO_ID}\"")), ["`solana` cannot be used as an import name"]);
    assert_eq!(message(&format!("import a from \"{MEMO_ID}\"\nimport a from \"{DEMO_ID}\"")), ["`a` is imported twice"]);
    assert_eq!(message(&format!("import a from \"{MEMO_ID}\"\nimport b from \"{MEMO_ID}\"")), [format!("program `{MEMO_ID}` is already imported as `a`")]);
    assert_eq!(message(&format!("account memo signer\nimport memo from \"{MEMO_ID}\"")), ["`memo` is declared twice"]);

    // The note lists what the idls directory does describe.
    let analysis = run("import x from \"Vote111111111111111111111111111111111111111\"");
    assert!(analysis.diagnostics[0].notes[1].starts_with("help: put the program's IDL JSON in the project's `idls` folder"));
    let analysis = analyze("import x from \"Vote111111111111111111111111111111111111111\"", &IdlRegistry::empty());
    assert_eq!(analysis.diagnostics[0].notes[0], "note: no `idls` directory was found next to this file or in any directory above it");
}

#[test]
fn a_late_import_is_only_a_warning() {
    let source = format!("program p\ninput n:u8\nrequire n > 0\nimport memo from \"{MEMO_ID}\"\nmemo.addMemo(\"x\")\naccept\n");
    let analysis = run(&source);
    assert_eq!(analysis.diagnostics.len(), 1);
    assert_eq!(analysis.diagnostics[0].severity, Severity::Warning);
    assert_eq!(analysis.diagnostics[0].message, "imports must come before the first statement");
    assert!(analysis.diagnostics[0].notes[0].contains("line 3 is a statement"));
    // RootBit has the final say, so the output is still produced.
    assert!(analysis.output.unwrap().contains("callee memo"));
    // Declarations and function bodies before an import are fine.
    rootbit(&format!("program p\ninput n:u8\nfn twice(x)\n    require x > 0\n    return x + x\nend\nerror Bad = 100\nimport memo from \"{MEMO_ID}\"\naccept\n"));
}

#[test]
fn data_too_large_for_one_invoke_is_reported() {
    let source = |len: usize| format!("program p\nimport memo from \"{MEMO_ID}\"\nmemo.addMemo(\"{}\")\naccept\n", "x".repeat(len));
    // Up to 61 bytes are written one `u8` at a time; longer data is packed
    // into `u64` words, which RootBit accepts up to 488 bytes.
    assert_eq!(rootbit(&source(61)).matches("u8(120)").count(), 61);
    let packed = rootbit(&source(62));
    assert_eq!((packed.matches("u64(8680820740569200760)").count(), packed.matches("u8(120)").count()), (7, 6));
    assert_eq!(rootbit(&source(488)).matches("u64(").count(), 61);
    let analysis = run(&source(489));
    assert_eq!(analysis.diagnostics[0].message, "this call is too large for a single RootBit `invoke`");
    assert!(analysis.output.is_none());
}

#[test]
fn analysis_describes_imports_and_calls() {
    let source = format!("program p\nimport memo from \"{MEMO_ID}\"\naccount a signer\nmemo.addMemo(\"hi\", {{ signers: [a] }})\nmemo.nope()\naccept\n");
    let analysis = run(&source);
    let import = analysis.import("memo").unwrap();
    assert_eq!((import.line, &source[import.alias_span.start..import.alias_span.end]), (1, "memo"));
    assert_eq!(&source[import.program_id_span.start..import.program_id_span.end], format!("\"{MEMO_ID}\""));
    assert_eq!(import.program.as_ref().unwrap().name, "memo");

    assert_eq!(analysis.calls.len(), 2);
    let call = &analysis.calls[0];
    assert_eq!((call.line, call.alias.as_str(), call.instruction_name.as_str()), (3, "memo", "addMemo"));
    assert_eq!(&source[call.instruction_span.start..call.instruction_span.end], "addMemo");
    assert_eq!(&source[call.span.start..call.span.end], "memo.addMemo(\"hi\", { signers: [a] })");
    assert_eq!(call.accounts_arg, Some(1));
    assert_eq!(call.instruction().unwrap().name, "addMemo");
    assert_eq!(call.lowered.as_deref(), Some("invoke(memo, [sign(a)], [u8(104),u8(105)])"));
    // The failing call still resolves its program for editor tooling.
    assert!(analysis.calls[1].program.is_some() && analysis.calls[1].instruction.is_none() && analysis.calls[1].lowered.is_none());
    assert_eq!(analysis.symbols.accounts[0].name, "a");
}

#[test]
fn finds_the_idls_folder_above_the_source_and_rejects_duplicates() {
    let root = std::env::temp_dir().join(format!("rootscript-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("idls")).unwrap();
    std::fs::create_dir_all(root.join("src/nested")).unwrap();
    let memo = std::fs::read_to_string(example("memo/idls/memo.json")).unwrap();
    std::fs::write(root.join("idls/memo.json"), &memo).unwrap();
    std::fs::write(root.join("idls/notes.txt"), "not an idl").unwrap();
    let source_path = root.join("src/nested/main.rootscript");
    std::fs::write(&source_path, format!("program p\nimport memo from \"{MEMO_ID}\"\nmemo.addMemo(\"x\")\naccept\n")).unwrap();

    let compilation = compile_file(&source_path, None).unwrap();
    assert!(compilation.diagnostics().next().is_none());
    assert!(compilation.output().unwrap().contains("invoke(memo, [], [u8(120)])"));

    // A second IDL for the same program id breaks the build, whatever the
    // file is called.
    std::fs::write(root.join("idls/memo-copy.json"), &memo).unwrap();
    let compilation = compile_file(&source_path, None).unwrap();
    assert!(compilation.output().is_none());
    let messages: Vec<&str> = compilation.diagnostics().map(|d| d.message.as_str()).collect();
    assert_eq!(messages, [format!("duplicate program id `{MEMO_ID}`: both `memo-copy.json` and `memo.json` describe it")]);

    // An explicit directory overrides discovery.
    std::fs::create_dir_all(root.join("empty")).unwrap();
    let compilation = compile_file(&source_path, Some(&root.join("empty"))).unwrap();
    assert_eq!(compilation.diagnostics().next().unwrap().message, format!("no IDL found for program `{MEMO_ID}`"));
    std::fs::remove_dir_all(&root).unwrap();
}

/// The lines (1-based) that draw the "nothing can run after a program
/// call" warning. Any other diagnostic fails the test.
fn unreachable_lines(body: &str) -> Vec<usize> {
    let source = format!(
        "program p\nimport memo from \"{MEMO_ID}\"\nimport spl from \"TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA\"\nchecked enum Side Buy Sell\n\
         input flag:u8 n:u64 side:Side\naccount st mut owned total:u64\naccount a mut token\naccount b mut token\naccount c mut token\naccount auth signer\n{body}"
    );
    let analysis = run(&source);
    assert!(analysis.output.is_some(), "{:#?}", analysis.diagnostics);
    let index = rootscript::LineIndex::new(&source);
    analysis
        .diagnostics
        .iter()
        .map(|diagnostic| {
            assert_eq!((diagnostic.severity, diagnostic.message.as_str()), (Severity::Warning, "nothing can run after a program call"));
            index.line_of(diagnostic.span.unwrap().start) + 1 - 10
        })
        .collect()
}

#[test]
fn warns_about_statements_after_a_program_call() {
    // Each case was checked against the RootBit compiler, which rejects
    // exactly the flagged line with "invoke must be the final operation on
    // a path" and accepts the cases with no flagged line.
    let none: [usize; 0] = [];
    assert_eq!(unreachable_lines("memo.addMemo(\"a\")\naccept\n"), none);
    assert_eq!(unreachable_lines("st.total = n\nmemo.addMemo(\"a\")\n\n// done\naccept\n"), none);
    assert_eq!(unreachable_lines("memo.addMemo(\"a\")\nmemo.addMemo(\"b\")\naccept\n"), [2]);
    assert_eq!(unreachable_lines("memo.addMemo(\"a\")\nrequire n > 0\nst.total = n\naccept\n"), [2]);
    // Closing the block does not reopen the path...
    assert_eq!(unreachable_lines("if flag == 1\n    memo.addMemo(\"a\")\nend\nst.total = n\naccept\n"), [4]);
    assert_eq!(unreachable_lines("if flag == 1\n    memo.addMemo(\"a\")\nelse\n    st.total = n\nend\nst.total = n\naccept\n"), [6]);
    // ...but the other branch is a path of its own.
    assert_eq!(unreachable_lines("if flag == 1\n    memo.addMemo(\"a\")\nelse\n    st.total = n\n    memo.addMemo(\"b\")\nend\naccept\n"), none);
    assert_eq!(unreachable_lines("if flag == 1\n    if n == 2\n        memo.addMemo(\"a\")\n    end\nelse\n    memo.addMemo(\"b\")\nend\naccept\n"), none);
    assert_eq!(unreachable_lines("if flag == 1\n    if n == 2\n        memo.addMemo(\"a\")\n    end\n    st.total = n\nend\naccept\n"), [5]);
    // Only the program's last `accept` is exempt.
    assert_eq!(unreachable_lines("if flag == 1\n    memo.addMemo(\"a\")\n    accept\nend\naccept\n"), [3]);
    assert_eq!(unreachable_lines("match side\ncase Side.Buy\n    memo.addMemo(\"a\")\ncase _\n    st.total = n\nend\naccept\n"), none);
    assert_eq!(unreachable_lines("match side\ncase Side.Buy\n    memo.addMemo(\"a\")\ncase _\n    st.total = n\nend\nst.total = n\naccept\n"), [7]);
}

#[test]
fn two_token_transfers_may_follow_each_other() {
    let none: [usize; 0] = [];
    let first = "spl.transfer(n, { source: a, destination: b, authority: auth })\n";
    let second = "spl.transfer(n, { source: b, destination: c, authority: auth })\n";
    assert_eq!(unreachable_lines(&format!("{first}{second}accept\n")), none);
    assert_eq!(unreachable_lines(&format!("{first}{second}{first}accept\n")), [3]);
    assert_eq!(unreachable_lines(&format!("{first}require n > 0\n{second}accept\n")), [2]);
    // Any other call after a transfer is not part of a pair.
    assert_eq!(unreachable_lines(&format!("{first}memo.addMemo(\"a\")\naccept\n")), [2]);
    assert_eq!(unreachable_lines(&format!("memo.addMemo(\"a\")\n{first}accept\n")), [2]);
    // A hand-written invoke may be the second half; RootBit decides.
    assert_eq!(unreachable_lines(&format!("{first}invoke(spl, [write(b), write(c), sign(auth)], [u8(3),u64(n)])\naccept\n")), none);
    // RootBit's own invokes are never second-guessed.
    assert_eq!(unreachable_lines("invoke(memo, [], [u8(1)])\nst.total = n\naccept\n"), none);
}

/// Throws a few thousand scrambled programs at the compiler. Whatever the
/// input, analysis must not panic, successful output must stay line for
/// line, and highlighting must stay ordered and within each line.
#[test]
fn survives_scrambled_input() {
    const FRAGMENTS: &[&str] = &[
        "program p", "import", "memo", "demo", "from", "\"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\"", "\"Stake11111111111111111111111111111111111111\"",
        ".", "addMemo", "deposit", "configure", "sweep", "(", ")", "{", "}", "[", "]", ",", ":", ";", "\"hi\"", "'x", "\"unterminated", "\\", "1", "-1",
        "0x", "1_0", "1.5", "99999999999999999999999999999999999999999", "true", "null", "amount", "payer", "vault", "signers", "targets", "owner",
        "account payer signer mut", "account vault mut", "input amount:u64", "if amount > 1", "else", "end", "match", "case", "accept", "// c", "# c",
        "fn f(x)", "let x = 1", "invoke(memo, [], [u8(1)])", "é", "🚀", "\t", " ", " ", "\n", "\n", "\r\n", "__kind", "+", "=",
    ];
    let registry = registry();
    let mut state = 0x2545F4914F6CDD1Du64;
    let mut next = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound as u64) as usize
    };
    for _ in 0..4000 {
        let mut source = String::new();
        for _ in 0..next(40) {
            source.push_str(FRAGMENTS[next(FRAGMENTS.len())]);
            if next(3) == 0 {
                source.push(' ');
            }
        }
        let analysis = analyze(&source, &registry);
        assert_eq!(analysis.output.is_none(), analysis.has_errors(), "{source:?}");
        if let Some(output) = &analysis.output {
            assert_eq!(output.split('\n').count(), source.split('\n').count(), "{source:?}");
        }
        for diagnostic in &analysis.diagnostics {
            let span = diagnostic.span.expect("source diagnostics have spans");
            assert!(span.start <= span.end && span.end <= source.len() && source.is_char_boundary(span.start) && source.is_char_boundary(span.end), "{source:?}");
            // Rendering must cope with any span too.
            diagnostic.render("fuzz.rootscript", &source, &rootscript::LineIndex::new(&source), false);
        }
        let tokens = rootscript::highlight(&source, &analysis);
        for pair in tokens.windows(2) {
            assert!(pair[0].span.end <= pair[1].span.start, "{source:?}");
        }
        for token in &tokens {
            assert!(!source[token.span.start..token.span.end].contains('\n'), "{source:?}");
        }
    }
}
