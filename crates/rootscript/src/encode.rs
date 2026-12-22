//! Encodes call arguments into instruction data.
//!
//! The result is a list of [`Item`]s: constant bytes known at compile time
//! and RootBit expressions evaluated on chain. RootBit's `invoke` payload can
//! express exactly these: `u8(…)`, `u64(…)` and `pubkey(…)`.

use std::collections::HashMap;

use crate::ast::{Field, RawItem, RawKind, Value, ValueKind};
use crate::diagnostics::{did_you_mean, Diagnostic};
use crate::idl::codec::{decode_address, decode_base58, decode_base64, decode_hex};
use crate::idl::{canonical_name, Count, Endian, EnumVariant, NumberFormat, NumberType, StringEncoding, StructField, Type, VariantPayload};
use crate::lexer::is_identifier;
use crate::parser::parse_number;
use crate::span::Span;

/// One piece of an instruction's data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// A constant byte.
    Byte(u8),
    /// Eight constant bytes forming a little-endian word.
    Word(u64),
    /// One byte computed on chain. RootBit rejects values above 255.
    U8(String),
    /// Eight little-endian bytes computed on chain.
    U64(String),
    /// A 32-byte public key read on chain.
    Pubkey(String),
}

impl Item {
    /// Number of bytes this item contributes to the instruction data.
    pub fn width(&self) -> usize {
        match self {
            Item::Byte(_) | Item::U8(_) => 1,
            Item::Word(_) | Item::U64(_) => 8,
            Item::Pubkey(_) => 32,
        }
    }
}

/// What the encoder needs to know about the surrounding program.
pub struct Context<'a> {
    /// Named types of the program being called.
    pub types: &'a HashMap<String, Type>,
    /// Tells whether a bare name is an account, so that passing an account
    /// where a public key is expected means its address.
    pub is_account: &'a dyn Fn(&str) -> bool,
    /// Where to report problems with values that have no span of their own
    /// (IDL defaults).
    pub fallback_span: Span,
}

const MAX_TYPE_DEPTH: usize = 32;

/// The most instruction data Solana lets one program pass to another. No
/// padding or fixed-size field can sensibly be larger than this.
pub const MAX_DATA_LEN: usize = 10 * 1024;

/// Encodes `value` as `ty`, appending to `out`.
pub fn encode(ty: &Type, value: &Value, ctx: &Context, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
    Encoder { ctx, depth: 0 }.encode(ty, value, out)
}

/// Encodes a value that must be fully known at compile time.
pub fn encode_constant(ty: &Type, value: &ValueKind, types: &HashMap<String, Type>) -> Result<Vec<u8>, String> {
    let ctx = Context { types, is_account: &|_| false, fallback_span: Span::default() };
    let mut items = Vec::new();
    encode(ty, &Value { kind: value.clone(), span: Span::default() }, &ctx, &mut items).map_err(|diagnostic| diagnostic.message)?;
    constant_bytes(&items).ok_or_else(|| "the value is not a constant".to_string())
}

/// Flattens items to bytes if every one of them is constant.
pub fn constant_bytes(items: &[Item]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    for item in items {
        match item {
            Item::Byte(byte) => bytes.push(*byte),
            Item::Word(word) => bytes.extend_from_slice(&word.to_le_bytes()),
            _ => return None,
        }
    }
    Some(bytes)
}

/// The encoded size of `ty` in bytes, when it does not depend on the value.
pub fn fixed_size(ty: &Type, types: &HashMap<String, Type>) -> Option<usize> {
    fn go(ty: &Type, types: &HashMap<String, Type>, depth: usize) -> Option<usize> {
        if depth > MAX_TYPE_DEPTH {
            return None;
        }
        let go = |ty: &Type| go(ty, types, depth + 1);
        // IDLs are untrusted input: sizes are added and multiplied with
        // overflow checks.
        fn total(sizes: impl Iterator<Item = Option<usize>>) -> Option<usize> {
            let mut sum = 0usize;
            for size in sizes {
                sum = sum.checked_add(size?)?;
            }
            Some(sum)
        }
        match ty {
            Type::Number(number) | Type::Bool(number) => number.format.width(),
            Type::PublicKey => Some(32),
            Type::FixedSize { size, .. } => Some(*size),
            Type::Array { item, count: Count::Fixed(n) } => go(item)?.checked_mul(*n),
            Type::Struct(fields) => total(fields.iter().map(|field| go(&field.ty))),
            Type::Tuple(items) => total(items.iter().map(go)),
            Type::Option { item, prefix, fixed: true } => prefix.format.width()?.checked_add(go(item)?),
            Type::ZeroableOption(item) => go(item),
            Type::Enum { variants, size } if variants.iter().all(|variant| variant.payload == VariantPayload::None) => size.format.width(),
            Type::Defined(name) => go(types.get(name)?),
            Type::Wrapped { prefix, inner, suffix } => total([Some(prefix.len()), go(inner), Some(suffix.len())].into_iter()),
            _ => None,
        }
    }
    go(ty, types, 0)
}

struct Encoder<'a> {
    ctx: &'a Context<'a>,
    depth: usize,
}

