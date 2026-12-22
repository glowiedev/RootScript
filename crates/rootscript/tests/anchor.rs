//! End-to-end tests for Anchor IDLs: an IDL in, a RootScript call through
//! it, the lowered RootBit `invoke(...)` out.
//!
//! The fixtures in `tests/fixtures/anchor` are real IDLs, trimmed to a few
//! instructions where they were large. Each test says where its fixture
//! came from.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rootscript::ast::ValueKind;
use rootscript::idl::{canonical_name, Count, IdlFormat, NumberFormat, NumberType, Program, SignerKind, Type};
use rootscript::{analyze, IdlRegistry};
use sha2::{Digest, Sha256};

const SYSTEM_ID: &str = "11111111111111111111111111111111";

fn fixture(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/anchor").join(name)).unwrap()
}

/// Loads one IDL, which must load cleanly, and returns its program.
fn load(file: &str, json: &str) -> (IdlRegistry, Arc<Program>) {
    let (registry, diagnostics) = IdlRegistry::from_sources([(PathBuf::from("idls").join(file), json.to_string())]);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let program = registry.programs()[0].clone();
    (registry, program)
}

/// Transpiles `source`, which must be free of diagnostics and contain one
/// program call, and returns the `invoke(...)` that call became.
fn lower(registry: &IdlRegistry, source: &str) -> String {
    let analysis = analyze(source, registry);
    assert!(analysis.diagnostics.is_empty(), "{:#?}", analysis.diagnostics);
    assert_eq!(analysis.calls.len(), 1);
    let invoke = analysis.calls[0].lowered.clone().unwrap();
    assert!(analysis.output.unwrap().lines().any(|line| line == invoke));
    invoke
}

/// The hidden leading discriminator of an instruction.
fn discriminator(program: &Program, instruction: &str) -> Vec<u8> {
    let ix = program.instruction(instruction).unwrap_or_else(|| panic!("no instruction `{instruction}`"));
    let arg = &ix.args[0];
    assert!(arg.hidden && arg.name == "discriminator" && arg.ty == Type::Bytes);
    match &arg.default {
        Some(ValueKind::Bytes(bytes)) => bytes.clone(),
        other => panic!("{other:?}"),
    }
}

fn sighash(name: &str) -> Vec<u8> {
    Sha256::digest(format!("global:{name}").as_bytes())[..8].to_vec()
}

const CURRENT_IDL: &str = r#"{
  "address": "Vote111111111111111111111111111111111111111",
  "metadata": {"name": "demo", "version": "0.1.0", "spec": "0.1.0", "description": "Created with Anchor"},
  "instructions": [
    {"name": "initialize", "discriminator": [175, 175, 109, 31, 13, 152, 155, 237],
     "accounts": [
       {"name": "payer", "writable": true, "signer": true},
       {"name": "state", "writable": true, "pda": {"seeds": [{"kind": "const", "value": [115, 116, 97, 116, 101]}, {"kind": "account", "path": "payer"}]}},
       {"name": "system_program", "address": "11111111111111111111111111111111"}],
     "args": [{"name": "amount", "type": "u64"}]},
    {"name": "configure", "discriminator": [1, 2, 3, 4, 5, 6, 7, 8],
     "accounts": [
       {"name": "admin", "signer": true},
       {"name": "settings", "accounts": [{"name": "config", "writable": true}, {"name": "fee_receiver", "optional": true}]}],
     "args": [
       {"name": "fee", "type": "u16"},
       {"name": "label", "type": "string"},
       {"name": "side", "type": {"defined": {"name": "Side"}}},
       {"name": "limit", "type": {"option": "u32"}},
       {"name": "owner", "type": "pubkey"},
       {"name": "flags", "type": {"array": ["bool", 2]}},
       {"name": "rate", "type": {"defined": {"name": "Rate"}}}]}
  ],
  "accounts": [{"name": "State", "discriminator": [216, 146, 107, 94, 104, 75, 182, 177]}],
  "types": [
    {"name": "Side", "type": {"kind": "enum", "variants": [{"name": "Buy"}, {"name": "Sell"}]}},
    {"name": "Rate", "type": {"kind": "struct", "fields": [{"name": "numerator", "type": "u8"}, {"name": "denominator", "type": "u8"}]}},
    {"name": "State", "type": {"kind": "struct", "fields": [{"name": "total", "type": "u64"}]}}
  ]
}"#;

