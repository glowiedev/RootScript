//! Loader for Codama IDLs (`"standard": "codama"`, a tree of `…Node` objects).

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value as Json;

use super::codec::{decode_base58, decode_base64, decode_hex};
use super::*;
use crate::ast::{Field, Ident, Value, ValueKind};
use crate::span::Span;

pub(super) fn load(root: &Json, path: &Path) -> Result<Vec<Program>, LoadError> {
    let main = root.get("program").filter(|program| program.is_object()).ok_or_else(|| invalid("missing `program`"))?;
    let mut programs = vec![program(main, path)?];
    for extra in root.get("additionalPrograms").and_then(Json::as_array).into_iter().flatten() {
        programs.push(program(extra, path)?);
    }
    Ok(programs)
}

fn invalid(message: impl Into<String>) -> LoadError {
    LoadError::Invalid(message.into())
}

fn kind(node: &Json) -> &str {
    node.get("kind").and_then(Json::as_str).unwrap_or("")
}

fn text<'a>(node: &'a Json, key: &str) -> Option<&'a str> {
    node.get(key).and_then(Json::as_str)
}

fn list<'a>(node: &'a Json, key: &str) -> impl Iterator<Item = &'a Json> {
    node.get(key).and_then(Json::as_array).into_iter().flatten()
}