impl Encoder<'_> {
    fn span(&self, value: &Value) -> Span {
        if value.span == Span::default() {
            self.ctx.fallback_span
        } else {
            value.span
        }
    }

    fn mismatch(&self, expected: &str, value: &Value) -> Diagnostic {
        Diagnostic::error(format!("expected {expected}, found {}", value.kind.describe()), self.span(value))
    }

    fn encode(&mut self, ty: &Type, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        self.depth += 1;
        let result = if self.depth > MAX_TYPE_DEPTH {
            Err(Diagnostic::error("the IDL type is nested too deeply to encode", self.span(value)))
        } else {
            self.encode_inner(ty, value, out)
        };
        self.depth -= 1;
        result
    }

    fn encode_inner(&mut self, ty: &Type, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        // Raw data stands in for a value of any type, length prefixes and all.
        if let ValueKind::Raw(items) = &value.kind {
            return self.raw(items, out);
        }
        match ty {
            Type::Number(number) => self.number(*number, value, out),
            Type::Bool(size) => match &value.kind {
                ValueKind::Bool(flag) => self.integer(*size, false, u128::from(*flag), value, out),
                ValueKind::Int { negative: false, magnitude: 0 | 1 } | ValueKind::Expr(_) => self.number(*size, value, out),
                _ => Err(self.mismatch("`true`, `false` or an expression", value)),
            },
            Type::PublicKey => self.public_key(value, out),
            Type::String(encoding) => {
                let bytes = match &value.kind {
                    ValueKind::Str(text) => self.decode_text(*encoding, text, value)?,
                    ValueKind::Bytes(bytes) => bytes.clone(),
                    ValueKind::Expr(_) => {
                        return Err(self
                            .mismatch("a string literal", value)
                            .with_note("note: RootBit has no runtime strings, so text must be known at compile time")
                            .with_note("help: text that is already laid out as bytes can be passed with `raw(...)`"))
                    }
                    _ => return Err(self.mismatch("a string literal", value)),
                };
                out.extend(bytes.into_iter().map(Item::Byte));
                Ok(())
            }
            Type::Bytes => self.bytes(value, out),
            Type::FixedSize { size, inner } => {
                let mut items = Vec::new();
                self.encode(inner, value, &mut items)?;
                let len: usize = items.iter().map(Item::width).sum();
                if len > *size {
                    return Err(Diagnostic::error(format!("value is {len} bytes long but this field holds at most {size}"), self.span(value)));
                }
                self.check_len(*size, value)?;
                out.append(&mut items);
                out.extend(std::iter::repeat_n(Item::Byte(0), size - len));
                Ok(())
            }
            Type::SizePrefix { prefix, inner } => {
                let mut items = Vec::new();
                self.encode(inner, value, &mut items)?;
                let len: usize = items.iter().map(Item::width).sum();
                self.integer(*prefix, false, len as u128, value, out)
                    .map_err(|_| Diagnostic::error(format!("value is {len} bytes long, too long for its {} length prefix", prefix.format.name()), self.span(value)))?;
                out.append(&mut items);
                Ok(())
            }
            Type::Array { item, count } => {
                let items = self.array_items(item, value)?;
                match count {
                    Count::Fixed(expected) if items.len() != *expected => {
                        return Err(Diagnostic::error(format!("expected {expected} items, found {}", items.len()), self.span(value)));
                    }
                    Count::Prefixed(prefix) => self
                        .integer(*prefix, false, items.len() as u128, value, out)
                        .map_err(|_| Diagnostic::error(format!("{} items do not fit the {} count prefix", items.len(), prefix.format.name()), self.span(value)))?,
                    _ => {}
                }
                for element in &items {
                    self.encode(item, element, out)?;
                }
                Ok(())
            }
            Type::Struct(fields) => match &value.kind {
                ValueKind::Object(entries) => self.struct_fields(fields, entries, &[], value, out),
                _ => Err(self.mismatch("an object like `{ name: value }`", value).with_note(format!("note: expected type is {ty}"))),
            },
            Type::Tuple(types) => match &value.kind {
                ValueKind::Array(items) if items.len() == types.len() => {
                    for (ty, item) in types.iter().zip(items) {
                        self.encode(ty, item, out)?;
                    }
                    Ok(())
                }
                ValueKind::Array(items) => Err(Diagnostic::error(format!("expected {} items, found {}", types.len(), items.len()), self.span(value))),
                _ => Err(self.mismatch("an array like `[a, b]`", value)),
            },
            Type::Option { item, prefix, fixed } => {
                if value.kind == ValueKind::Null {
                    self.integer(*prefix, false, 0, value, out)?;
                    if *fixed {
                        self.zeros(item, value, out)?;
                    }
                    Ok(())
                } else {
                    self.integer(*prefix, false, 1, value, out)?;
                    self.encode(item, value, out)
                }
            }
            Type::RemainderOption(item) => {
                if value.kind == ValueKind::Null {
                    Ok(())
                } else {
                    self.encode(item, value, out)
                }
            }
            Type::ZeroableOption(item) => {
                if value.kind == ValueKind::Null {
                    self.zeros(item, value, out)
                } else {
                    self.encode(item, value, out)
                }
            }
            Type::Enum { variants, size } => self.enumeration(variants, *size, value, out),
            Type::Defined(name) => match self.ctx.types.get(name) {
                Some(resolved) => self.encode(resolved, value, out),
                None => Err(Diagnostic::error(format!("the IDL refers to a type `{name}` that it does not define"), self.span(value))),
            },
            Type::Wrapped { prefix, inner, suffix } => {
                out.extend(prefix.iter().copied().map(Item::Byte));
                self.encode(inner, value, out)?;
                out.extend(suffix.iter().copied().map(Item::Byte));
                Ok(())
            }
            Type::Unsupported(what) => Err(Diagnostic::error(format!("RootScript cannot encode this argument yet (IDL type: {what})"), self.span(value))
                .with_note("help: lay its bytes out yourself and pass them with `raw(...)`")),
        }
    }

    /// Appends the items of a `raw(...)` value as they are written. Nothing
    /// is checked against the IDL: what the bytes mean is up to the caller.
    fn raw(&self, items: &[RawItem], out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        for item in items {
            let constant = match parse_number(&item.expr, false) {
                Ok(ValueKind::Int { magnitude, .. }) => Some(magnitude),
                _ => None,
            };
            let too_large = |name: &str| Diagnostic::error(format!("`{}` does not fit in `{name}`", item.expr), item.span);
            out.push(match (item.kind, constant) {
                (RawKind::U8, Some(number)) => Item::Byte(u8::try_from(number).map_err(|_| too_large("u8"))?),
                (RawKind::U64, Some(number)) => Item::Word(u64::try_from(number).map_err(|_| too_large("u64"))?),
                (RawKind::U8, None) => Item::U8(item.expr.clone()),
                (RawKind::U64, None) => Item::U64(item.expr.clone()),
                (RawKind::Pubkey, _) => Item::Pubkey(item.expr.clone()),
            });
        }
        Ok(())
    }

    fn zeros(&self, ty: &Type, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        let size = fixed_size(ty, self.ctx.types)
            .ok_or_else(|| Diagnostic::error("`null` is not possible here: the IDL type has no fixed size to fill with zeros", self.span(value)))?;
        self.check_len(size, value)?;
        out.extend(std::iter::repeat_n(Item::Byte(0), size));
        Ok(())
    }

    /// Refuses fields too large to ever be instruction data, before any
    /// padding for them is allocated.
    fn check_len(&self, size: usize, value: &Value) -> Result<(), Diagnostic> {
        if size > MAX_DATA_LEN {
            return Err(Diagnostic::error(format!("the IDL gives this field {size} bytes, more than instruction data can hold ({MAX_DATA_LEN})"), self.span(value)));
        }
        Ok(())
    }

    fn number(&self, ty: NumberType, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        let name = ty.format.name();
        match &value.kind {
            ValueKind::Int { negative, magnitude } => self.integer(ty, *negative, *magnitude, value, out),
            ValueKind::Float(float) if ty.format.is_float() => {
                self.push_bytes(ty, float_bytes(ty.format, *float), out);
                Ok(())
            }
            ValueKind::Float(_) => Err(Diagnostic::error(format!("expected a whole number for `{name}`"), self.span(value))),
            ValueKind::Bytes(bytes) if Some(bytes.len()) == ty.format.width() => {
                out.extend(bytes.iter().copied().map(Item::Byte));
                Ok(())
            }
            ValueKind::Expr(expr) => self.number_expr(ty, expr, value, out),
            _ => Err(self.mismatch(&format!("a number (`{name}`)"), value)),
        }
    }

    /// Encodes an integer constant, checking that it fits.
    fn integer(&self, ty: NumberType, negative: bool, magnitude: u128, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        let format = ty.format;
        let shown = format!("{}{magnitude}", if negative { "-" } else { "" });
        let out_of_range = || Diagnostic::error(format!("`{shown}` does not fit in `{}`", format.name()), self.span(value));
        if format.is_float() {
            let float = if negative { -(magnitude as f64) } else { magnitude as f64 };
            self.push_bytes(ty, float_bytes(format, float), out);
            return Ok(());
        }
        let Some(width) = format.width() else {
            // shortU16: seven bits per byte, low bits first.
            if negative || magnitude > u128::from(u16::MAX) {
                return Err(out_of_range());
            }
            let mut rest = magnitude as u16;
            loop {
                let byte = (rest & 0x7f) as u8;
                rest >>= 7;
                out.push(Item::Byte(if rest == 0 { byte } else { byte | 0x80 }));
                if rest == 0 {
                    return Ok(());
                }
            }
        };
        let bits = width as u32 * 8;
        let fits = if format.is_signed() {
            let limit = 1u128 << (bits - 1);
            if negative {
                magnitude <= limit
            } else {
                magnitude < limit
            }
        } else {
            !negative && (bits == 128 || magnitude < (1u128 << bits))
        };
        if !fits {
            return Err(out_of_range());
        }
        let raw = if negative { magnitude.wrapping_neg() } else { magnitude };
        self.push_bytes(ty, raw.to_le_bytes()[..width].to_vec(), out);
        Ok(())
    }

    /// Appends the little-endian bytes of a number in the type's byte order,
    /// using whole words where RootBit can store them directly.
    fn push_bytes(&self, ty: NumberType, mut little_endian: Vec<u8>, out: &mut Vec<Item>) {
        if ty.endian == Endian::Little && little_endian.len() % 8 == 0 {
            for word in little_endian.chunks_exact(8) {
                out.push(Item::Word(u64::from_le_bytes(word.try_into().expect("chunk of eight"))));
            }
            return;
        }
        if ty.endian == Endian::Big {
            little_endian.reverse();
        }
        out.extend(little_endian.into_iter().map(Item::Byte));
    }

    /// Encodes a number that is only known on chain.
    fn number_expr(&self, ty: NumberType, expr: &str, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        let format = ty.format;
        let Some(width) = format.width().filter(|_| !format.is_float()) else {
            return Err(Diagnostic::error(format!("`{}` values must be literals", format.name()), self.span(value))
                .with_note("note: RootBit can only compute whole u8 and u64 values on chain"));
        };
        // RootBit values are unsigned 64-bit, so wider types are zero-extended.
        let (low, zero_words) = (width.min(8), width.saturating_sub(8) / 8);
        let mut items = Vec::new();
        if low == 1 {
            items.push(Item::U8(expr.to_string()));
        } else if low == 8 && ty.endian == Endian::Little {
            items.push(Item::U64(expr.to_string()));
        } else {
            // Split into bytes with division. The most significant byte is
            // left unmasked so that RootBit rejects values that do not fit.
            let atom = atom(expr);
            for k in 0..low {
                let divisor = 1u128 << (8 * k);
                items.push(Item::U8(match (k, k == low - 1) {
                    (0, _) => format!("{atom} % 256"),
                    (_, true) => format!("{atom} / {divisor}"),
                    (_, false) => format!("{atom} / {divisor} % 256"),
                }));
            }
        }
        items.extend(std::iter::repeat_n(Item::Word(0), zero_words));
        if ty.endian == Endian::Big {
            items.reverse();
        }
        out.append(&mut items);
        Ok(())
    }

    fn public_key(&self, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        let push_constant = |bytes: &[u8; 32], out: &mut Vec<Item>| {
            for word in bytes.chunks_exact(8) {
                out.push(Item::Word(u64::from_le_bytes(word.try_into().expect("chunk of eight"))));
            }
        };
        match &value.kind {
            ValueKind::Str(text) => match decode_address(text) {
                Some(bytes) => {
                    push_constant(&bytes, out);
                    Ok(())
                }
                None => Err(Diagnostic::error(format!("`{text}` is not a base58 public key"), self.span(value))),
            },
            ValueKind::Bytes(bytes) => match <&[u8; 32]>::try_from(bytes.as_slice()) {
                Ok(bytes) => {
                    push_constant(bytes, out);
                    Ok(())
                }
                Err(_) => Err(Diagnostic::error(format!("a public key is 32 bytes, found {}", bytes.len()), self.span(value))),
            },
            ValueKind::Expr(expr) => {
                // An account passed where a key is expected means its address.
                let expr = if is_identifier(expr) && (self.ctx.is_account)(expr) { format!("{expr}.key") } else { expr.clone() };
                out.push(Item::Pubkey(expr));
                Ok(())
            }
            _ => Err(self.mismatch("a public key (an account, a pubkey field or a base58 string)", value)),
        }
    }

    fn bytes(&mut self, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        match &value.kind {
            ValueKind::Str(text) => out.extend(text.bytes().map(Item::Byte)),
            ValueKind::Bytes(bytes) => out.extend(bytes.iter().copied().map(Item::Byte)),
            ValueKind::Array(items) => {
                let byte = Type::Number(NumberType::le(NumberFormat::U8));
                for item in items {
                    self.encode(&byte, item, out)?;
                }
            }
            _ => return Err(self.mismatch("bytes (a string or an array like `[1, 2, 3]`)", value)),
        }
        Ok(())
    }

    /// The elements of an array value. Arrays of bytes may also be written
    /// as a string.
    fn array_items(&self, item: &Type, value: &Value) -> Result<Vec<Value>, Diagnostic> {
        let is_byte = matches!(item, Type::Number(number) if number.format == NumberFormat::U8);
        let byte_values = |bytes: &[u8]| {
            bytes.iter().map(|byte| Value { kind: ValueKind::Int { negative: false, magnitude: (*byte).into() }, span: value.span }).collect()
        };
        match &value.kind {
            ValueKind::Array(items) => Ok(items.clone()),
            ValueKind::Str(text) if is_byte => Ok(byte_values(text.as_bytes())),
            ValueKind::Bytes(bytes) if is_byte => Ok(byte_values(bytes)),
            _ => Err(self.mismatch("an array like `[a, b]`", value)),
        }
    }

    fn decode_text(&self, encoding: StringEncoding, text: &str, value: &Value) -> Result<Vec<u8>, Diagnostic> {
        let (decoded, name) = match encoding {
            StringEncoding::Utf8 => return Ok(text.as_bytes().to_vec()),
            StringEncoding::Base16 => (decode_hex(text), "hexadecimal"),
            StringEncoding::Base58 => (decode_base58(text), "base58"),
            StringEncoding::Base64 => (decode_base64(text), "base64"),
        };
        decoded.ok_or_else(|| Diagnostic::error(format!("this argument is {name} text, and `{text}` is not valid {name}"), self.span(value)))
    }

    /// Encodes object entries as struct fields in declaration order.
    /// `ignore` lists entry names that belong to the caller (`__kind`).
    fn struct_fields(&mut self, fields: &[StructField], entries: &[Field], ignore: &[&str], value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        for entry in entries {
            if ignore.contains(&entry.key.name.as_str()) || fields.iter().any(|field| canonical_name(&field.name) == canonical_name(&entry.key.name)) {
                continue;
            }
            let mut error = Diagnostic::error(format!("unknown field `{}`", entry.key.name), if entry.key.span == Span::default() { self.span(value) } else { entry.key.span });
            match did_you_mean(&entry.key.name, fields.iter().map(|field| field.name.as_str())) {
                Some(suggestion) => error = error.with_note(format!("help: did you mean `{suggestion}`?")),
                None => {
                    let names: Vec<&str> = fields.iter().map(|field| field.name.as_str()).collect();
                    error = error.with_note(format!("note: the fields are {}", names.join(", ")));
                }
            }
            return Err(error);
        }
        for field in fields {
            let wanted = canonical_name(&field.name);
            match entries.iter().find(|entry| canonical_name(&entry.key.name) == wanted) {
                Some(entry) => self.encode(&field.ty, &entry.value, out)?,
                None => match &field.default {
                    Some(default) => self.encode(&field.ty, &Value { kind: default.clone(), span: Span::default() }, out)?,
                    None => return Err(Diagnostic::error(format!("missing field `{}`", field.name), self.span(value)).with_note(format!("note: `{}` is {}", field.name, field.ty))),
                },
            }
        }
        Ok(())
    }

    fn enumeration(&mut self, variants: &[EnumVariant], size: NumberType, value: &Value, out: &mut Vec<Item>) -> Result<(), Diagnostic> {
        let find = |name: &str, span: Span| {
            let wanted = canonical_name(name);
            variants.iter().find(|variant| canonical_name(&variant.name) == wanted).ok_or_else(|| {
                let error = Diagnostic::error(format!("unknown variant `{name}`"), span);
                match did_you_mean(name, variants.iter().map(|variant| variant.name.as_str())) {
                    Some(suggestion) => error.with_note(format!("help: did you mean `{suggestion}`?")),
                    None => {
                        let names: Vec<&str> = variants.iter().map(|variant| variant.name.as_str()).collect();
                        error.with_note(format!("note: the variants are {}", names.join(", ")))
                    }
                }
            })
        };
        let scalar = variants.iter().all(|variant| variant.payload == VariantPayload::None);
        match &value.kind {
            ValueKind::Str(name) => {
                let variant = find(name, self.span(value))?;
                if variant.payload != VariantPayload::None {
                    return Err(Diagnostic::error(format!("variant `{}` carries data", variant.name), self.span(value))
                        .with_note(format!("help: write `{{ __kind: \"{}\", … }}`", variant.name)));
                }
                self.integer(size, false, variant.discriminant.into(), value, out)
            }
            ValueKind::Object(entries) => {
                let Some(kind) = entries.iter().find(|entry| entry.key.name == "__kind") else {
                    return Err(Diagnostic::error("expected a `__kind` entry naming the enum variant", self.span(value))
                        .with_note("help: write `{ __kind: \"Variant\", … }`"));
                };
                let ValueKind::Str(name) = &kind.value.kind else {
                    return Err(self.mismatch("the variant name as a string", &kind.value));
                };
                let variant = find(name, self.span(&kind.value))?;
                self.integer(size, false, variant.discriminant.into(), value, out)?;
                match &variant.payload {
                    VariantPayload::None => self.struct_fields(&[], entries, &["__kind"], value, out),
                    VariantPayload::Struct(fields) => self.struct_fields(fields, entries, &["__kind"], value, out),
                    VariantPayload::Tuple(types) => {
                        let fields = entries.iter().find(|entry| entry.key.name == "fields").map(|entry| &entry.value);
                        match fields {
                            Some(tuple) => self.encode(&Type::Tuple(types.clone()), tuple, out),
                            None => Err(Diagnostic::error(format!("variant `{}` needs a `fields: [...]` entry", variant.name), self.span(value))),
                        }
                    }
                }
            }
            ValueKind::Int { .. } | ValueKind::Expr(_) if scalar => self.number(size, value, out),
            _ => Err(self.mismatch("an enum variant name such as a string", value)),
        }
    }
}