#[test]
fn lowers_calls_through_a_current_idl() {
    let (registry, program) = load("demo.json", CURRENT_IDL);
    assert_eq!((program.name.as_str(), program.format), ("demo", IdlFormat::Anchor));

    let header = format!(
        "program caller\nimport demo from \"Vote111111111111111111111111111111111111111\"\ncallee sys \"{SYSTEM_ID}\"\ninput amount:u64 limit:u64\n\
         account payer signer mut\naccount state mut\naccount admin signer\naccount config mut\naccount reader\n"
    );
    // The stored discriminator, then the argument; `system_program` is
    // filled in from its fixed address.
    assert_eq!(
        lower(&registry, &format!("{header}demo.initialize(amount, {{ payer, state }})\naccept\n")),
        "invoke(demo, [write_sign(payer), write(state), read(sys)], [u8(175),u8(175),u8(109),u8(31),u8(13),u8(152),u8(155),u8(237),u64(amount)])"
    );
    // Accounts of a group are passed by their own names. Then: u16, Borsh
    // string, enum, absent option, public key, fixed array, struct.
    assert_eq!(
        lower(
            &registry,
            &format!("{header}demo.configure(300, \"hi\", \"Sell\", null, payer, [true, false], {{ numerator: 1, denominator: 4 }}, {{ admin, config, fee_receiver: reader }})\naccept\n")
        ),
        "invoke(demo, [sign(admin), write(config), read(reader)], \
         [u8(1),u8(2),u8(3),u8(4),u8(5),u8(6),u8(7),u8(8),u8(44),u8(1),u8(2),u8(0),u8(0),u8(0),u8(104),u8(105),u8(1),u8(0),pubkey(payer.key),u8(1),u8(0),u8(1),u8(4)])"
    );
    // A present option is tagged with 1; runtime values are split as needed.
    assert_eq!(
        lower(&registry, &format!("{header}demo.configure(amount, \"\", \"buy\", limit, \"{SYSTEM_ID}\", [false, false], {{ numerator: 0, denominator: 1 }}, {{ admin, config, feeReceiver: reader }})\naccept\n")),
        "invoke(demo, [sign(admin), write(config), read(reader)], \
         [u8(1),u8(2),u8(3),u8(4),u8(5),u8(6),u8(7),u8(8),u8(amount % 256),u8(amount / 256),u8(0),u8(0),u8(0),u8(0),u8(0),\
         u8(1),u8(limit % 256),u8(limit / 256 % 256),u8(limit / 65536 % 256),u8(limit / 16777216),u64(0),u64(0),u64(0),u64(0),u8(0),u8(0),u8(0),u8(1)])"
    );

    // Anchor wants the program's own id for a missing optional account, so
    // leaving one out takes passing the program itself.
    let analysis = analyze(&format!("{header}demo.configure(1, \"\", \"buy\", null, payer, [true, true], {{ numerator: 0, denominator: 1 }}, {{ admin, config }})\naccept\n"), &registry);
    let messages: Vec<&str> = analysis.diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(messages, ["optional account `fee_receiver` has to be passed"]);
    assert!(lower(&registry, &format!("{header}demo.configure(1, \"\", \"buy\", null, payer, [true, true], {{ numerator: 0, denominator: 1 }}, {{ admin, config, fee_receiver: demo }})\naccept\n"))
        .starts_with("invoke(demo, [sign(admin), write(config), read(demo)], ["));
}

