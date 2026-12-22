//! Program interfaces (IDLs).
//!
//! IDL files come in several formats. Each loader converts its format into
//! the model in this module, and the rest of the compiler only ever sees the
//! model.

mod anchor;
mod codama;
pub mod codec;

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ast::ValueKind;
use crate::diagnostics::{Diagnostic, Severity};

/// One on-chain program described by an IDL file.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub name: String,
    /// The program id in base58.
    pub address: String,
    pub version: Option<String>,
    pub docs: Vec<String>,
    pub format: IdlFormat,
    /// The IDL file this program was loaded from.
    pub source: PathBuf,
    pub instructions: Vec<Instruction>,
    /// Named types that instruction arguments can refer to.
    pub types: HashMap<String, Type>,
}

impl Program {
    /// Finds an instruction by name. `add_memo` and `addMemo` are the same
    /// name: IDL formats disagree on casing and RootScript accepts either.
    pub fn instruction(&self, name: &str) -> Option<&Instruction> {
        self.instructions.iter().find(|ix| ix.name == name).or_else(|| {
            let wanted = canonical_name(name);
            self.instructions.iter().find(|ix| canonical_name(&ix.name) == wanted)
        })
    }

    /// Whether values of `ty` are written as object literals (`{ … }`).
    pub fn is_object_type(&self, ty: &Type) -> bool {
        fn go(program: &Program, ty: &Type, depth: usize) -> bool {
            if depth > 32 {
                return false;
            }
            match ty {
                Type::Struct(_) => true,
                Type::Enum { variants, .. } => variants.iter().any(|variant| variant.payload != VariantPayload::None),
                Type::Defined(name) => program.types.get(name).is_some_and(|resolved| go(program, resolved, depth + 1)),
                Type::Option { item, .. } | Type::RemainderOption(item) | Type::ZeroableOption(item) => go(program, item, depth + 1),
                Type::FixedSize { inner, .. } | Type::SizePrefix { inner, .. } | Type::Wrapped { inner, .. } => go(program, inner, depth + 1),
                _ => false,
            }
        }
        go(self, ty, 0)
    }

