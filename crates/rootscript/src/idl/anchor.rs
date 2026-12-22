//! Loader for Anchor IDLs.
//!
//! Anchor has written two generations of IDL, told apart the way Anchor's
//! own converter (`anchor_lang_idl::convert::convert_idl`) does it: an IDL
//! with a `metadata.spec` is the current format, anything else is legacy.
//!
//! - Current (Anchor 0.30 and later): the program is `metadata.name` at the
//!   top-level `address`, names are snake_case, accounts have `writable`,
//!   `signer`, `optional` and `address`, and every instruction stores its
//!   `discriminator` bytes.
//! - Legacy (earlier Anchor, and Shank, which writes the same shape): the
//!   program is the top-level `name` at `metadata.address`, names are
//!   camelCase, accounts have `isMut`, `isSigner` and `isOptional`, keys are
//!   `publicKey` and `defined` is a bare string. Anchor identifies an
//!   instruction by the first 8 bytes of `sha256("global:<snake_case name>")`;
//!   Shank IDLs (`metadata.origin: "shank"`) give a `discriminant` instead.
//!   Account and event structs live outside `types` but are types all the
//!   same.
//!
//! Instruction data is Borsh: the discriminator, then each argument in
//! order. A type that cannot be encoded exactly (`u256`, generics, maps,
//! shapes this loader does not know) becomes [`Type::Unsupported`], which
//! only fails a call that passes a value of that type. A missing or broken
//! required piece (a name, the program id, an instruction's discriminator)
//! makes the whole file invalid.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value as Json;
use sha2::{Digest, Sha256};

use super::*;
use crate::ast::ValueKind;

/// The only `metadata.spec` there is so far.
const SPEC: &str = "0.1.0";

const U8: NumberType = NumberType::le(NumberFormat::U8);
const U32: NumberType = NumberType::le(NumberFormat::U32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Generation {
    Current,
    Legacy,
}

pub(super) fn load(root: &Json, path: &Path) -> Result<Program, LoadError> {
    let metadata = root.get("metadata").filter(|metadata| metadata.is_object());
    let generation = match metadata.and_then(|metadata| metadata.get("spec")) {
        None | Some(Json::Null) => Generation::Legacy,
        Some(Json::String(spec)) if spec == SPEC => Generation::Current,
        Some(Json::String(spec)) => return Err(invalid(format!("unsupported Anchor IDL spec `{spec}` (RootScript reads spec {SPEC})"))),
        Some(_) => return Err(invalid("`metadata.spec` is not a string")),
    };
    let (name, version) = match generation {
        Generation::Current => {
            let name = metadata.and_then(|metadata| text(metadata, "name")).ok_or_else(|| invalid("missing `metadata.name`"))?;
            (name, metadata.and_then(|metadata| text(metadata, "version")))
        }
        Generation::Legacy => match text(root, "name") {
            Some(name) => (name, text(root, "version")),
            // Shaped like a current IDL, but without the marker that says so.
            None if metadata.and_then(|metadata| metadata.get("name")).is_some() => {
                return Err(invalid(format!("missing `metadata.spec` (IDLs from Anchor 0.30 and later have `\"spec\": \"{SPEC}\"`)")))
            }
            None => return Err(invalid("missing `name`")),
        },
    };
    let address = address(root, metadata, name)?;
    let shank = metadata.and_then(|metadata| text(metadata, "origin")) == Some("shank");

    let types = types(root)?;
    let instructions = array(root, "instructions", "the IDL")?.iter().map(|ix| instruction(ix, generation, shank)).collect::<Result<_, _>>()?;
    Ok(Program {
        name: name.to_string(),
        address,
        version: version.map(str::to_string),
        docs: docs(root),
        format: IdlFormat::Anchor,
        source: path.to_path_buf(),
        instructions,
        types,
    })
}

fn invalid(message: impl Into<String>) -> LoadError {
    LoadError::Invalid(message.into())
}

fn text<'a>(node: &'a Json, key: &str) -> Option<&'a str> {
    node.get(key).and_then(Json::as_str)
}

fn list<'a>(node: &'a Json, key: &str) -> impl Iterator<Item = &'a Json> {
    node.get(key).and_then(Json::as_array).into_iter().flatten()
}

/// The array at `key`, which may be left out. `owner` names its holder in
/// the error message.
fn array<'a>(node: &'a Json, key: &str, owner: &str) -> Result<&'a [Json], LoadError> {
    match node.get(key) {
        None | Some(Json::Null) => Ok(&[]),
        Some(Json::Array(items)) => Ok(items),
        Some(_) => Err(invalid(format!("`{key}` of {owner} is not an array"))),
    }
}

fn docs(node: &Json) -> Vec<String> {
    match node.get("docs") {
        Some(Json::String(line)) => vec![line.clone()],
        Some(Json::Array(lines)) => lines.iter().filter_map(|line| line.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    }
}

/// The program id: the top-level `address` (current IDLs, and the place to
/// add one by hand) or `metadata.address` (legacy IDLs).
fn address(root: &Json, metadata: Option<&Json>, name: &str) -> Result<String, LoadError> {
    fn read<'a>(node: Option<&'a Json>, what: &str) -> Result<Option<&'a str>, LoadError> {
        match node.and_then(|node| node.get("address")) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::String(address)) => Ok(Some(address.as_str())),
            Some(_) => Err(invalid(format!("`{what}` is not a string"))),
        }
    }
    match (read(Some(root), "address")?, read(metadata, "metadata.address")?) {
        (Some(top), Some(meta)) if top != meta => Err(invalid(format!("`address` ({top}) and `metadata.address` ({meta}) disagree"))),
        (Some(address), _) | (None, Some(address)) => Ok(address.to_string()),
        (None, None) => Err(invalid(format!(
            "program `{name}` has no address; add a top-level `\"address\": \"<program id>\"` to the IDL (imports are matched by program id)"
        ))),
    }
}