/// The shape of an Anchor instruction that takes text and emits an event by
/// calling its own program: the last two accounts are what `#[event_cpi]` adds.
const EVENT_IDL: &str = r#"{
  "address": "Vote111111111111111111111111111111111111111",
  "metadata": {"name": "launch", "version": "0.1.0", "spec": "0.1.0"},
  "instructions": [
    {"name": "create", "discriminator": [24, 30, 200, 40, 5, 28, 7, 119],
     "accounts": [
       {"name": "mint", "writable": true, "signer": true},
       {"name": "user", "writable": true, "signer": true},
       {"name": "system_program", "address": "11111111111111111111111111111111"},
       {"name": "event_authority", "pda": {"seeds": [{"kind": "const", "value": [95, 95, 101, 118, 101, 110, 116, 95, 97, 117, 116, 104, 111, 114, 105, 116, 121]}]}},
       {"name": "program"}],
     "args": [
       {"name": "name", "type": "string"},
       {"name": "symbol", "type": "string"},
       {"name": "creator", "type": "pubkey"},
       {"name": "locked", "type": "bool"}]}
  ]
}"#;

#[test]
fn text_from_the_transaction_and_an_event_cpi() {
    let (registry, _) = load("launch.json", EVENT_IDL);
    let header = format!(
        "program caller\nimport launch from \"Vote111111111111111111111111111111111111111\"\ncallee sys \"{SYSTEM_ID}\"\ninput data:u64[2]\n         account mint signer mut\naccount user signer mut\naccount event_authority\n"
    );
    // Both strings are already laid out in the input, so the first argument
    // carries the bytes of the two. The program is its own last account.
    assert_eq!(
        lower(&registry, &format!("{header}launch.create(raw(u64(data[0]), u64(data[1])), raw(), user, true, {{ mint, user, event_authority, program: launch }})\naccept\n")),
        "invoke(launch, [write_sign(mint), write_sign(user), read(sys), read(event_authority), read(launch)], \
         [u8(24),u8(30),u8(200),u8(40),u8(5),u8(28),u8(7),u8(119),u64(data[0]),u64(data[1]),pubkey(user.key),u8(1)])"
    );
    // Text as an expression is still refused, with a pointer to `raw`.
    let analysis = analyze(&format!("{header}launch.create(data, \"X\", user, true, {{ mint, user, event_authority, program: launch }})\naccept\n"), &registry);
    let error = &analysis.diagnostics[0];
    assert_eq!(error.message, "expected a string literal, found an expression");
    assert!(error.notes.iter().any(|note| note.contains("raw(...)")), "{error:#?}");
}

const LEGACY_IDL: &str = r#"{
  "version": "0.1.0",
  "name": "exchange",
  "instructions": [
    {"name": "placeOrder",
     "accounts": [
       {"name": "user", "isMut": true, "isSigner": false},
       {"name": "authority", "isMut": false, "isSigner": true},
       {"name": "systemProgram", "isMut": false, "isSigner": false}],
     "args": [{"name": "orderParams", "type": {"defined": "OrderParams"}}, {"name": "note", "type": "bytes"}]}
  ],
  "types": [
    {"name": "OrderParams", "type": {"kind": "struct", "fields": [
      {"name": "side", "type": {"defined": "Side"}},
      {"name": "size", "type": {"option": "u64"}},
      {"name": "expiry", "type": "i64"}]}},
    {"name": "Side", "type": {"kind": "enum", "variants": [
      {"name": "Market"},
      {"name": "Limit", "fields": [{"name": "price", "type": "u64"}]},
      {"name": "Pegged", "fields": ["i64"]}]}}
  ],
  "metadata": {"address": "Config1111111111111111111111111111111111111"}
}"#;