    /// Whether an object literal written as argument number `index` of a
    /// call to `instruction` is its accounts object rather than data.
    ///
    /// Positional arguments win: an object in the slot of a data argument
    /// that is itself written as an object is that argument. (The compiler
    /// additionally requires the accounts object to be the last argument.)
    pub fn object_is_accounts(&self, instruction: &Instruction, index: usize) -> bool {
        let takes_accounts = !instruction.accounts.is_empty() || !instruction.remaining_accounts.is_empty();
        takes_accounts && instruction.params().nth(index).is_none_or(|param| !self.is_object_type(&param.ty))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdlFormat {
    Codama,
    Anchor,
}

impl fmt::Display for IdlFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            IdlFormat::Codama => "Codama",
            IdlFormat::Anchor => "Anchor",
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Instruction {
    pub name: String,
    pub docs: Vec<String>,
    /// Accounts in the order the program expects them.
    pub accounts: Vec<AccountSpec>,
    /// Instruction data fields in wire order, including hidden ones such as
    /// discriminators.
    pub args: Vec<ArgSpec>,
    /// Variable-length account lists accepted after the fixed accounts.
    pub remaining_accounts: Vec<RemainingAccounts>,
    /// What an omitted optional account turns into on the wire.
    pub optional_account_strategy: OptionalAccountStrategy,
}

impl Instruction {
    /// The data arguments a caller writes, in order. Hidden arguments (those
    /// whose value is fixed by the IDL) are left out.
    pub fn params(&self) -> impl Iterator<Item = &ArgSpec> {
        self.args.iter().filter(|arg| !arg.hidden)
    }

    pub fn account(&self, name: &str) -> Option<&AccountSpec> {
        self.accounts.iter().find(|account| account.name == name).or_else(|| {
            let wanted = canonical_name(name);
            self.accounts.iter().find(|account| canonical_name(&account.name) == wanted)
        })
    }

    pub fn remaining(&self, name: &str) -> Option<&RemainingAccounts> {
        let wanted = canonical_name(name);
        self.remaining_accounts.iter().find(|remaining| canonical_name(&remaining.name) == wanted)
    }

    /// A one-line signature such as
    /// `transfer(amount: u64, { source, destination, authority })`.
    pub fn signature(&self) -> String {
        let mut parts: Vec<String> = self
            .params()
            .map(|arg| format!("{}{}: {}", arg.name, if arg.default.is_some() { "?" } else { "" }, arg.ty))
            .collect();
        let mut accounts: Vec<String> = self
            .accounts
            .iter()
            .map(|account| format!("{}{}", account.name, if account.is_required() { "" } else { "?" }))
            .collect();
        accounts.extend(self.remaining_accounts.iter().map(|remaining| format!("{}?: []", remaining.name)));
        if !accounts.is_empty() {
            parts.push(format!("{{ {} }}", accounts.join(", ")));
        }
        format!("{}({})", self.name, parts.join(", "))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionalAccountStrategy {
    /// The account is left out and later accounts shift up.
    Omitted,
    /// The callee's own program id stands in for the missing account.
    ProgramId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountSpec {
    pub name: String,
    pub docs: Vec<String>,
    pub writable: bool,
    pub signer: SignerKind,
    pub optional: bool,
    /// A fixed address the IDL says this account always has (for example the
    /// System Program), in base58.
    pub default_address: Option<String>,
}

impl AccountSpec {
    /// Whether a call has to name this account explicitly. An account the
    /// IDL fixes to an address can be filled in by the compiler, but only
    /// when that address can be a program the caller has declared.
    pub fn is_required(&self) -> bool {
        let filled_in = self.default_address.is_some() && self.may_be_program();
        !self.optional && !filled_in
    }

    /// Programs are passed read-only and unsigned, so an account that must
    /// be written to or must sign is never one.
    pub fn may_be_program(&self) -> bool {
        !self.writable && self.signer != SignerKind::Yes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignerKind {
    No,
    Yes,
    /// The program accepts the account signed or unsigned.
    Either,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RemainingAccounts {
    pub name: String,
    pub docs: Vec<String>,
    pub writable: bool,
    pub signer: SignerKind,
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArgSpec {
    pub name: String,
    pub docs: Vec<String>,
    pub ty: Type,
    /// The value used when a call does not supply this argument.
    pub default: Option<ValueKind>,
    /// Hidden arguments (discriminators and the like) always use their
    /// default and are not part of the call signature.
    pub hidden: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberFormat {
    U8,
    U16,
    U32,
    U64,
    U128,
    I8,
    I16,
    I32,
    I64,
    I128,
    F32,
    F64,
    /// Solana's compact-u16 ("short vec") length encoding.
    ShortU16,
}

impl NumberFormat {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "u8" => Self::U8,
            "u16" => Self::U16,
            "u32" => Self::U32,
            "u64" => Self::U64,
            "u128" => Self::U128,
            "i8" => Self::I8,
            "i16" => Self::I16,
            "i32" => Self::I32,
            "i64" => Self::I64,
            "i128" => Self::I128,
            "f32" => Self::F32,
            "f64" => Self::F64,
            "shortU16" => Self::ShortU16,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::U128 => "u128",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::I128 => "i128",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::ShortU16 => "shortU16",
        }
    }

    /// Encoded width in bytes. `None` for the variable-width `shortU16`.
    pub fn width(self) -> Option<usize> {
        Some(match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::U64 | Self::I64 | Self::F64 => 8,
            Self::U128 | Self::I128 => 16,
            Self::ShortU16 => return None,
        })
    }

    pub fn is_signed(self) -> bool {
        matches!(self, Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::I128)
    }

    pub fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NumberType {
    pub format: NumberFormat,
    pub endian: Endian,
}

impl NumberType {
    pub const fn le(format: NumberFormat) -> Self {
        NumberType { format, endian: Endian::Little }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringEncoding {
    Utf8,
    Base16,
    Base58,
    Base64,
}

/// How many items an array holds on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Fixed(usize),
    /// The item count is written first, in this number format.
    Prefixed(NumberType),
    /// The array runs to the end of the data.
    Remainder,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructField {
    pub name: String,
    pub ty: Type,
    pub default: Option<ValueKind>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnumVariant {
    pub name: String,
    /// The tag written on the wire for this variant.
    pub discriminant: u64,
    pub payload: VariantPayload,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VariantPayload {
    None,
    Struct(Vec<StructField>),
    Tuple(Vec<Type>),
}

/// The wire encoding of a value.
#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Number(NumberType),
    Bool(NumberType),
    PublicKey,
    /// Text with no length prefix. On its own it runs to the end of the data.
    String(StringEncoding),
    /// Bytes with no length prefix.
    Bytes,
    /// `inner` padded with zeros (or cut off) to exactly `size` bytes.
    FixedSize { size: usize, inner: Box<Type> },
    /// `inner` preceded by its byte length.
    SizePrefix { prefix: NumberType, inner: Box<Type> },
    Array { item: Box<Type>, count: Count },
    Struct(Vec<StructField>),
    Tuple(Vec<Type>),
    /// A value that may be absent. `prefix` encodes 0 or 1; with `fixed` an
    /// absent value is still followed by zeros the size of `item`.
    Option { item: Box<Type>, prefix: NumberType, fixed: bool },
    /// An optional value with no tag: absent means no bytes at all.
    RemainderOption(Box<Type>),
    /// An optional value with no tag: absent is written as all zeros.
    ZeroableOption(Box<Type>),
    Enum { variants: Vec<EnumVariant>, size: NumberType },
    /// A reference to a named type in [`Program::types`].
    Defined(String),
    /// `inner` wrapped in constant bytes that callers never write.
    Wrapped { prefix: Vec<u8>, inner: Box<Type>, suffix: Vec<u8> },
    /// Something this compiler cannot encode. The string says what.
    Unsupported(String),
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Number(number) => f.write_str(number.format.name()),
            Type::Bool(_) => f.write_str("bool"),
            Type::PublicKey => f.write_str("pubkey"),
            Type::String(_) => f.write_str("string"),
            Type::Bytes => f.write_str("bytes"),
            Type::FixedSize { size, inner } => write!(f, "{inner}[{size} bytes]"),
            Type::SizePrefix { inner, .. } => write!(f, "{inner}"),
            Type::Array { item, count: Count::Fixed(n) } => write!(f, "{item}[{n}]"),
            Type::Array { item, .. } => write!(f, "{item}[]"),
            Type::Struct(fields) => {
                let fields: Vec<String> = fields.iter().map(|field| format!("{}: {}", field.name, field.ty)).collect();
                write!(f, "{{ {} }}", fields.join(", "))
            }
            Type::Tuple(items) => {
                let items: Vec<String> = items.iter().map(Type::to_string).collect();
                write!(f, "[{}]", items.join(", "))
            }
            Type::Option { item, .. } | Type::RemainderOption(item) | Type::ZeroableOption(item) => write!(f, "{item} | null"),
            Type::Enum { variants, .. } => {
                let names: Vec<String> = variants.iter().take(4).map(|variant| format!("\"{}\"", variant.name)).collect();
                write!(f, "{}{}", names.join(" | "), if variants.len() > 4 { " | …" } else { "" })
            }
            Type::Defined(name) => f.write_str(name),
            Type::Wrapped { inner, .. } => write!(f, "{inner}"),
            Type::Unsupported(what) => write!(f, "unsupported<{what}>"),
        }
    }
}

/// Lower-cases a name and drops underscores, so that `add_memo`, `addMemo`
/// and `AddMemo` compare equal.
pub fn canonical_name(name: &str) -> String {
    name.chars().filter(|c| *c != '_').flat_map(char::to_lowercase).collect()
}

/// The reason an IDL file could not be used.
#[derive(Debug)]
pub(crate) enum LoadError {
    /// The JSON is valid but is not an IDL this compiler understands.
    NotAnIdl(String),
    /// The file is an IDL but is broken.
    Invalid(String),
}

/// The set of programs available to `import`, keyed by program id.
#[derive(Clone, Debug, Default)]
pub struct IdlRegistry {
    /// The directory the IDLs were loaded from, if any.
    pub dir: Option<PathBuf>,
    programs: Vec<Arc<Program>>,
    by_address: HashMap<String, usize>,
}

impl IdlRegistry {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Loads every `*.json` file directly inside `dir`.
    ///
    /// Two IDLs describing the same program id are an error, as is a file
    /// that cannot be read or parsed. JSON files that are not IDLs at all
    /// only produce a warning.
    pub fn load_dir(dir: &Path) -> (Self, Vec<Diagnostic>) {
        let mut diagnostics = Vec::new();
        let mut files = Vec::new();
        match std::fs::read_dir(dir) {
            Ok(entries) => {
                let mut paths: Vec<PathBuf> = entries
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .filter(|path| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json")) && path.is_file())
                    .collect();
                paths.sort();
                for path in paths {
                    match std::fs::read_to_string(&path) {
                        Ok(text) => files.push((path, text)),
                        Err(error) => diagnostics.push(Diagnostic::file(Severity::Error, path, format!("cannot read IDL: {error}"))),
                    }
                }
            }
            Err(error) => diagnostics.push(Diagnostic::file(Severity::Error, dir, format!("cannot read the idls directory: {error}"))),
        }
        let (mut registry, mut more) = Self::from_sources(files);
        registry.dir = Some(dir.to_path_buf());
        diagnostics.append(&mut more);
        (registry, diagnostics)
    }

    /// Builds a registry from IDL file contents. `files` pairs each file's
    /// path (used in messages) with its JSON text.
    ///
    /// Every IDL describes one program of its own. Two files describing the
    /// same one are an error. A Codama IDL may also bundle other programs it
    /// works with (`additionalPrograms`); those are only used when no file
    /// describes that program itself, and several files bundling the same
    /// one is fine, since published IDLs routinely do.
    pub fn from_sources(files: impl IntoIterator<Item = (PathBuf, String)>) -> (Self, Vec<Diagnostic>) {
        let mut registry = IdlRegistry::default();
        let mut diagnostics = Vec::new();
        let mut bundled = Vec::new();
        for (path, text) in files {
            let mut programs = match load_idl(&path, &text) {
                Ok(programs) => programs.into_iter(),
                Err(LoadError::NotAnIdl(reason)) => {
                    diagnostics.push(
                        Diagnostic::file(Severity::Warning, &path, format!("ignoring `{}`: {reason}", file_name(&path)))
                            .with_note("note: RootScript understands Codama and Anchor IDLs"),
                    );
                    continue;
                }
                Err(LoadError::Invalid(reason)) => {
                    diagnostics.push(Diagnostic::file(Severity::Error, &path, format!("invalid IDL `{}`: {reason}", file_name(&path))));
                    continue;
                }
            };
            let Some(program) = programs.next() else { continue };
            bundled.extend(programs);
            if let Some(first) = registry.get(&program.address) {
                diagnostics.push(
                    Diagnostic::file(
                        Severity::Error,
                        &path,
                        format!("duplicate program id `{}`: both `{}` and `{}` describe it", program.address, file_name(&first.source), file_name(&path)),
                    )
                    .with_note("help: keep exactly one IDL per program id in the idls directory"),
                );
                continue;
            }
            registry.insert(program);
        }
        for program in bundled {
            if registry.get(&program.address).is_none() {
                registry.insert(program);
            }
        }
        (registry, diagnostics)
    }

    fn insert(&mut self, program: Program) {
        self.by_address.insert(program.address.clone(), self.programs.len());
        self.programs.push(Arc::new(program));
    }

    /// Looks a program up by its base58 program id.
    pub fn get(&self, address: &str) -> Option<&Arc<Program>> {
        self.by_address.get(address).map(|&i| &self.programs[i])
    }

    pub fn programs(&self) -> &[Arc<Program>] {
        &self.programs
    }

    pub fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// Parses one IDL file, detecting its format. The first program returned
/// is the one the file is about; any others are bundled with it.
fn load_idl(path: &Path, text: &str) -> Result<Vec<Program>, LoadError> {
    let json: serde_json::Value = serde_json::from_str(text).map_err(|error| LoadError::Invalid(format!("not valid JSON ({error})")))?;
    let Some(object) = json.as_object() else {
        return Err(LoadError::NotAnIdl("the top level is not a JSON object".into()));
    };
    let programs = if object.get("kind").and_then(|kind| kind.as_str()) == Some("rootNode") || object.get("standard").and_then(|s| s.as_str()) == Some("codama") {
        codama::load(&json, path)?
    } else if object.get("instructions").is_some_and(|instructions| instructions.is_array()) {
        vec![anchor::load(&json, path)?]
    } else {
        return Err(LoadError::NotAnIdl("it is neither a Codama nor an Anchor IDL".into()));
    };
    for program in &programs {
        if codec::decode_address(&program.address).is_none() {
            return Err(LoadError::Invalid(format!("program id `{}` is not a 32-byte base58 address", program.address)));
        }
    }
    Ok(programs)
}

/// Finds the `idls` directory for a source file: the nearest one in the
/// file's own directory or any directory above it.
pub fn find_idls_dir(source_path: &Path) -> Option<PathBuf> {
    let start = source_path.parent()?;
    let start = if start.as_os_str().is_empty() { Path::new(".") } else { start };
    let start = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    start.ancestors().map(|dir| dir.join("idls")).find(|candidate| candidate.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMO: &str = r#"{"kind":"rootNode","standard":"codama","version":"1.0.0","additionalPrograms":[],
        "program":{"kind":"programNode","name":"memo","publicKey":"MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr","version":"3.0.1",
        "accounts":[],"definedTypes":[],"errors":[],"pdas":[],"instructions":[]}}"#;

    #[test]
    fn rejects_two_idls_with_one_program_id() {
        let (registry, diagnostics) =
            IdlRegistry::from_sources([(PathBuf::from("idls/a.json"), MEMO.to_string()), (PathBuf::from("idls/b.json"), MEMO.to_string())]);
        assert_eq!(registry.programs().len(), 1);
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].is_error());
        assert_eq!(
            diagnostics[0].message,
            "duplicate program id `MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr`: both `a.json` and `b.json` describe it"
        );
        assert_eq!(diagnostics[0].path.as_deref(), Some(Path::new("idls/b.json")));
    }

    #[test]
    fn bundled_programs_never_count_as_duplicates() {
        // The published Token and Token-2022 IDLs both bundle the Associated
        // Token program. `ata` is a made-up bundled program per file here.
        let idl = |name: &str, id: &str, bundled: &str| {
            format!(
                r#"{{"kind":"rootNode","standard":"codama","program":{{"kind":"programNode","name":"{name}","publicKey":"{id}","instructions":[]}},
                "additionalPrograms":[{{"kind":"programNode","name":"{bundled}","publicKey":"ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL","instructions":[]}}]}}"#
            )
        };
        let token = (PathBuf::from("idls/token.json"), idl("token", "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA", "ataFromToken"));
        let token22 = (PathBuf::from("idls/token22.json"), idl("token22", "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb", "ataFromToken22"));
        let ata = (PathBuf::from("idls/z-ata.json"), idl("ata", "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL", "ignored").replace("\"additionalPrograms\":[{", "\"x\":[{"));

        // Two files bundling the same program: the first one's copy is used.
        let (registry, diagnostics) = IdlRegistry::from_sources([token.clone(), token22.clone()]);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(registry.programs().len(), 3);
        assert_eq!(registry.get("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL").unwrap().name, "ataFromToken");

        // A file that is about that program wins over every bundled copy,
        // wherever it sorts.
        let (registry, diagnostics) = IdlRegistry::from_sources([token, token22, ata]);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let program = registry.get("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL").unwrap();
        assert_eq!((program.name.as_str(), program.source.as_path()), ("ata", Path::new("idls/z-ata.json")));
    }

    #[test]
    fn classifies_unusable_files() {
        let (registry, diagnostics) = IdlRegistry::from_sources([
            (PathBuf::from("idls/broken.json"), "{".to_string()),
            (PathBuf::from("idls/package.json"), r#"{"name":"x"}"#.to_string()),
            (PathBuf::from("idls/list.json"), "[]".to_string()),
            (PathBuf::from("idls/memo.json"), MEMO.to_string()),
        ]);
        assert_eq!(registry.programs().len(), 1);
        let summary: Vec<(bool, &str)> = diagnostics.iter().map(|d| (d.is_error(), d.message.split(':').next().unwrap())).collect();
        assert_eq!(summary, [(true, "invalid IDL `broken.json`"), (false, "ignoring `package.json`"), (false, "ignoring `list.json`")]);
        assert!(registry.get("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr").is_some());
    }

    #[test]
    fn names_compare_across_casing_styles() {
        assert_eq!(canonical_name("add_memo"), canonical_name("addMemo"));
        assert_eq!(canonical_name("TransferChecked"), "transferchecked");
    }
}