fn instruction(node: &Json, generation: Generation, shank: bool) -> Result<Instruction, LoadError> {
    let name = text(node, "name").ok_or_else(|| invalid("an instruction has no `name`"))?;
    let owner = format!("`{name}`");

    let items = array(node, "accounts", &owner)?;
    let mut accounts = Vec::new();
    flatten_accounts(items, name, None, has_duplicate_names(items), &mut accounts)?;

    let mut args = vec![ArgSpec {
        name: "discriminator".into(),
        docs: Vec::new(),
        ty: Type::Bytes,
        default: Some(ValueKind::Bytes(discriminator(node, name, generation, shank)?)),
        hidden: true,
    }];
    for arg in array(node, "args", &owner)? {
        let arg_name = text(arg, "name").ok_or_else(|| invalid(format!("an argument of `{name}` has no `name`")))?;
        let arg_type = arg.get("type").filter(|ty| !ty.is_null()).ok_or_else(|| invalid(format!("argument `{arg_name}` of `{name}` has no `type`")))?;
        args.push(ArgSpec { name: arg_name.to_string(), docs: docs(arg), ty: ty(arg_type), default: None, hidden: false });
    }

    Ok(Instruction {
        name: name.to_string(),
        docs: docs(node),
        accounts,
        args,
        remaining_accounts: Vec::new(),
        // Anchor passes the program's own id for a missing optional account.
        // Shank marks the instructions that predate that convention.
        optional_account_strategy: match node.get("legacyOptionalAccountsStrategy") {
            Some(Json::Bool(true)) => OptionalAccountStrategy::Omitted,
            _ => OptionalAccountStrategy::ProgramId,
        },
    })
}

/// The bytes that open the instruction's data.
fn discriminator(node: &Json, name: &str, generation: Generation, shank: bool) -> Result<Vec<u8>, LoadError> {
    if let Some(bytes) = node.get("discriminator").filter(|bytes| !bytes.is_null()) {
        return bytes
            .as_array()
            .and_then(|bytes| bytes.iter().map(|byte| byte.as_u64().and_then(|byte| u8::try_from(byte).ok())).collect())
            .ok_or_else(|| invalid(format!("the `discriminator` of `{name}` is not a list of bytes")));
    }
    if generation == Generation::Current {
        return Err(invalid(format!("instruction `{name}` has no `discriminator`")));
    }
    // Shank: `"discriminant": { "type": "u8", "value": 3 }`.
    if let Some(discriminant) = node.get("discriminant").filter(|discriminant| !discriminant.is_null()) {
        let encoded = match (discriminant.get("type").map(ty), discriminant.get("value").and_then(Json::as_u64)) {
            (Some(number @ Type::Number(_)), Some(value)) => {
                crate::encode::encode_constant(&number, &ValueKind::Int { negative: false, magnitude: value.into() }, &HashMap::new()).ok()
            }
            _ => None,
        };
        return encoded.ok_or_else(|| invalid(format!("the `discriminant` of `{name}` is not a number type and a value that fits it")));
    }
    if shank {
        return Err(invalid(format!("instruction `{name}` has no `discriminant`")));
    }
    Ok(sighash("global", &snake_case(name)))
}

/// The first 8 bytes of `sha256("<namespace>:<name>")`, which is how Anchor
/// derives a discriminator from a name.
fn sighash(namespace: &str, name: &str) -> Vec<u8> {
    Sha256::digest(format!("{namespace}:{name}").as_bytes())[..8].to_vec()
}

/// Turns a legacy camelCase instruction name back into the snake_case Rust
/// function name that Anchor hashed, the way Anchor's TypeScript client
/// (`snake-case`) and Codama do: a word starts at a capital that follows a
/// lower-case letter or digit (`burnV2` → `burn_v2`) and at the last
/// capital of an acronym (`setHTTPConfig` → `set_http_config`), and
/// anything but ASCII letters and digits separates words.
///
/// Anchor's Rust converter (`heck` 0.3) agrees except after a single capital
/// followed by digits: `swapV2X` is `swap_v2_x` here and `swap_v2x` there.
/// This rule is the one that inverts the conversion Anchor wrote the name
/// with.
fn snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        // A non-empty word means the previous character is a letter or digit.
        if !word.is_empty() && c.is_ascii_uppercase() {
            let previous = chars[i - 1];
            let acronym_ends = previous.is_ascii_uppercase() && chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if previous.is_ascii_lowercase() || previous.is_ascii_digit() || acronym_ends {
                words.push(std::mem::take(&mut word));
            }
        }
        word.push(c.to_ascii_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words.join("_")
}

/// Whether two accounts of an instruction, groups flattened, share a name.
fn has_duplicate_names(items: &[Json]) -> bool {
    fn names<'a>(items: &'a [Json], out: &mut Vec<&'a str>) {
        for item in items {
            match item.get("accounts").and_then(Json::as_array) {
                Some(members) => names(members, out),
                None => out.extend(text(item, "name")),
            }
        }
    }
    let mut all = Vec::new();
    names(items, &mut all);
    let mut seen = HashSet::new();
    !all.into_iter().all(|name| seen.insert(canonical_name(name)))
}

/// Appends the accounts of `items` to `out` in order, expanding account
/// groups (`{ "name", "accounts": [...] }`) in place. When flattening would
/// leave two accounts with one name, `qualify` prefixes the accounts of
/// each group with the group's name, as Codama does: `update.authority`
/// becomes `update_authority`.
fn flatten_accounts(items: &[Json], instruction: &str, prefix: Option<&str>, qualify: bool, out: &mut Vec<AccountSpec>) -> Result<(), LoadError> {
    for item in items {
        let name = text(item, "name").ok_or_else(|| invalid(format!("an account of `{instruction}` has no `name`")))?;
        let name = match prefix {
            Some(prefix) => format!("{prefix}_{name}"),
            None => name.to_string(),
        };
        if let Some(members) = item.get("accounts") {
            let Json::Array(members) = members else {
                return Err(invalid(format!("`accounts` of account group `{name}` in `{instruction}` is not an array")));
            };
            flatten_accounts(members, instruction, qualify.then_some(name.as_str()), qualify, out)?;
            continue;
        }

        let flag = |keys: &[&str]| -> Result<bool, LoadError> {
            let mut set = false;
            for key in keys {
                match item.get(*key) {
                    None | Some(Json::Null) => {}
                    Some(Json::Bool(value)) => set |= *value,
                    Some(_) => return Err(invalid(format!("`{key}` of account `{name}` in `{instruction}` is not `true` or `false`"))),
                }
            }
            Ok(set)
        };
        let signer = if flag(&["isOptionalSigner"])? {
            SignerKind::Either
        } else if flag(&["signer", "isSigner"])? {
            SignerKind::Yes
        } else {
            SignerKind::No
        };
        let default_address = match item.get("address") {
            None | Some(Json::Null) => None,
            Some(Json::String(address)) => Some(address.clone()),
            Some(_) => return Err(invalid(format!("`address` of account `{name}` in `{instruction}` is not a string"))),
        };
        let mut account_docs = docs(item);
        if account_docs.is_empty() {
            // Shank's older spelling.
            account_docs.extend(text(item, "desc").map(str::to_string));
        }
        out.push(AccountSpec {
            writable: flag(&["writable", "isMut"])?,
            signer,
            optional: flag(&["optional", "isOptional"])?,
            default_address,
            docs: account_docs,
            name,
        });
    }
    Ok(())
}