#[test]
fn lowers_calls_through_a_legacy_idl() {
    let (registry, program) = load("exchange.json", LEGACY_IDL);
    assert_eq!((program.name.as_str(), program.address.as_str()), ("exchange", "Config1111111111111111111111111111111111111"));
    // No stored discriminator: sha256("global:place_order")[..8], computed
    // with `printf 'global:place_order' | shasum -a 256`.
    assert_eq!(discriminator(&program, "placeOrder"), [51, 194, 155, 175, 109, 130, 96, 106]);

    let header = format!(
        "program caller\nimport exchange from \"Config1111111111111111111111111111111111111\"\ncallee sys \"{SYSTEM_ID}\"\ninput amount:u64\n\
         account user mut\naccount authority signer\n"
    );
    // Legacy IDLs have no fixed addresses, so `systemProgram` is passed.
    // Struct with an enum carrying named fields, a present option, an i64,
    // then Borsh bytes.
    assert_eq!(
        lower(
            &registry,
            &format!("{header}exchange.place_order({{ side: {{ __kind: \"Limit\", price: 5 }}, size: amount, expiry: -1 }}, [1, 2], {{ user, authority, systemProgram: sys }})\naccept\n")
        ),
        "invoke(exchange, [write(user), sign(authority), read(sys)], \
         [u8(51),u8(194),u8(155),u8(175),u8(109),u8(130),u8(96),u8(106),u8(1),u64(5),u8(1),u64(amount),u64(18446744073709551615),u8(2),u8(0),u8(0),u8(0),u8(1),u8(2)])"
    );
    // A tuple variant and an absent option.
    assert_eq!(
        lower(&registry, &format!("{header}exchange.placeOrder({{ side: {{ __kind: \"pegged\", fields: [-2] }}, size: null, expiry: 0 }}, \"\", {{ user, authority, system_program: sys }})\naccept\n")),
        "invoke(exchange, [write(user), sign(authority), read(sys)], \
         [u8(51),u8(194),u8(155),u8(175),u8(109),u8(130),u8(96),u8(106),u8(2),u64(18446744073709551614),u8(0),u64(0),u8(0),u8(0),u8(0),u8(0)])"
    );
}

#[test]
fn raydium_clmm_current_idl() {
    // Raydium's concentrated liquidity AMM (program CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK),
    // from https://github.com/solana-foundation/anchor/blob/master/tests/declare-program/idls/amm_v3.json,
    // trimmed to 8 of its 25 instructions and the types they use.
    let (registry, program) = load("raydium_clmm.json", &fixture("raydium_clmm.json"));
    assert_eq!((program.name.as_str(), program.address.as_str()), ("amm_v3", "CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK"));
    assert_eq!(program.instructions.len(), 8);
    // Anchor wrote these discriminators; they are the hash of the name.
    for ix in &program.instructions {
        assert_eq!(discriminator(&program, &ix.name), sighash(&ix.name), "{}", ix.name);
    }
    assert_eq!(
        program.instruction("increase_liquidity_v2").unwrap().signature(),
        "increase_liquidity_v2(liquidity: u128, amount_0_max: u64, amount_1_max: u64, base_flag: bool | null, { nft_owner, nft_account, pool_state, protocol_position, \
         personal_position, tick_array_lower, tick_array_upper, token_account_0, token_account_1, token_vault_0, token_vault_1, token_program?, token_program_2022?, \
         vault_0_mint, vault_1_mint })"
    );
    assert_eq!(program.instruction("update_operation_account").unwrap().signature(), "update_operation_account(param: u8, keys: pubkey[], { owner, operation_state, system_program? })");
    assert_eq!(program.types["TickArrayBitmap"], Type::Array { item: Box::new(Type::Number(NumberType::le(NumberFormat::U64))), count: Count::Fixed(8) });
    let open = program.instruction("open_position_with_token22_nft").unwrap();
    assert_eq!(open.accounts.iter().filter(|a| a.signer == SignerKind::Yes).count(), 2);
    assert_eq!(open.accounts.iter().filter(|a| a.default_address.is_some()).count(), 5);

    let source = "program router\n\
                  import clmm from \"CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK\"\n\
                  callee spl \"TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA\"\n\
                  callee spl22 \"TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb\"\n\
                  callee memo \"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr\"\n\
                  input amount:u64 limit:u64\n\
                  account user signer\naccount config\naccount pool mut\naccount user_in mut\naccount user_out mut\n\
                  account vault_in mut\naccount vault_out mut\naccount observation mut\naccount mint_in\naccount mint_out\n\
                  clmm.swap_v2(amount, limit, 0, true, { payer: user, amm_config: config, pool_state: pool, input_token_account: user_in, output_token_account: user_out,\n\
                  \x20   input_vault: vault_in, output_vault: vault_out, observation_state: observation, input_vault_mint: mint_in, output_vault_mint: mint_out })\n\
                  accept\n";
    assert_eq!(
        lower(&registry, source),
        "invoke(clmm, [sign(user), read(config), write(pool), write(user_in), write(user_out), write(vault_in), write(vault_out), write(observation), \
         read(spl), read(spl22), read(memo), read(mint_in), read(mint_out)], \
         [u8(43),u8(4),u8(237),u8(11),u8(26),u8(201),u8(30),u8(98),u64(amount),u64(limit),u64(0),u64(0),u8(1)])"
    );
}