fn docs(node: &Json) -> Vec<String> {
    match node.get("docs") {
        Some(Json::String(line)) => vec![line.clone()],
        Some(Json::Array(lines)) => lines.iter().filter_map(|line| line.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    }
}

fn program(node: &Json, path: &Path) -> Result<Program, LoadError> {
    let name = text(node, "name").ok_or_else(|| invalid("a program has no `name`"))?.to_string();
    let address = text(node, "publicKey").ok_or_else(|| invalid(format!("program `{name}` has no `publicKey`")))?.to_string();

    // Types first: instruction arguments and constants may refer to them.
    let mut types = HashMap::new();
    for defined in list(node, "definedTypes") {
        if let (Some(type_name), Some(type_node)) = (text(defined, "name"), defined.get("type")) {
            types.insert(type_name.to_string(), ty(type_node, &types));
        }
    }

    let instructions = list(node, "instructions").map(|ix| instruction(ix, &types)).collect::<Result<_, _>>()?;
    Ok(Program {
        name,
        address,
        version: text(node, "version").map(str::to_string),
        docs: docs(node),
        format: IdlFormat::Codama,
        source: path.to_path_buf(),
        instructions,
        types,
    })
}

fn instruction(node: &Json, types: &HashMap<String, Type>) -> Result<Instruction, LoadError> {
    let name = text(node, "name").ok_or_else(|| invalid("an instruction has no `name`"))?.to_string();

    let accounts = list(node, "accounts")
        .map(|account| {
            let account_name = text(account, "name").ok_or_else(|| invalid(format!("an account of `{name}` has no `name`")))?;
            let default = account.get("defaultValue");
            Ok(AccountSpec {
                name: account_name.to_string(),
                docs: docs(account),
                writable: account.get("isWritable").and_then(Json::as_bool).unwrap_or(false),
                signer: signer(account.get("isSigner")),
                optional: account.get("isOptional").and_then(Json::as_bool).unwrap_or(false),
                default_address: default.filter(|value| kind(value) == "publicKeyValueNode").and_then(|value| text(value, "publicKey")).map(str::to_string),
            })
        })
        .collect::<Result<_, LoadError>>()?;

    let args = list(node, "arguments")
        .map(|arg| {
            let arg_name = text(arg, "name").ok_or_else(|| invalid(format!("an argument of `{name}` has no `name`")))?;
            let arg_type = arg.get("type").map(|node| ty(node, types)).unwrap_or_else(|| Type::Unsupported("missing type".into()));
            let default = arg.get("defaultValue").and_then(|value| value_node(value, types));
            // An argument the IDL hides is only truly hidden when its value
            // is known; otherwise the caller has to supply it.
            let hidden = default.is_some() && text(arg, "defaultValueStrategy") == Some("omitted");
            Ok(ArgSpec { name: arg_name.to_string(), docs: docs(arg), ty: arg_type, default, hidden })
        })
        .collect::<Result<_, LoadError>>()?;

    let remaining_accounts = list(node, "remainingAccounts")
        .filter_map(|remaining| {
            let value = remaining.get("value")?;
            Some(RemainingAccounts {
                name: text(value, "name")?.to_string(),
                docs: docs(remaining),
                writable: remaining.get("isWritable").and_then(Json::as_bool).unwrap_or(false),
                signer: signer(remaining.get("isSigner")),
                optional: remaining.get("isOptional").and_then(Json::as_bool).unwrap_or(false),
            })
        })
        .collect();

    Ok(Instruction {
        name,
        docs: docs(node),
        accounts,
        args,
        remaining_accounts,
        optional_account_strategy: match text(node, "optionalAccountStrategy") {
            Some("omitted") => OptionalAccountStrategy::Omitted,
            _ => OptionalAccountStrategy::ProgramId,
        },
    })
}

fn signer(value: Option<&Json>) -> SignerKind {
    match value {
        Some(Json::Bool(true)) => SignerKind::Yes,
        Some(Json::String(either)) if either == "either" => SignerKind::Either,
        _ => SignerKind::No,
    }
}

fn number(node: &Json) -> Option<NumberType> {
    match kind(node) {
        "numberTypeNode" => Some(NumberType {
            format: NumberFormat::from_name(text(node, "format")?)?,
            endian: if text(node, "endian") == Some("be") { Endian::Big } else { Endian::Little },
        }),
        // Wrappers that only add meaning, not bytes.
        "amountTypeNode" | "solAmountTypeNode" | "dateTimeTypeNode" => number(node.get("number")?),
        _ => None,
    }
}

fn ty(node: &Json, types: &HashMap<String, Type>) -> Type {
    let unsupported = |what: &str| Type::Unsupported(what.to_string());
    let child = |key: &str| node.get(key).map(|inner| Box::new(ty(inner, types)));
    let u8_type = NumberType::le(NumberFormat::U8);
    match kind(node) {
        "numberTypeNode" | "amountTypeNode" | "solAmountTypeNode" | "dateTimeTypeNode" => {
            number(node).map(Type::Number).unwrap_or_else(|| unsupported("number format"))
        }
        "booleanTypeNode" => Type::Bool(node.get("size").and_then(number).unwrap_or(u8_type)),
        "publicKeyTypeNode" => Type::PublicKey,
        "stringTypeNode" => Type::String(match text(node, "encoding") {
            Some("base16") => StringEncoding::Base16,
            Some("base58") => StringEncoding::Base58,
            Some("base64") => StringEncoding::Base64,
            _ => StringEncoding::Utf8,
        }),
        "bytesTypeNode" => Type::Bytes,
        "fixedSizeTypeNode" => match (node.get("size").and_then(Json::as_u64), child("type")) {
            (Some(size), Some(inner)) => Type::FixedSize { size: size as usize, inner },
            _ => unsupported("fixedSizeTypeNode"),
        },
        "sizePrefixTypeNode" => match (node.get("prefix").and_then(number), child("type")) {
            (Some(prefix), Some(inner)) => Type::SizePrefix { prefix, inner },
            _ => unsupported("sizePrefixTypeNode"),
        },
        "arrayTypeNode" | "setTypeNode" => {
            let count = node.get("count").and_then(|count| match kind(count) {
                "fixedCountNode" => count.get("value").and_then(Json::as_u64).map(|n| Count::Fixed(n as usize)),
                "prefixedCountNode" => count.get("prefix").and_then(number).map(Count::Prefixed),
                "remainderCountNode" => Some(Count::Remainder),
                _ => None,
            });
            match (child("item"), count) {
                (Some(item), Some(count)) => Type::Array { item, count },
                _ => unsupported("array count"),
            }
        }
        "structTypeNode" => Type::Struct(struct_fields(node, types)),
        "tupleTypeNode" => Type::Tuple(list(node, "items").map(|item| ty(item, types)).collect()),
        "optionTypeNode" => match child("item") {
            Some(item) => Type::Option {
                item,
                prefix: node.get("prefix").and_then(number).unwrap_or(u8_type),
                fixed: node.get("fixed").and_then(Json::as_bool).unwrap_or(false),
            },
            None => unsupported("optionTypeNode"),
        },
        "remainderOptionTypeNode" => child("item").map(Type::RemainderOption).unwrap_or_else(|| unsupported("remainderOptionTypeNode")),
        "zeroableOptionTypeNode" if node.get("zeroValue").is_none() => {
            child("item").map(Type::ZeroableOption).unwrap_or_else(|| unsupported("zeroableOptionTypeNode"))
        }
        "enumTypeNode" => {
            let mut next = 0u64;
            let variants = list(node, "variants")
                .filter_map(|variant| {
                    let discriminant = variant.get("discriminator").and_then(Json::as_u64).unwrap_or(next);
                    next = discriminant.wrapping_add(1);
                    let payload = match kind(variant) {
                        "enumStructVariantTypeNode" => VariantPayload::Struct(struct_fields(variant.get("struct")?, types)),
                        "enumTupleVariantTypeNode" => {
                            VariantPayload::Tuple(list(variant.get("tuple")?, "items").map(|item| ty(item, types)).collect())
                        }
                        _ => VariantPayload::None,
                    };
                    Some(EnumVariant { name: text(variant, "name")?.to_string(), discriminant, payload })
                })
                .collect();
            Type::Enum { variants, size: node.get("size").and_then(number).unwrap_or(u8_type) }
        }
        "definedTypeLinkNode" => text(node, "name").map(|name| Type::Defined(name.to_string())).unwrap_or_else(|| unsupported("type link")),
        "hiddenPrefixTypeNode" | "hiddenSuffixTypeNode" | "sentinelTypeNode" => {
            let key = match kind(node) {
                "hiddenPrefixTypeNode" => "prefix",
                "hiddenSuffixTypeNode" => "suffix",
                _ => "sentinel",
            };
            let constants: Vec<&Json> = match node.get(key) {
                Some(Json::Array(items)) => items.iter().collect(),
                Some(single) => vec![single],
                None => Vec::new(),
            };
            let mut bytes = Vec::new();
            for constant in constants {
                match constant_bytes(constant, types) {
                    Some(mut encoded) => bytes.append(&mut encoded),
                    None => return unsupported("constant value"),
                }
            }
            match child("type") {
                Some(inner) if key == "prefix" => Type::Wrapped { prefix: bytes, inner, suffix: Vec::new() },
                Some(inner) => Type::Wrapped { prefix: Vec::new(), inner, suffix: bytes },
                None => unsupported(kind(node)),
            }
        }
        other => unsupported(if other.is_empty() { "unknown type" } else { other }),
    }
}

fn struct_fields(node: &Json, types: &HashMap<String, Type>) -> Vec<StructField> {
    list(node, "fields")
        .filter_map(|field| {
            Some(StructField {
                name: text(field, "name")?.to_string(),
                ty: field.get("type").map(|node| ty(node, types)).unwrap_or_else(|| Type::Unsupported("missing type".into())),
                default: field.get("defaultValue").and_then(|value| value_node(value, types)),
            })
        })
        .collect()
}

/// Encodes a `constantValueNode` (or a bare value node holding bytes).
fn constant_bytes(node: &Json, types: &HashMap<String, Type>) -> Option<Vec<u8>> {
    match kind(node) {
        "constantValueNode" => {
            let value = value_node(node.get("value")?, types)?;
            crate::encode::encode_constant(&ty(node.get("type")?, types), &value, types).ok()
        }
        _ => match value_node(node, types)? {
            ValueKind::Bytes(bytes) => Some(bytes),
            _ => None,
        },
    }
}

/// Converts a Codama value node into a RootScript value. Returns `None` for
/// values that depend on the transaction (accounts, PDAs, resolvers, …).
fn value_node(node: &Json, types: &HashMap<String, Type>) -> Option<ValueKind> {
    let spanless = |kind: ValueKind| Value { kind, span: Span::default() };
    let items = |key: &str| list(node, key).map(|item| value_node(item, types).map(spanless)).collect::<Option<Vec<_>>>();
    Some(match kind(node) {
        "numberValueNode" => {
            let number = node.get("number")?;
            if let Some(unsigned) = number.as_u64() {
                ValueKind::Int { negative: false, magnitude: unsigned.into() }
            } else if let Some(signed) = number.as_i64() {
                ValueKind::Int { negative: signed < 0, magnitude: signed.unsigned_abs().into() }
            } else {
                ValueKind::Float(number.as_f64()?)
            }
        }
        "stringValueNode" => ValueKind::Str(text(node, "string")?.to_string()),
        "booleanValueNode" => ValueKind::Bool(node.get("boolean")?.as_bool()?),
        "publicKeyValueNode" => ValueKind::Str(text(node, "publicKey")?.to_string()),
        "bytesValueNode" => {
            let data = text(node, "data")?;
            ValueKind::Bytes(match text(node, "encoding") {
                Some("base16") => decode_hex(data)?,
                Some("base58") => decode_base58(data)?,
                Some("base64") => decode_base64(data)?,
                _ => data.as_bytes().to_vec(),
            })
        }
        "noneValueNode" => ValueKind::Null,
        "someValueNode" => value_node(node.get("value")?, types)?,
        "arrayValueNode" | "tupleValueNode" | "setValueNode" => ValueKind::Array(items("items")?),
        "structValueNode" => ValueKind::Object(
            list(node, "fields")
                .map(|field| {
                    Some(Field {
                        key: Ident { name: text(field, "name")?.to_string(), span: Span::default() },
                        value: spanless(value_node(field.get("value")?, types)?),
                        shorthand: false,
                    })
                })
                .collect::<Option<_>>()?,
        ),
        "enumValueNode" => {
            let variant = text(node, "variant")?.to_string();
            match node.get("value").map(|value| (kind(value), value_node(value, types))) {
                None => ValueKind::Str(variant),
                Some(("structValueNode", Some(ValueKind::Object(mut fields)))) => {
                    let key = Ident { name: "__kind".into(), span: Span::default() };
                    fields.insert(0, Field { key, value: spanless(ValueKind::Str(variant)), shorthand: false });
                    ValueKind::Object(fields)
                }
                Some(("tupleValueNode", Some(tuple @ ValueKind::Array(_)))) => ValueKind::Object(vec![
                    Field { key: Ident { name: "__kind".into(), span: Span::default() }, value: spanless(ValueKind::Str(variant)), shorthand: false },
                    Field { key: Ident { name: "fields".into(), span: Span::default() }, value: spanless(tuple), shorthand: false },
                ]),
                _ => return None,
            }
        }
        "constantValueNode" => ValueKind::Bytes(constant_bytes(node, types)?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn load_one(json: &str) -> Program {
        let json: Json = serde_json::from_str(json).unwrap();
        load(&json, &PathBuf::from("idls/test.json")).unwrap().remove(0)
    }

    #[test]
    fn loads_the_memo_idl() {
        let program = load_one(include_str!("../../../../examples/memo/idls/memo.json"));
        assert_eq!(program.name, "memo");
        assert_eq!(program.address, "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr");
        assert_eq!(program.format, IdlFormat::Codama);
        let add_memo = program.instruction("addMemo").unwrap();
        assert!(add_memo.accounts.is_empty());
        assert_eq!(add_memo.args.len(), 1);
        assert_eq!(add_memo.args[0].ty, Type::String(StringEncoding::Utf8));
        assert_eq!(add_memo.remaining_accounts.len(), 1);
        let signers = &add_memo.remaining_accounts[0];
        assert_eq!((signers.name.as_str(), signers.signer, signers.optional, signers.writable), ("signers", SignerKind::Yes, true, false));
        assert_eq!(add_memo.signature(), "addMemo(memo: string, { signers?: [] })");
    }

    #[test]
    fn loads_accounts_arguments_and_types() {
        let program = load_one(
            r#"{"kind":"rootNode","standard":"codama","program":{"kind":"programNode","name":"demo",
            "publicKey":"11111111111111111111111111111111",
            "definedTypes":[{"kind":"definedTypeNode","name":"side","type":{"kind":"enumTypeNode","variants":[
                {"kind":"enumEmptyVariantTypeNode","name":"buy"},{"kind":"enumEmptyVariantTypeNode","name":"sell","discriminator":5},
                {"kind":"enumEmptyVariantTypeNode","name":"hold"}],"size":{"kind":"numberTypeNode","format":"u8","endian":"le"}}}],
            "instructions":[{"kind":"instructionNode","name":"trade","optionalAccountStrategy":"omitted",
              "accounts":[
                {"kind":"instructionAccountNode","name":"payer","isWritable":true,"isSigner":true},
                {"kind":"instructionAccountNode","name":"owner","isWritable":false,"isSigner":"either","isOptional":true},
                {"kind":"instructionAccountNode","name":"systemProgram","isWritable":false,"isSigner":false,
                 "defaultValue":{"kind":"publicKeyValueNode","publicKey":"11111111111111111111111111111111"}}],
              "arguments":[
                {"kind":"instructionArgumentNode","name":"discriminator","type":{"kind":"numberTypeNode","format":"u8","endian":"le"},
                 "defaultValue":{"kind":"numberValueNode","number":3},"defaultValueStrategy":"omitted"},
                {"kind":"instructionArgumentNode","name":"amount","type":{"kind":"amountTypeNode","decimals":9,"unit":"SOL","number":{"kind":"numberTypeNode","format":"u64","endian":"le"}}},
                {"kind":"instructionArgumentNode","name":"side","type":{"kind":"definedTypeLinkNode","name":"side"}},
                {"kind":"instructionArgumentNode","name":"note","type":{"kind":"sizePrefixTypeNode","type":{"kind":"stringTypeNode","encoding":"utf8"},
                 "prefix":{"kind":"numberTypeNode","format":"u32","endian":"le"}},"defaultValue":{"kind":"stringValueNode","string":""}},
                {"kind":"instructionArgumentNode","name":"tag","type":{"kind":"hiddenPrefixTypeNode","type":{"kind":"numberTypeNode","format":"u16","endian":"be"},
                 "prefix":[{"kind":"constantValueNode","type":{"kind":"bytesTypeNode"},"value":{"kind":"bytesValueNode","data":"ff00","encoding":"base16"}}]}},
                {"kind":"instructionArgumentNode","name":"bump","type":{"kind":"numberTypeNode","format":"u8","endian":"le"},
                 "defaultValue":{"kind":"accountBumpValueNode","name":"owner"},"defaultValueStrategy":"omitted"},
                {"kind":"instructionArgumentNode","name":"odd","type":{"kind":"mapTypeNode"}}]}]}}"#,
        );
        let trade = program.instruction("trade").unwrap();
        assert_eq!(trade.optional_account_strategy, OptionalAccountStrategy::Omitted);
        let flags: Vec<(bool, SignerKind, bool, bool)> = trade.accounts.iter().map(|a| (a.writable, a.signer, a.optional, a.is_required())).collect();
        assert_eq!(
            flags,
            [(true, SignerKind::Yes, false, true), (false, SignerKind::Either, true, false), (false, SignerKind::No, false, false)]
        );
        assert_eq!(trade.accounts[2].default_address.as_deref(), Some("11111111111111111111111111111111"));

        // The discriminator is hidden; `bump` is not, because its value
        // cannot be known at compile time.
        let params: Vec<&str> = trade.params().map(|arg| arg.name.as_str()).collect();
        assert_eq!(params, ["amount", "side", "note", "tag", "bump", "odd"]);
        assert_eq!(trade.args[0].default, Some(ValueKind::Int { negative: false, magnitude: 3 }));
        assert_eq!(trade.args[1].ty, Type::Number(NumberType::le(NumberFormat::U64)));
        assert_eq!(trade.args[2].ty, Type::Defined("side".into()));
        assert_eq!(trade.args[3].default, Some(ValueKind::Str(String::new())));
        assert_eq!(
            trade.args[4].ty,
            Type::Wrapped {
                prefix: vec![0xff, 0x00],
                inner: Box::new(Type::Number(NumberType { format: NumberFormat::U16, endian: Endian::Big })),
                suffix: vec![]
            }
        );
        assert_eq!(trade.args[6].ty, Type::Unsupported("mapTypeNode".into()));

        let Type::Enum { variants, .. } = &program.types["side"] else { panic!() };
        let tags: Vec<(&str, u64)> = variants.iter().map(|v| (v.name.as_str(), v.discriminant)).collect();
        assert_eq!(tags, [("buy", 0), ("sell", 5), ("hold", 6)]);
        assert_eq!(trade.signature(), "trade(amount: u64, side: side, note?: string, tag: u16, bump: u8, odd: unsupported<mapTypeNode>, { payer, owner?, systemProgram? })");
    }

    #[test]
    fn a_maximal_enum_discriminator_does_not_overflow() {
        let program = load_one(
            r#"{"kind":"rootNode","program":{"kind":"programNode","name":"x","publicKey":"11111111111111111111111111111111","instructions":[],
            "definedTypes":[{"kind":"definedTypeNode","name":"e","type":{"kind":"enumTypeNode","variants":[
              {"kind":"enumEmptyVariantTypeNode","name":"a","discriminator":18446744073709551615},{"kind":"enumEmptyVariantTypeNode","name":"b"}]}}]}}"#,
        );
        let Type::Enum { variants, .. } = &program.types["e"] else { panic!() };
        assert_eq!((variants[0].discriminant, variants[1].discriminant), (u64::MAX, 0));
    }

    #[test]
    fn requires_a_program_address() {
        let json: Json = serde_json::from_str(r#"{"kind":"rootNode","program":{"kind":"programNode","name":"x","instructions":[]}}"#).unwrap();
        let Err(LoadError::Invalid(message)) = load(&json, Path::new("x.json")) else { panic!() };
        assert_eq!(message, "program `x` has no `publicKey`");
    }
}