/// The named types instruction arguments can refer to.
fn types(root: &Json) -> Result<HashMap<String, Type>, LoadError> {
    let mut types = HashMap::new();
    for definition in array(root, "types", "the IDL")? {
        let name = text(definition, "name").ok_or_else(|| invalid("a type definition has no `name`"))?;
        let body = definition.get("type").filter(|body| body.is_object()).ok_or_else(|| invalid(format!("type `{name}` has no `type`")))?;
        types.insert(name.to_string(), type_definition(definition, body));
    }
    // Legacy IDLs define account and event structs in their own sections.
    // Current IDLs only list names and discriminators there.
    for definition in list(root, "accounts").chain(list(root, "events")) {
        let Some(name) = text(definition, "name") else { continue };
        let ty = match (definition.get("type"), definition.get("fields")) {
            (Some(body), _) if body.is_object() => type_definition(definition, body),
            (_, Some(fields)) => match self::fields(Some(fields)) {
                Some(Fields::Named(fields)) => Type::Struct(fields),
                _ => continue,
            },
            _ => continue,
        };
        types.entry(name.to_string()).or_insert(ty);
    }
    Ok(types)
}

fn type_definition(definition: &Json, body: &Json) -> Type {
    // Instruction arguments are always Borsh. `bytemuck` describes how a
    // zero-copy account is laid out, which does not matter here, but a
    // custom serialization means the fields do not tell the encoding.
    match definition.get("serialization") {
        None | Some(Json::Null) => {}
        Some(Json::String(serialization)) if matches!(serialization.as_str(), "borsh" | "bytemuck" | "bytemuckunsafe") => {}
        Some(_) => return Type::Unsupported("custom serialization".into()),
    }
    match text(body, "kind").unwrap_or("") {
        "struct" => match fields(body.get("fields")) {
            Some(Fields::Named(fields)) => Type::Struct(fields),
            Some(Fields::Tuple(items)) => Type::Tuple(items),
            None => Type::Unsupported("struct fields".into()),
        },
        "enum" => enumeration(body),
        // `type` is the current spelling of an alias, `alias` the legacy one.
        "type" => body.get("alias").map(ty).unwrap_or_else(|| Type::Unsupported("type alias".into())),
        "alias" => body.get("value").map(ty).unwrap_or_else(|| Type::Unsupported("type alias".into())),
        "" => Type::Unsupported("type definition".into()),
        other => Type::Unsupported(format!("{other} type")),
    }
}

enum Fields {
    Named(Vec<StructField>),
    Tuple(Vec<Type>),
}

/// Struct or variant fields: `{ "name", "type" }` objects, or a bare list of
/// types for tuple structs and variants. Leaving them out means none.
/// `None` for anything else, including a mix of the two.
fn fields(node: Option<&Json>) -> Option<Fields> {
    let items = match node {
        None | Some(Json::Null) => return Some(Fields::Named(Vec::new())),
        Some(Json::Array(items)) => items,
        Some(_) => return None,
    };
    let is_named = |item: &Json| item.get("name").is_some_and(Json::is_string) && item.get("type").is_some();
    if items.iter().all(is_named) {
        let field = |item: &Json| StructField { name: text(item, "name").unwrap_or_default().to_string(), ty: ty(&item["type"]), default: None };
        Some(Fields::Named(items.iter().map(field).collect()))
    } else if !items.iter().any(is_named) {
        Some(Fields::Tuple(items.iter().map(ty).collect()))
    } else {
        None
    }
}

/// A Borsh enum: a `u8` variant index, then the variant's fields.
fn enumeration(body: &Json) -> Type {
    let Some(variants) = body.get("variants").and_then(Json::as_array) else {
        return Type::Unsupported("enum variants".into());
    };
    let mut out = Vec::with_capacity(variants.len());
    for (index, variant) in variants.iter().enumerate() {
        let Some(name) = text(variant, "name") else {
            return Type::Unsupported("enum variant without a name".into());
        };
        let payload = match fields(variant.get("fields")) {
            Some(Fields::Named(fields)) if fields.is_empty() => VariantPayload::None,
            Some(Fields::Named(fields)) => VariantPayload::Struct(fields),
            Some(Fields::Tuple(items)) => VariantPayload::Tuple(items),
            None => return Type::Unsupported(format!("fields of variant {name}")),
        };
        out.push(EnumVariant { name: name.to_string(), discriminant: index as u64, payload });
    }
    Type::Enum { variants: out, size: U8 }
}