#[test]
fn a_fixed_address_is_only_filled_in_for_programs() {
    // `update_operation_account` fixes two accounts to addresses: the System
    // Program, and `owner`, an admin key that has to sign.
    let (registry, _) = load("raydium_clmm.json", &fixture("raydium_clmm.json"));
    let program = |accounts: &str| {
        format!(
            "program admin\nimport clmm from \"CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK\"\ncallee sys \"{SYSTEM_ID}\"\n\
             account boss signer\naccount state mut\naccount other\nclmm.update_operation_account(1, [other], {accounts})\naccept\n"
        )
    };
    // The declared System Program is passed without being asked for.
    assert_eq!(
        lower(&registry, &program("{ owner: boss, operation_state: state }")),
        "invoke(clmm, [sign(boss), write(state), read(sys)], [u8(127),u8(70),u8(119),u8(40),u8(188),u8(227),u8(61),u8(7),u8(1),u8(1),u8(0),u8(0),u8(0),pubkey(other.key)])"
    );
    // A signer cannot be a program, so there is nothing to fill it in with:
    // the account holding that key has to be passed.
    let analysis = analyze(&program("{ operation_state: state }"), &registry);
    assert_eq!(analysis.diagnostics.len(), 1, "{:#?}", analysis.diagnostics);
    assert_eq!(analysis.diagnostics[0].message, "missing account `owner`");
    assert_eq!(
        analysis.diagnostics[0].notes,
        [
            "note: the IDL fixes it to `GThUX1Atko4tqhN2NaiTazWSeFWMuiUvfFnyJyUghFMJ`; the called program checks that the account you pass has this address",
            "help: declare an `account` for it and pass it: `owner: <account>`"
        ]
    );
    // Without the System Program declared, the help covers both readings.
    let analysis = analyze(&program("{ owner: boss, operation_state: state }").replace(&format!("callee sys \"{SYSTEM_ID}\"\n"), ""), &registry);
    assert_eq!(analysis.diagnostics.len(), 1, "{:#?}", analysis.diagnostics);
    assert_eq!(analysis.diagnostics[0].message, format!("account `system_program` is fixed to `{SYSTEM_ID}`, which this program does not declare"));
    assert_eq!(analysis.diagnostics[0].notes.len(), 2);
}