fn float_bytes(format: NumberFormat, value: f64) -> Vec<u8> {
    if format == NumberFormat::F32 {
        (value as f32).to_le_bytes().to_vec()
    } else {
        value.to_le_bytes().to_vec()
    }
}

/// Wraps an expression in parentheses unless it is a single name, field
/// path or number, so that it can be used as an operand.
fn atom(expr: &str) -> String {
    let simple = !expr.is_empty() && expr.split('.').all(|part| is_identifier(part) || (!part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric())));
    if simple {
        expr.to_string()
    } else {
        format!("({expr})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Call;
    use crate::parser::parse;

    fn value(text: &str) -> Value {
        let source = format!("p.ix({text})");
        let (file, diagnostics) = parse(&source);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let call: &Call = file.calls().next().unwrap();
        call.args[0].clone()
    }

    fn run(ty: &Type, text: &str) -> Result<Vec<Item>, String> {
        let types = HashMap::new();
        let ctx = Context { types: &types, is_account: &|name| name == "payer", fallback_span: Span::default() };
        let mut out = Vec::new();
        encode(ty, &value(text), &ctx, &mut out).map(|()| out).map_err(|d| d.message)
    }

    fn bytes(ty: &Type, text: &str) -> Vec<u8> {
        constant_bytes(&run(ty, text).unwrap()).expect("constant")
    }

    fn num(format: NumberFormat) -> Type {
        Type::Number(NumberType::le(format))
    }

    fn be(format: NumberFormat) -> Type {
        Type::Number(NumberType { format, endian: Endian::Big })
    }

    #[test]
    fn encodes_integer_literals() {
        assert_eq!(run(&num(NumberFormat::U8), "255").unwrap(), [Item::Byte(255)]);
        assert_eq!(run(&num(NumberFormat::U64), "1000").unwrap(), [Item::Word(1000)]);
        assert_eq!(bytes(&num(NumberFormat::U16), "0x1234"), [0x34, 0x12]);
        assert_eq!(bytes(&be(NumberFormat::U32), "1"), [0, 0, 0, 1]);
        assert_eq!(bytes(&num(NumberFormat::I8), "-1"), [0xff]);
        assert_eq!(bytes(&num(NumberFormat::I16), "-2"), [0xfe, 0xff]);
        assert_eq!(bytes(&num(NumberFormat::I64), "-1"), [0xff; 8]);
        assert_eq!(run(&num(NumberFormat::U128), "18446744073709551616").unwrap(), [Item::Word(0), Item::Word(1)]);
        assert_eq!(bytes(&num(NumberFormat::I128), "-1"), [0xff; 16]);
        assert_eq!(bytes(&num(NumberFormat::F32), "1.5"), 1.5f32.to_le_bytes());
        assert_eq!(bytes(&num(NumberFormat::F64), "2"), 2f64.to_le_bytes());
        assert_eq!(bytes(&num(NumberFormat::ShortU16), "127"), [0x7f]);
        assert_eq!(bytes(&num(NumberFormat::ShortU16), "128"), [0x80, 0x01]);
        assert_eq!(bytes(&num(NumberFormat::ShortU16), "16384"), [0x80, 0x80, 0x01]);
    }

    #[test]
    fn rejects_integers_that_do_not_fit() {
        assert_eq!(run(&num(NumberFormat::U8), "256").unwrap_err(), "`256` does not fit in `u8`");
        assert_eq!(run(&num(NumberFormat::U8), "-1").unwrap_err(), "`-1` does not fit in `u8`");
        assert_eq!(run(&num(NumberFormat::I8), "128").unwrap_err(), "`128` does not fit in `i8`");
        assert!(run(&num(NumberFormat::I8), "-128").is_ok());
        assert_eq!(run(&num(NumberFormat::I8), "-129").unwrap_err(), "`-129` does not fit in `i8`");
        assert_eq!(run(&num(NumberFormat::U64), "18446744073709551616").unwrap_err(), "`18446744073709551616` does not fit in `u64`");
        assert!(run(&num(NumberFormat::U128), "340282366920938463463374607431768211455").is_ok());
        assert_eq!(run(&num(NumberFormat::ShortU16), "65536").unwrap_err(), "`65536` does not fit in `shortU16`");
        assert_eq!(run(&num(NumberFormat::U8), "1.5").unwrap_err(), "expected a whole number for `u8`");
        assert_eq!(run(&num(NumberFormat::U8), "\"1\"").unwrap_err(), "expected a number (`u8`), found a string");
    }

    #[test]
    fn encodes_runtime_numbers() {
        assert_eq!(run(&num(NumberFormat::U8), "flag").unwrap(), [Item::U8("flag".into())]);
        assert_eq!(run(&num(NumberFormat::U64), "a + b").unwrap(), [Item::U64("a + b".into())]);
        assert_eq!(run(&num(NumberFormat::I64), "x").unwrap(), [Item::U64("x".into())]);
        assert_eq!(run(&num(NumberFormat::U16), "n").unwrap(), [Item::U8("n % 256".into()), Item::U8("n / 256".into())]);
        assert_eq!(
            run(&num(NumberFormat::U32), "state.n + 1").unwrap(),
            [
                Item::U8("(state.n + 1) % 256".into()),
                Item::U8("(state.n + 1) / 256 % 256".into()),
                Item::U8("(state.n + 1) / 65536 % 256".into()),
                Item::U8("(state.n + 1) / 16777216".into()),
            ]
        );
        assert_eq!(run(&be(NumberFormat::U16), "state.n").unwrap(), [Item::U8("state.n / 256".into()), Item::U8("state.n % 256".into())]);
        assert_eq!(run(&num(NumberFormat::U128), "n").unwrap(), [Item::U64("n".into()), Item::Word(0)]);
        assert_eq!(run(&be(NumberFormat::U64), "n").unwrap().len(), 8);
        assert_eq!(run(&be(NumberFormat::U64), "n").unwrap()[0], Item::U8("n / 72057594037927936".into()));
        assert_eq!(run(&num(NumberFormat::F64), "n").unwrap_err(), "`f64` values must be literals");
    }

    #[test]
    fn encodes_strings_and_bytes() {
        let string = Type::String(StringEncoding::Utf8);
        assert_eq!(bytes(&string, "\"Hi é\""), "Hi é".as_bytes());
        assert_eq!(run(&string, "name").unwrap_err(), "expected a string literal, found an expression");
        assert_eq!(bytes(&Type::String(StringEncoding::Base16), "\"0aFF\""), [0x0a, 0xff]);
        assert!(run(&Type::String(StringEncoding::Base16), "\"xyz\"").unwrap_err().contains("not valid hexadecimal"));

        let borsh_string = Type::SizePrefix { prefix: NumberType::le(NumberFormat::U32), inner: Box::new(string.clone()) };
        assert_eq!(bytes(&borsh_string, "\"abc\""), [3, 0, 0, 0, b'a', b'b', b'c']);

        let padded = Type::FixedSize { size: 4, inner: Box::new(string) };
        assert_eq!(bytes(&padded, "\"ab\""), [b'a', b'b', 0, 0]);
        assert_eq!(run(&padded, "\"abcde\"").unwrap_err(), "value is 5 bytes long but this field holds at most 4");

        assert_eq!(bytes(&Type::Bytes, "[1, 2, 0xff]"), [1, 2, 255]);
        assert_eq!(run(&Type::Bytes, "[1, x]").unwrap(), [Item::Byte(1), Item::U8("x".into())]);
        assert_eq!(bytes(&Type::Bytes, "\"ab\""), b"ab");
        assert_eq!(run(&Type::Bytes, "[256]").unwrap_err(), "`256` does not fit in `u8`");
    }

    #[test]
    fn raw_data_is_passed_on_whatever_the_type() {
        let string = Type::SizePrefix { prefix: NumberType::le(NumberFormat::U32), inner: Box::new(Type::String(StringEncoding::Utf8)) };
        let written = [Item::U64("data[0]".into()), Item::Byte(7), Item::Word(513), Item::U8("n % 256".into()), Item::Pubkey("owner.key".into())];
        for ty in [&string, &num(NumberFormat::U16), &Type::PublicKey, &Type::Unsupported("map".into())] {
            assert_eq!(run(ty, "raw(u64(data[0]), u8(7), u64(0x201), u8(n % 256), pubkey(owner.key))").unwrap(), written);
        }
        // No length prefix is added, and nothing at all for an empty one.
        assert_eq!(run(&string, "raw()").unwrap(), []);
        // Inside a larger value it replaces just that part.
        let option = Type::Option { item: Box::new(num(NumberFormat::U16)), prefix: NumberType::le(NumberFormat::U8), fixed: false };
        assert_eq!(run(&Type::Tuple(vec![num(NumberFormat::U8), option]), "[1, raw(u8(a), u8(b))]").unwrap(), [Item::Byte(1), Item::U8("a".into()), Item::U8("b".into())]);
        assert_eq!(run(&string, "raw(u8(256))").unwrap_err(), "`256` does not fit in `u8`");
        assert_eq!(run(&string, "raw(u64(18446744073709551616))").unwrap_err(), "`18446744073709551616` does not fit in `u64`");
    }

    #[test]
    fn encodes_public_keys() {
        assert_eq!(run(&Type::PublicKey, "\"11111111111111111111111111111111\"").unwrap(), [Item::Word(0), Item::Word(0), Item::Word(0), Item::Word(0)]);
        assert_eq!(run(&Type::PublicKey, "payer").unwrap(), [Item::Pubkey("payer.key".into())]);
        assert_eq!(run(&Type::PublicKey, "recipient").unwrap(), [Item::Pubkey("recipient".into())]);
        assert_eq!(run(&Type::PublicKey, "state.owner").unwrap(), [Item::Pubkey("state.owner".into())]);
        assert_eq!(run(&Type::PublicKey, "program_id()").unwrap(), [Item::Pubkey("program_id()".into())]);
        assert_eq!(run(&Type::PublicKey, "\"nope\"").unwrap_err(), "`nope` is not a base58 public key");
        assert!(run(&Type::PublicKey, "5").unwrap_err().starts_with("expected a public key"));
    }

    #[test]
    fn encodes_collections() {
        let u16_type = num(NumberFormat::U16);
        let vec = Type::Array { item: Box::new(u16_type.clone()), count: Count::Prefixed(NumberType::le(NumberFormat::U32)) };
        assert_eq!(bytes(&vec, "[1, 2]"), [2, 0, 0, 0, 1, 0, 2, 0]);
        let fixed = Type::Array { item: Box::new(num(NumberFormat::U8)), count: Count::Fixed(3) };
        assert_eq!(bytes(&fixed, "[1, 2, 3]"), [1, 2, 3]);
        assert_eq!(bytes(&fixed, "\"abc\""), b"abc");
        assert_eq!(run(&fixed, "[1, 2]").unwrap_err(), "expected 3 items, found 2");
        let rest = Type::Array { item: Box::new(num(NumberFormat::U8)), count: Count::Remainder };
        assert_eq!(bytes(&rest, "[]"), [] as [u8; 0]);

        let tuple = Type::Tuple(vec![num(NumberFormat::U8), Type::Bool(NumberType::le(NumberFormat::U8))]);
        assert_eq!(bytes(&tuple, "[7, true]"), [7, 1]);
        assert_eq!(run(&tuple, "[7]").unwrap_err(), "expected 2 items, found 1");

        let fields = vec![
            StructField { name: "amount".into(), ty: u16_type.clone(), default: None },
            StructField { name: "max_fee".into(), ty: num(NumberFormat::U8), default: Some(ValueKind::Int { negative: false, magnitude: 9 }) },
        ];
        let object = Type::Struct(fields);
        assert_eq!(bytes(&object, "{ maxFee: 1, amount: 2 }"), [2, 0, 1]);
        assert_eq!(bytes(&object, "{ amount: 2 }"), [2, 0, 9]);
        assert_eq!(run(&object, "{ amount }").unwrap(), [Item::U8("amount % 256".into()), Item::U8("amount / 256".into()), Item::Byte(9)]);
        assert_eq!(run(&object, "{ max_fee: 1 }").unwrap_err(), "missing field `amount`");
        assert_eq!(run(&object, "{ amount: 1, amont: 2 }").unwrap_err(), "unknown field `amont`");
        assert!(run(&object, "5").unwrap_err().starts_with("expected an object"));
    }

    #[test]
    fn encodes_options() {
        let u8_type = NumberType::le(NumberFormat::U8);
        let option = Type::Option { item: Box::new(num(NumberFormat::U16)), prefix: u8_type, fixed: false };
        assert_eq!(bytes(&option, "null"), [0]);
        assert_eq!(bytes(&option, "5"), [1, 5, 0]);
        let coption = Type::Option { item: Box::new(Type::PublicKey), prefix: NumberType::le(NumberFormat::U32), fixed: true };
        assert_eq!(bytes(&coption, "null"), [0; 36]);
        assert_eq!(run(&coption, "payer").unwrap(), [Item::Byte(1), Item::Byte(0), Item::Byte(0), Item::Byte(0), Item::Pubkey("payer.key".into())]);
        assert_eq!(bytes(&Type::RemainderOption(Box::new(num(NumberFormat::U8))), "null"), [] as [u8; 0]);
        assert_eq!(bytes(&Type::ZeroableOption(Box::new(Type::PublicKey)), "null"), [0; 32]);
        let unsized_option = Type::ZeroableOption(Box::new(Type::String(StringEncoding::Utf8)));
        assert!(run(&unsized_option, "null").unwrap_err().starts_with("`null` is not possible here"));
    }

    #[test]
    fn absurd_sizes_from_an_idl_are_refused_not_allocated() {
        let u64_type = num(NumberFormat::U64);
        let types = HashMap::new();
        // 2^61 items of 8 bytes overflows usize: the size is simply unknown.
        let overflowing = Type::Array { item: Box::new(u64_type.clone()), count: Count::Fixed(1 << 61) };
        assert_eq!(fixed_size(&overflowing, &types), None);
        assert_eq!(fixed_size(&Type::Tuple(vec![overflowing.clone(), overflowing.clone()]), &types), None);
        let option = |item: Type| Type::Option { item: Box::new(item), prefix: NumberType::le(NumberFormat::U32), fixed: true };
        assert!(run(&option(overflowing), "null").unwrap_err().starts_with("`null` is not possible here"));
        // A size that does not overflow but is far too large is an error
        // rather than gigabytes of zeros.
        let huge = Type::Array { item: Box::new(u64_type), count: Count::Fixed(1 << 40) };
        assert_eq!(fixed_size(&huge, &types), Some(1 << 43));
        assert!(run(&option(huge.clone()), "null").unwrap_err().contains("more than instruction data can hold"));
        assert!(run(&Type::ZeroableOption(Box::new(huge)), "null").unwrap_err().contains("more than instruction data can hold"));
        let padded = Type::FixedSize { size: usize::MAX, inner: Box::new(Type::String(StringEncoding::Utf8)) };
        assert!(run(&padded, "\"a\"").unwrap_err().contains("more than instruction data can hold"));
    }

    #[test]
    fn encodes_enums() {
        let size = NumberType::le(NumberFormat::U8);
        let scalar = Type::Enum {
            variants: vec![
                EnumVariant { name: "buy".into(), discriminant: 0, payload: VariantPayload::None },
                EnumVariant { name: "sellShort".into(), discriminant: 7, payload: VariantPayload::None },
            ],
            size,
        };
        assert_eq!(bytes(&scalar, "\"sellShort\""), [7]);
        assert_eq!(bytes(&scalar, "\"SellShort\""), [7]);
        assert_eq!(bytes(&scalar, "1"), [1]);
        assert_eq!(run(&scalar, "side").unwrap(), [Item::U8("side".into())]);
        assert_eq!(run(&scalar, "\"hold\"").unwrap_err(), "unknown variant `hold`");

        let data = Type::Enum {
            variants: vec![
                EnumVariant { name: "none".into(), discriminant: 0, payload: VariantPayload::None },
                EnumVariant {
                    name: "limit".into(),
                    discriminant: 1,
                    payload: VariantPayload::Struct(vec![StructField { name: "price".into(), ty: num(NumberFormat::U16), default: None }]),
                },
                EnumVariant { name: "pair".into(), discriminant: 2, payload: VariantPayload::Tuple(vec![num(NumberFormat::U8), num(NumberFormat::U8)]) },
            ],
            size,
        };
        assert_eq!(bytes(&data, "\"none\""), [0]);
        assert_eq!(bytes(&data, "{ __kind: \"limit\", price: 258 }"), [1, 2, 1]);
        assert_eq!(bytes(&data, "{ __kind: \"pair\", fields: [3, 4] }"), [2, 3, 4]);
        assert_eq!(run(&data, "\"limit\"").unwrap_err(), "variant `limit` carries data");
        assert_eq!(run(&data, "{ price: 1 }").unwrap_err(), "expected a `__kind` entry naming the enum variant");
        assert_eq!(run(&data, "{ __kind: \"none\", price: 1 }").unwrap_err(), "unknown field `price`");
        assert!(run(&data, "1").unwrap_err().starts_with("expected an enum variant name"));
    }

    #[test]
    fn follows_type_links_and_wrappers() {
        let mut types = HashMap::new();
        types.insert("amount".to_string(), num(NumberFormat::U16));
        types.insert("loop".to_string(), Type::Defined("loop".into()));
        let ctx = Context { types: &types, is_account: &|_| false, fallback_span: Span::new(3, 4) };
        let mut out = Vec::new();
        encode(&Type::Defined("amount".into()), &value("513"), &ctx, &mut out).unwrap();
        assert_eq!(constant_bytes(&out).unwrap(), [1, 2]);
        assert_eq!(encode(&Type::Defined("nope".into()), &value("1"), &ctx, &mut out).unwrap_err().message, "the IDL refers to a type `nope` that it does not define");
        assert_eq!(encode(&Type::Defined("loop".into()), &value("1"), &ctx, &mut out).unwrap_err().message, "the IDL type is nested too deeply to encode");

        let wrapped = Type::Wrapped { prefix: vec![9], inner: Box::new(num(NumberFormat::U8)), suffix: vec![8, 7] };
        assert_eq!(encode_constant(&wrapped, &ValueKind::Int { negative: false, magnitude: 1 }, &types).unwrap(), [9, 1, 8, 7]);
        assert_eq!(fixed_size(&wrapped, &types), Some(4));
        assert_eq!(fixed_size(&Type::Defined("loop".into()), &types), None);

        // Values without a span of their own are reported at the fallback.
        let spanless = Value { kind: ValueKind::Str("x".into()), span: Span::default() };
        assert_eq!(encode(&num(NumberFormat::U8), &spanless, &ctx, &mut out).unwrap_err().span, Some(Span::new(3, 4)));
        assert!(encode_constant(&num(NumberFormat::U8), &ValueKind::Expr("x".into()), &types).is_err());
    }
}