/// Maps an Anchor type to its Borsh encoding.
fn ty(node: &Json) -> Type {
    let unsupported = |what: &str| Type::Unsupported(what.to_string());
    let object = match node {
        Json::String(name) => {
            return match name.as_str() {
                "bool" => Type::Bool(U8),
                "pubkey" | "publicKey" => Type::PublicKey,
                "string" => Type::SizePrefix { prefix: U32, inner: Box::new(Type::String(StringEncoding::Utf8)) },
                "bytes" => Type::SizePrefix { prefix: U32, inner: Box::new(Type::Bytes) },
                // u256 and i256 are not number formats the model knows.
                other => NumberFormat::from_name(other).map(|format| Type::Number(NumberType::le(format))).unwrap_or_else(|| unsupported(other)),
            };
        }
        Json::Object(object) => object,
        _ => return unsupported("unknown type"),
    };
    // Every Anchor type object has exactly one key. Extra keys (Codama's
    // `prefix`, `fixed` or `size` extensions) would change the encoding.
    let mut entries = object.iter();
    let (Some((key, value)), None) = (entries.next(), entries.next()) else {
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        return Type::Unsupported(if keys.is_empty() { "empty type".into() } else { format!("type with keys {}", keys.join(", ")) });
    };
    match key.as_str() {
        "vec" => Type::Array { item: Box::new(ty(value)), count: Count::Prefixed(U32) },
        "option" => Type::Option { item: Box::new(ty(value)), prefix: U8, fixed: false },
        // SPL's `COption`: a u32 tag, and the value's room even when absent.
        "coption" => Type::Option { item: Box::new(ty(value)), prefix: U32, fixed: true },
        "array" => match value.as_array().map(Vec::as_slice) {
            Some([item, length]) => match (length.as_u64().and_then(|n| usize::try_from(n).ok()), length.get("generic").and_then(Json::as_str)) {
                (Some(length), _) => Type::Array { item: Box::new(ty(item)), count: Count::Fixed(length) },
                (None, Some(generic)) => Type::Unsupported(format!("array of length {generic}")),
                (None, None) => unsupported("array length"),
            },
            _ => unsupported("array"),
        },
        // Shank's tuples.
        "tuple" => match value.as_array() {
            Some(items) => Type::Tuple(items.iter().map(ty).collect()),
            None => unsupported("tuple"),
        },
        "defined" => match value {
            Json::String(name) => Type::Defined(name.clone()),
            _ => match (text(value, "name"), value.get("generics").and_then(Json::as_array)) {
                (Some(name), None) => Type::Defined(name.to_string()),
                (Some(name), Some(generics)) if generics.is_empty() => Type::Defined(name.to_string()),
                (Some(name), Some(_)) => Type::Unsupported(format!("generic type {name}")),
                (None, _) => unsupported("defined type without a name"),
            },
        },
        "generic" => Type::Unsupported(format!("generic {}", value.as_str().unwrap_or("type"))),
        // `genericLenArray`, `definedWithTypeArgs`, Shank's maps and sets, …
        other => unsupported(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const ADDRESS: &str = "11111111111111111111111111111111";

    fn try_load(json: &str) -> Result<Program, LoadError> {
        let json: Json = serde_json::from_str(json).unwrap_or_else(|error| panic!("bad test JSON ({error}): {json}"));
        load(&json, &PathBuf::from("idls/test.json"))
    }

    fn load_one(json: &str) -> Program {
        try_load(json).unwrap()
    }

    fn error(json: &str) -> String {
        match try_load(json) {
            Err(LoadError::Invalid(message)) => message,
            other => panic!("expected an invalid IDL, got {other:?}"),
        }
    }

    /// A current-format IDL with these instructions and types.
    fn current(instructions: &str, types: &str) -> String {
        format!(r#"{{"address":"{ADDRESS}","metadata":{{"name":"demo","version":"0.1.0","spec":"0.1.0"}},"instructions":[{instructions}],"types":[{types}]}}"#)
    }

    /// A legacy IDL with these instructions and types.
    fn legacy(instructions: &str, types: &str) -> String {
        format!(r#"{{"version":"0.1.0","name":"demo","instructions":[{instructions}],"types":[{types}],"metadata":{{"address":"{ADDRESS}"}}}}"#)
    }

    /// The type of argument `x` in an instruction that takes `x: <json>`,
    /// next to type definitions `types`.
    fn arg_type(json: &str, types: &str) -> Type {
        let program = load_one(&current(&format!(r#"{{"name":"f","discriminator":[1],"accounts":[],"args":[{{"name":"x","type":{json}}}]}}"#), types));
        program.instructions[0].args[1].ty.clone()
    }

    fn number(format: NumberFormat) -> Type {
        Type::Number(NumberType::le(format))
    }

    fn discriminator_of(instruction: &Instruction) -> &[u8] {
        let arg = &instruction.args[0];
        assert!(arg.name == "discriminator" && arg.hidden && arg.ty == Type::Bytes, "{arg:?}");
        match &arg.default {
            Some(ValueKind::Bytes(bytes)) => bytes,
            other => panic!("{other:?}"),
        }
    }

    type Flags<'a> = (&'a str, bool, SignerKind, bool, Option<&'a str>);

    fn flags(instruction: &Instruction) -> Vec<Flags<'_>> {
        instruction.accounts.iter().map(|a| (a.name.as_str(), a.writable, a.signer, a.optional, a.default_address.as_deref())).collect()
    }

    #[test]
    fn loads_a_current_idl() {
        let program = load_one(
            r#"{"address":"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr","metadata":{"name":"vault","version":"1.2.3","spec":"0.1.0","description":"x"},
            "docs":["A vault."],
            "instructions":[{"name":"initialize","docs":["Opens the vault."],"discriminator":[175,175,109,31,13,152,155,237],
              "accounts":[
                {"name":"payer","docs":["Pays rent."],"writable":true,"signer":true},
                {"name":"state","writable":true,"pda":{"seeds":[{"kind":"const","value":[115]},{"kind":"account","path":"payer"}]}},
                {"name":"fee_receiver","writable":true,"optional":true},
                {"name":"system_program","address":"11111111111111111111111111111111"}],
              "args":[{"name":"amount","docs":["Lamports."],"type":"u64"},{"name":"label","type":"string"}],
              "returns":"u64"}],
            "accounts":[{"name":"State","discriminator":[216,146,107,94,104,75,182,177]}],
            "types":[{"name":"State","type":{"kind":"struct","fields":[{"name":"amount","type":"u64"}]}}]}"#,
        );
        assert_eq!((program.name.as_str(), program.address.as_str()), ("vault", "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"));
        assert_eq!((program.version.as_deref(), program.format, program.docs.as_slice()), (Some("1.2.3"), IdlFormat::Anchor, ["A vault.".to_string()].as_slice()));
        assert_eq!(program.source, PathBuf::from("idls/test.json"));
        assert_eq!(program.types["State"], Type::Struct(vec![StructField { name: "amount".into(), ty: number(NumberFormat::U64), default: None }]));

        let ix = program.instruction("initialize").unwrap();
        assert_eq!(ix.docs, ["Opens the vault."]);
        assert_eq!(discriminator_of(ix), [175, 175, 109, 31, 13, 152, 155, 237]);
        assert_eq!(
            flags(ix),
            [
                ("payer", true, SignerKind::Yes, false, None),
                ("state", true, SignerKind::No, false, None),
                ("fee_receiver", true, SignerKind::No, true, None),
                ("system_program", false, SignerKind::No, false, Some(ADDRESS)),
            ]
        );
        assert_eq!(ix.accounts[0].docs, ["Pays rent."]);
        assert_eq!((ix.args[1].name.as_str(), &ix.args[1].ty, ix.args[1].hidden, &ix.args[1].default), ("amount", &number(NumberFormat::U64), false, &None));
        assert_eq!(ix.args[1].docs, ["Lamports."]);
        assert_eq!(ix.optional_account_strategy, OptionalAccountStrategy::ProgramId);
        assert!(ix.remaining_accounts.is_empty());
        assert_eq!(ix.signature(), "initialize(amount: u64, label: string, { payer, state, fee_receiver?, system_program? })");
    }

    #[test]
    fn flattens_account_groups_in_order() {
        let program = load_one(&current(
            r#"{"name":"a","discriminator":[1],"accounts":[
                {"name":"first","signer":true},
                {"name":"update","accounts":[{"name":"authority","signer":true},{"name":"inner","accounts":[{"name":"deep","writable":true}]},{"name":"nothing","accounts":[]}]},
                {"name":"last"}],"args":[]},
               {"name":"b","discriminator":[2],"accounts":[
                {"name":"authority","signer":true},
                {"name":"update","accounts":[{"name":"authority"},{"name":"inner","accounts":[{"name":"my_account","writable":true}]}]},
                {"name":"other","accounts":[{"name":"myAccount"}]}],"args":[]}"#,
            "",
        ));
        let names = |ix: &Instruction| ix.accounts.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&program.instructions[0]), ["first", "authority", "deep", "last"]);
        assert_eq!(flags(&program.instructions[0])[2], ("deep", true, SignerKind::No, false, None));
        // Flattening `b` as is would give two `authority` accounts (and a
        // `my_account` and a `myAccount`), so group members are qualified.
        assert_eq!(names(&program.instructions[1]), ["authority", "update_authority", "update_inner_my_account", "other_myAccount"]);
    }

    #[test]
    fn loads_a_legacy_idl() {
        let program = load_one(
            r#"{"version":"0.2.0","name":"exchange","docs":["Legacy."],
            "instructions":[{"name":"initializeUser","accounts":[
                {"name":"user","isMut":true,"isSigner":false},
                {"name":"authority","isMut":false,"isSigner":true,"docs":["Owner."]},
                {"name":"referrer","isMut":true,"isSigner":false,"isOptional":true},
                {"name":"group","accounts":[{"name":"state","isMut":false,"isSigner":false}]}],
              "args":[{"name":"subAccountId","type":"u16"},{"name":"owner","type":"publicKey"},{"name":"config","type":{"defined":"Config"}},
                      {"name":"side","type":{"option":{"defined":"Side"}}},{"name":"stats","type":{"defined":"UserStats"}}]}],
            "accounts":[{"name":"UserStats","type":{"kind":"struct","fields":[{"name":"volume","type":"u64"}]}}],
            "types":[{"name":"Config","type":{"kind":"struct","fields":[{"name":"maxFee","type":"u16"},{"name":"admin","type":"publicKey"}]}},
                     {"name":"Side","type":{"kind":"enum","variants":[{"name":"Bid"},{"name":"Ask"}]}},
                     {"name":"Amount","type":{"kind":"alias","value":"u64"}}],
            "events":[{"name":"Filled","fields":[{"name":"amount","type":"u64","index":false}]}],
            "errors":[{"code":6000,"name":"Nope","msg":"nope"}],
            "metadata":{"address":"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"}}"#,
        );
        assert_eq!((program.name.as_str(), program.address.as_str()), ("exchange", "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"));
        assert_eq!((program.version.as_deref(), program.docs.as_slice()), (Some("0.2.0"), ["Legacy.".to_string()].as_slice()));

        // The name stays as written; matching is case-insensitive anyway.
        let ix = program.instruction("initialize_user").unwrap();
        assert_eq!(ix.name, "initializeUser");
        // sha256("global:initialize_user")[..8], computed with `shasum -a 256`.
        assert_eq!(discriminator_of(ix), [111, 17, 185, 250, 60, 122, 38, 254]);
        assert_eq!(
            flags(ix),
            [
                ("user", true, SignerKind::No, false, None),
                ("authority", false, SignerKind::Yes, false, None),
                ("referrer", true, SignerKind::No, true, None),
                ("state", false, SignerKind::No, false, None),
            ]
        );
        assert_eq!(ix.accounts[1].docs, ["Owner."]);
        let types: Vec<&Type> = ix.params().map(|arg| &arg.ty).collect();
        assert_eq!(
            types,
            [
                &number(NumberFormat::U16),
                &Type::PublicKey,
                &Type::Defined("Config".into()),
                &Type::Option { item: Box::new(Type::Defined("Side".into())), prefix: U8, fixed: false },
                &Type::Defined("UserStats".into()),
            ]
        );
        assert_eq!(
            program.types["Config"],
            Type::Struct(vec![
                StructField { name: "maxFee".into(), ty: number(NumberFormat::U16), default: None },
                StructField { name: "admin".into(), ty: Type::PublicKey, default: None },
            ])
        );
        assert_eq!(program.types["Amount"], number(NumberFormat::U64));
        // Account and event structs are types too.
        assert_eq!(program.types["UserStats"], Type::Struct(vec![StructField { name: "volume".into(), ty: number(NumberFormat::U64), default: None }]));
        assert_eq!(program.types["Filled"], Type::Struct(vec![StructField { name: "amount".into(), ty: number(NumberFormat::U64), default: None }]));
        assert_eq!(ix.signature(), "initializeUser(subAccountId: u16, owner: pubkey, config: Config, side: Side | null, stats: UserStats, { user, authority, referrer?, state })");
    }

    #[test]
    fn legacy_discriminators_hash_the_snake_case_name() {
        // Expected bytes are sha256("global:<name>")[..8], computed with
        // `printf 'global:<name>' | shasum -a 256`.
        for (name, expected) in [
            ("initialize", [175, 175, 109, 31, 13, 152, 155, 237]),
            ("initializeUser", [111, 17, 185, 250, 60, 122, 38, 254]),
            ("cancelOrders", [238, 225, 95, 158, 227, 103, 8, 194]),
            ("initV2", [205, 240, 187, 2, 96, 196, 28, 160]),
            // Also what Metaplex's generated Bubblegum client sends.
            ("mintToCollectionV1", [153, 18, 178, 47, 197, 158, 86, 15]),
            ("setHTTPConfig", [129, 86, 27, 141, 93, 222, 194, 46]),
            ("swapV2X", [135, 64, 251, 144, 137, 130, 51, 198]),
        ] {
            let program = load_one(&legacy(&format!(r#"{{"name":"{name}","accounts":[],"args":[]}}"#), ""));
            assert_eq!(discriminator_of(&program.instructions[0]), expected, "{name}");
        }
    }

    #[test]
    fn snake_cases_legacy_names() {
        for (camel, snake) in [
            ("initialize", "initialize"),
            ("addMemo", "add_memo"),
            ("initializeUserStats", "initialize_user_stats"),
            ("burnV2", "burn_v2"),
            ("mintToCollectionV1", "mint_to_collection_v1"),
            ("decompressV1", "decompress_v1"),
            ("updateV2Config", "update_v2_config"),
            ("swapV2X", "swap_v2_x"),
            ("version2Update", "version2_update"),
            ("init2", "init2"),
            ("ab12CD34ef", "ab12_cd34ef"),
            ("setHTTPConfig", "set_http_config"),
            ("createNFTMint", "create_nft_mint"),
            ("XMLHttpRequest", "xml_http_request"),
            ("HTTPServer", "http_server"),
            ("ABC1Def", "abc1_def"),
            ("CreateMetadataAccountV3", "create_metadata_account_v3"),
            ("getX", "get_x"),
            ("already_snake", "already_snake"),
            ("fooBar_baz", "foo_bar_baz"),
            ("__private", "private"),
            ("a-b c", "a_b_c"),
            ("", ""),
        ] {
            assert_eq!(snake_case(camel), snake, "{camel}");
        }
    }

    #[test]
    fn maps_primitive_and_composite_types() {
        let utf8 = Type::SizePrefix { prefix: U32, inner: Box::new(Type::String(StringEncoding::Utf8)) };
        for (json, expected) in [
            (r#""bool""#, Type::Bool(U8)),
            (r#""u8""#, number(NumberFormat::U8)),
            (r#""u16""#, number(NumberFormat::U16)),
            (r#""u32""#, number(NumberFormat::U32)),
            (r#""u64""#, number(NumberFormat::U64)),
            (r#""u128""#, number(NumberFormat::U128)),
            (r#""i8""#, number(NumberFormat::I8)),
            (r#""i16""#, number(NumberFormat::I16)),
            (r#""i32""#, number(NumberFormat::I32)),
            (r#""i64""#, number(NumberFormat::I64)),
            (r#""i128""#, number(NumberFormat::I128)),
            (r#""f32""#, number(NumberFormat::F32)),
            (r#""f64""#, number(NumberFormat::F64)),
            (r#""pubkey""#, Type::PublicKey),
            (r#""publicKey""#, Type::PublicKey),
            (r#""string""#, utf8.clone()),
            (r#""bytes""#, Type::SizePrefix { prefix: U32, inner: Box::new(Type::Bytes) }),
            (r#"{"vec":"string"}"#, Type::Array { item: Box::new(utf8.clone()), count: Count::Prefixed(U32) }),
            (r#"{"array":["u8",32]}"#, Type::Array { item: Box::new(number(NumberFormat::U8)), count: Count::Fixed(32) }),
            (
                r#"{"array":[{"array":["u16",2]},3]}"#,
                Type::Array { item: Box::new(Type::Array { item: Box::new(number(NumberFormat::U16)), count: Count::Fixed(2) }), count: Count::Fixed(3) },
            ),
            (r#"{"option":"u64"}"#, Type::Option { item: Box::new(number(NumberFormat::U64)), prefix: U8, fixed: false }),
            (r#"{"coption":"pubkey"}"#, Type::Option { item: Box::new(Type::PublicKey), prefix: U32, fixed: true }),
            (r#"{"option":{"vec":"pubkey"}}"#, Type::Option { item: Box::new(Type::Array { item: Box::new(Type::PublicKey), count: Count::Prefixed(U32) }), prefix: U8, fixed: false }),
            (r#"{"defined":{"name":"Thing"}}"#, Type::Defined("Thing".into())),
            (r#"{"defined":{"name":"Thing","generics":[]}}"#, Type::Defined("Thing".into())),
            (r#"{"defined":"Thing"}"#, Type::Defined("Thing".into())),
            (r#"{"tuple":["u8","bool"]}"#, Type::Tuple(vec![number(NumberFormat::U8), Type::Bool(U8)])),
        ] {
            assert_eq!(arg_type(json, ""), expected, "{json}");
        }
    }

    #[test]
    fn maps_what_it_cannot_encode_to_unsupported() {
        for (json, what) in [
            (r#""u256""#, "u256"),
            (r#""i256""#, "i256"),
            (r#""usize""#, "usize"),
            (r#"{"generic":"T"}"#, "generic T"),
            (r#"{"array":["u8",{"generic":"N"}]}"#, "array of length N"),
            (r#"{"array":["u8"]}"#, "array"),
            (r#"{"array":["u8",-1]}"#, "array length"),
            (r#"{"defined":{"name":"Pair","generics":[{"kind":"type","type":"u64"}]}}"#, "generic type Pair"),
            (r#"{"defined":{}}"#, "defined type without a name"),
            (r#"{"genericLenArray":["u8","N"]}"#, "genericLenArray"),
            (r#"{"definedWithTypeArgs":{"name":"Pair","args":[]}}"#, "definedWithTypeArgs"),
            (r#"{"hashMap":["string","u8"]}"#, "hashMap"),
            (r#"{"bTreeSet":"u8"}"#, "bTreeSet"),
            (r#"{"option":"u8","fixed":true}"#, "type with keys fixed, option"),
            (r#"{}"#, "empty type"),
            ("7", "unknown type"),
        ] {
            assert_eq!(arg_type(json, ""), Type::Unsupported(what.into()), "{json}");
        }
        // Unsupported pieces stay inside the types that hold them.
        assert_eq!(
            arg_type(r#"{"vec":"u256"}"#, ""),
            Type::Array { item: Box::new(Type::Unsupported("u256".into())), count: Count::Prefixed(U32) }
        );
        assert_eq!(arg_type(r#"{"vec":"u256"}"#, "").to_string(), "unsupported<u256>[]");
    }

    #[test]
    fn maps_type_definitions() {
        let program = load_one(&current(
            "",
            r#"{"name":"Named","type":{"kind":"struct","fields":[{"name":"a","docs":["x"],"type":"u8"},{"name":"b","type":{"defined":{"name":"Tuple"}}}]}},
               {"name":"Tuple","type":{"kind":"struct","fields":["u16",{"defined":{"name":"Unit"}}]}},
               {"name":"Unit","type":{"kind":"struct"}},
               {"name":"Kind","type":{"kind":"enum","variants":[
                 {"name":"Empty"},{"name":"Braces","fields":[]},{"name":"Named","fields":[{"name":"price","type":"u64"}]},{"name":"Tuple","fields":["u8","bool"]}]}},
               {"name":"Alias","type":{"kind":"type","alias":{"array":["u64",8]}}},
               {"name":"Zero","serialization":"bytemuckunsafe","repr":{"kind":"rust","packed":true},"type":{"kind":"struct","fields":[{"name":"a","type":"u8"}]}},
               {"name":"Custom","serialization":{"custom":"x"},"type":{"kind":"struct","fields":[]}},
               {"name":"Generic","generics":[{"kind":"type","name":"T"}],"type":{"kind":"struct","fields":[{"name":"value","type":{"generic":"T"}}]}},
               {"name":"Mixed","type":{"kind":"struct","fields":[{"name":"a","type":"u8"},"u8"]}},
               {"name":"Odd","type":{"kind":"union"}},
               {"name":"Nameless","type":{"kind":"enum","variants":[{"fields":[]}]}}"#,
        ));
        let field = |name: &str, ty: Type| StructField { name: name.into(), ty, default: None };
        assert_eq!(program.types["Named"], Type::Struct(vec![field("a", number(NumberFormat::U8)), field("b", Type::Defined("Tuple".into()))]));
        assert_eq!(program.types["Tuple"], Type::Tuple(vec![number(NumberFormat::U16), Type::Defined("Unit".into())]));
        assert_eq!(program.types["Unit"], Type::Struct(Vec::new()));
        let Type::Enum { variants, size } = &program.types["Kind"] else { panic!("{:?}", program.types["Kind"]) };
        assert_eq!(*size, U8);
        let variants: Vec<(&str, u64, &VariantPayload)> = variants.iter().map(|v| (v.name.as_str(), v.discriminant, &v.payload)).collect();
        assert_eq!(
            variants,
            [
                ("Empty", 0, &VariantPayload::None),
                ("Braces", 1, &VariantPayload::None),
                ("Named", 2, &VariantPayload::Struct(vec![field("price", number(NumberFormat::U64))])),
                ("Tuple", 3, &VariantPayload::Tuple(vec![number(NumberFormat::U8), Type::Bool(U8)])),
            ]
        );
        assert_eq!(program.types["Alias"], Type::Array { item: Box::new(number(NumberFormat::U64)), count: Count::Fixed(8) });
        assert_eq!(program.types["Zero"], Type::Struct(vec![field("a", number(NumberFormat::U8))]));
        assert_eq!(program.types["Custom"], Type::Unsupported("custom serialization".into()));
        assert_eq!(program.types["Generic"], Type::Struct(vec![field("value", Type::Unsupported("generic T".into()))]));
        assert_eq!(program.types["Mixed"], Type::Unsupported("struct fields".into()));
        assert_eq!(program.types["Odd"], Type::Unsupported("union type".into()));
        assert_eq!(program.types["Nameless"], Type::Unsupported("enum variant without a name".into()));
    }

    #[test]
    fn reads_shank_idls() {
        let program = load_one(
            r#"{"version":"1.0.0","name":"metadata","metadata":{"origin":"shank","address":"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"},
            "instructions":[
              {"name":"CreateThing","accounts":[{"name":"thing","isMut":true,"isSigner":false,"desc":"The thing"},
                 {"name":"authority","isMut":false,"isSigner":false,"isOptionalSigner":true},{"name":"extra","isMut":false,"isSigner":false,"isOptional":true}],
               "args":[{"name":"args","type":{"defined":"Args"}}],"discriminant":{"type":"u8","value":33},"legacyOptionalAccountsStrategy":true},
              {"name":"Wide","accounts":[],"args":[],"discriminant":{"type":"u32","value":258}}],
            "types":[{"name":"Args","type":{"kind":"enum","variants":[{"name":"V1","fields":[{"defined":"Data"},"publicKey"]}]}},
                     {"name":"Data","type":{"kind":"struct","fields":[{"name":"rules","type":{"hashMap":["string","u8"]}}]}}]}"#,
        );
        let create = program.instruction("create_thing").unwrap();
        assert_eq!(discriminator_of(create), [33]);
        assert_eq!(create.optional_account_strategy, OptionalAccountStrategy::Omitted);
        assert_eq!(
            flags(create),
            [("thing", true, SignerKind::No, false, None), ("authority", false, SignerKind::Either, false, None), ("extra", false, SignerKind::No, true, None)]
        );
        assert_eq!(create.accounts[0].docs, ["The thing"]);
        assert_eq!(discriminator_of(&program.instructions[1]), [2, 1, 0, 0]);
        assert_eq!(program.instructions[1].optional_account_strategy, OptionalAccountStrategy::ProgramId);
        let Type::Enum { variants, .. } = &program.types["Args"] else { panic!() };
        assert_eq!(variants[0].payload, VariantPayload::Tuple(vec![Type::Defined("Data".into()), Type::PublicKey]));
        assert_eq!(program.types["Data"], Type::Struct(vec![StructField { name: "rules".into(), ty: Type::Unsupported("hashMap".into()), default: None }]));
    }

    #[test]
    fn an_explicit_discriminator_wins() {
        // Anchor 0.31 lets a program pick its own discriminators.
        let program = load_one(&current(r#"{"name":"custom","discriminator":[91],"accounts":[],"args":[]},{"name":"none","discriminator":[],"accounts":[],"args":[]}"#, ""));
        assert_eq!(discriminator_of(&program.instructions[0]), [91]);
        assert_eq!(discriminator_of(&program.instructions[1]), [] as [u8; 0]);
        let program = load_one(&legacy(r#"{"name":"initialize","discriminator":[1,2],"accounts":[],"args":[]}"#, ""));
        assert_eq!(discriminator_of(&program.instructions[0]), [1, 2]);
    }

    #[test]
    fn finds_the_program_address() {
        let base = r#""metadata":{"name":"p","version":"1","spec":"0.1.0"},"instructions":[]"#;
        let with = |extra: &str| load_one(&format!("{{{base}{extra}}}")).address;
        assert_eq!(with(&format!(r#","address":"{ADDRESS}""#)), ADDRESS);
        // A legacy IDL may be given a top-level address by hand.
        assert_eq!(load_one(&format!(r#"{{"name":"p","version":"1","address":"{ADDRESS}","instructions":[]}}"#)).address, ADDRESS);
        assert_eq!(load_one(&format!(r#"{{"name":"p","version":"1","address":"{ADDRESS}","metadata":{{"address":"{ADDRESS}"}},"instructions":[]}}"#)).address, ADDRESS);
    }

    #[test]
    fn reports_broken_idls() {
        let ix = |body: &str| current(&format!(r#"{{"name":"f","discriminator":[1],{body}}}"#), "");
        let legacy_ix = |body: &str| legacy(&format!(r#"{{"name":"f",{body}}}"#), "");
        for (json, message) in [
            (
                r#"{"version":"0.1.0","name":"drift","instructions":[]}"#.to_string(),
                r#"program `drift` has no address; add a top-level `"address": "<program id>"` to the IDL (imports are matched by program id)"#,
            ),
            (
                r#"{"metadata":{"name":"amm","version":"1","spec":"0.1.0"},"instructions":[]}"#.to_string(),
                r#"program `amm` has no address; add a top-level `"address": "<program id>"` to the IDL (imports are matched by program id)"#,
            ),
            (
                format!(r#"{{"name":"x","address":"{ADDRESS}","metadata":{{"address":"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"}},"instructions":[]}}"#),
                "`address` (11111111111111111111111111111111) and `metadata.address` (MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr) disagree",
            ),
            (r#"{"name":"x","address":7,"instructions":[]}"#.to_string(), "`address` is not a string"),
            (r#"{"name":"x","metadata":{"address":[]},"instructions":[]}"#.to_string(), "`metadata.address` is not a string"),
            (format!(r#"{{"address":"{ADDRESS}","metadata":{{"version":"1","spec":"0.1.0"}},"instructions":[]}}"#), "missing `metadata.name`"),
            (format!(r#"{{"address":"{ADDRESS}","version":"1","instructions":[]}}"#), "missing `name`"),
            (format!(r#"{{"address":"{ADDRESS}","metadata":{{"name":"x","version":"1"}},"instructions":[]}}"#), r#"missing `metadata.spec` (IDLs from Anchor 0.30 and later have `"spec": "0.1.0"`)"#),
            (format!(r#"{{"address":"{ADDRESS}","metadata":{{"name":"x","spec":"0.2.0"}},"instructions":[]}}"#), "unsupported Anchor IDL spec `0.2.0` (RootScript reads spec 0.1.0)"),
            (format!(r#"{{"address":"{ADDRESS}","metadata":{{"name":"x","spec":1}},"instructions":[]}}"#), "`metadata.spec` is not a string"),
            (current(r#"{"discriminator":[1],"accounts":[],"args":[]}"#, ""), "an instruction has no `name`"),
            (current(r#"{"name":"f","accounts":[],"args":[]}"#, ""), "instruction `f` has no `discriminator`"),
            (current(r#"{"name":"f","discriminator":[256],"accounts":[],"args":[]}"#, ""), "the `discriminator` of `f` is not a list of bytes"),
            (current(r#"{"name":"f","discriminator":"abc","accounts":[],"args":[]}"#, ""), "the `discriminator` of `f` is not a list of bytes"),
            (ix(r#""accounts":{},"args":[]"#), "`accounts` of `f` is not an array"),
            (ix(r#""accounts":[],"args":"x""#), "`args` of `f` is not an array"),
            (ix(r#""accounts":[{"writable":true}],"args":[]"#), "an account of `f` has no `name`"),
            (ix(r#""accounts":[{"accounts":[]}],"args":[]"#), "an account of `f` has no `name`"),
            (ix(r#""accounts":[{"name":"g","accounts":{}}],"args":[]"#), "`accounts` of account group `g` in `f` is not an array"),
            (ix(r#""accounts":[{"name":"a","writable":"yes"}],"args":[]"#), "`writable` of account `a` in `f` is not `true` or `false`"),
            (legacy_ix(r#""accounts":[{"name":"a","isMut":false,"isSigner":1}],"args":[]"#), "`isSigner` of account `a` in `f` is not `true` or `false`"),
            (ix(r#""accounts":[{"name":"a","address":5}],"args":[]"#), "`address` of account `a` in `f` is not a string"),
            (ix(r#""accounts":[],"args":[{"type":"u8"}]"#), "an argument of `f` has no `name`"),
            (ix(r#""accounts":[],"args":[{"name":"x"}]"#), "argument `x` of `f` has no `type`"),
            (current("", r#"{"type":{"kind":"struct","fields":[]}}"#), "a type definition has no `name`"),
            (current("", r#"{"name":"T"}"#), "type `T` has no `type`"),
            (format!(r#"{{"address":"{ADDRESS}","metadata":{{"name":"x","spec":"0.1.0"}},"instructions":[],"types":{{}}}}"#), "`types` of the IDL is not an array"),
            (legacy_ix(r#""accounts":[],"args":[],"discriminant":{"type":"u8","value":256}"#), "the `discriminant` of `f` is not a number type and a value that fits it"),
            (legacy_ix(r#""accounts":[],"args":[],"discriminant":{"type":"string","value":1}"#), "the `discriminant` of `f` is not a number type and a value that fits it"),
            (
                format!(r#"{{"name":"x","version":"1","metadata":{{"origin":"shank","address":"{ADDRESS}"}},"instructions":[{{"name":"f","accounts":[],"args":[]}}]}}"#),
                "instruction `f` has no `discriminant`",
            ),
        ] {
            assert_eq!(error(&json), message, "{json}");
        }
    }
}