#[test]
fn drift_legacy_idl() {
    // Drift v2 (program dRiftyHA39MWEi3m9aunc5MzRF1JYuBsbn6VPcn33UH), a legacy (Anchor 0.29) IDL,
    // from https://github.com/drift-labs/protocol-v2/blob/master/sdk/src/idl/drift.json,
    // trimmed to 8 of its 249 instructions and the types they use.
    let json = fixture("drift.json");

    // Like many legacy IDLs it does not say its program id.
    let (registry, diagnostics) = IdlRegistry::from_sources([(PathBuf::from("idls/drift.json"), json.clone())]);
    assert!(registry.is_empty());
    let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        messages,
        [r#"invalid IDL `drift.json`: program `drift` has no address; add a top-level `"address": "<program id>"` to the IDL (imports are matched by program id)"#]
    );

    // Adding one, as the message says, makes it usable.
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["address"] = "dRiftyHA39MWEi3m9aunc5MzRF1JYuBsbn6VPcn33UH".into();
    let (registry, program) = load("drift.json", &value.to_string());
    assert_eq!((program.name.as_str(), program.version.as_deref()), ("drift", Some("2.162.0")));
    // sha256("global:<snake_case name>")[..8], computed with `shasum -a 256`.
    for (name, expected) in [
        ("initializeUser", [111, 17, 185, 250, 60, 122, 38, 254]),
        ("deposit", [242, 35, 198, 137, 82, 225, 242, 182]),
        ("cancelOrders", [238, 225, 95, 158, 227, 103, 8, 194]),
        ("updateUserName", [135, 25, 185, 56, 165, 53, 34, 136]),
        ("modifyOrder", [47, 124, 117, 255, 201, 197, 130, 94]),
    ] {
        assert_eq!(discriminator(&program, name), expected, "{name}");
    }
    assert_eq!(
        program.instruction("modifyOrder").unwrap().signature(),
        "modifyOrder(orderId: u32 | null, modifyOrderParams: ModifyOrderParams, { state, user, authority })"
    );

    let header = "program bot\nimport drift from \"dRiftyHA39MWEi3m9aunc5MzRF1JYuBsbn6VPcn33UH\"\ncallee spl \"TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA\"\n\
                  input amount:u64\naccount state\naccount user mut\naccount stats mut\naccount authority signer\naccount vault mut\naccount wallet mut\n";
    assert_eq!(
        lower(
            &registry,
            &format!("{header}drift.deposit(0, amount, false, {{ state, user, userStats: stats, authority, spotMarketVault: vault, userTokenAccount: wallet, tokenProgram: spl }})\naccept\n")
        ),
        "invoke(drift, [read(state), write(user), write(stats), sign(authority), write(vault), write(wallet), read(spl)], \
         [u8(242),u8(35),u8(198),u8(137),u8(82),u8(225),u8(242),u8(182),u8(0),u8(0),u64(amount),u8(0)])"
    );
    // Optional enums and numbers.
    assert_eq!(
        lower(&registry, &format!("{header}drift.cancel_orders(\"perp\", 0, null, {{ state, user, authority }})\naccept\n")),
        "invoke(drift, [read(state), write(user), sign(authority)], [u8(238),u8(225),u8(95),u8(158),u8(227),u8(103),u8(8),u8(194),u8(1),u8(1),u8(1),u8(0),u8(0),u8(0)])"
    );
}

#[test]
fn legacy_and_current_idls_of_one_program_agree() {
    // Anchor's own test program, as the same IDL in both formats:
    // https://github.com/solana-foundation/anchor/blob/master/tests/declare-program/idls/external_legacy.json
    // and .../external.json (unmodified). The discriminators computed for the
    // legacy one must be the ones stored in the current one.
    let (_, legacy) = load("external_legacy.json", &fixture("external_legacy.json"));
    let (_, current) = load("external.json", &fixture("external.json"));
    assert_eq!(legacy.address, current.address);
    for old in &legacy.instructions {
        let new = current.instruction(&old.name).unwrap_or_else(|| panic!("`{}` is missing from external.json", old.name));
        assert_eq!(discriminator(&legacy, &old.name), discriminator(&current, &new.name), "{}", old.name);
        // Same accounts in the same order, once groups are flattened. Only
        // the current format records fixed addresses.
        let shape = |ix: &rootscript::idl::Instruction| -> Vec<(String, bool, SignerKind, bool)> {
            ix.accounts.iter().map(|a| (canonical_name(&a.name), a.writable, a.signer, a.optional)).collect()
        };
        assert_eq!(shape(old), shape(new), "{}", old.name);
        let types = |ix: &rootscript::idl::Instruction| ix.params().map(|arg| arg.ty.clone()).collect::<Vec<_>>();
        assert_eq!(types(old), types(new), "{}", old.name);
    }
    assert_eq!(legacy.instructions.len(), 5);
    assert_eq!(legacy.types["MyAccount"], current.types["MyAccount"]);

    // What only the current format can say.
    assert_eq!(discriminator(&current, "test_compilation_empty_composite"), [91, 1, 1, 1, 1, 1, 1, 1]);
    assert_eq!(current.instruction("test_compilation_empty_composite").unwrap().signature(), "test_compilation_empty_composite({ signer })");
    assert_eq!(
        current.instruction("test_compilation_generic_types").unwrap().signature(),
        "test_compilation_generic_types(generic_struct: unsupported<generic type GenericStruct>, { account_with_generic_field })"
    );
    // Two groups both hold a `program`, so group members are qualified.
    let names: Vec<&str> = current.instruction("update_non_instruction_composite2").unwrap().accounts.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "non_instruction_update_program",
            "non_instruction_update_with_different_ident_authority",
            "non_instruction_update_with_different_ident_my_account",
            "non_instruction_update_with_different_ident_program"
        ]
    );
}
