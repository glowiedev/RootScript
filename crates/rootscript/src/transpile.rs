//! Analyses a RootScript file and lowers it to RootBit.
//!
//! The lowering is line for line: line N of the RootBit output comes from
//! line N of the RootScript source, so line numbers in RootBit's own error
//! messages point at the right place in the `.rootscript` file. The later
//! lines of a call written across several lines become blank lines.

use std::sync::Arc;

use crate::ast::{Call, Field, Import, Line, LineKind, SourceFile, Value, ValueKind};
use crate::diagnostics::{did_you_mean, Diagnostic};
use crate::encode::{self, Item};
use crate::idl::codec::decode_address;
use crate::idl::{AccountSpec, IdlRegistry, Instruction, OptionalAccountStrategy, Program, SignerKind};
use crate::lexer::is_identifier;
use crate::parser::parse;
use crate::rootbit::{self, format_invoke, LineClass, Meta, MetaMode, Scanner, Symbols, NODE_LIMIT};
use crate::span::{LineIndex, Span};

/// An `import` line and the program it resolved to.
#[derive(Clone, Debug)]
pub struct ImportInfo {
    pub alias: String,
    pub alias_span: Span,
    pub program_id: String,
    /// Span of the program id string, including its quotes.
    pub program_id_span: Span,
    /// Span of the whole statement.
    pub span: Span,
    /// Zero-based line of the import.
    pub line: usize,
    /// The program's IDL. `None` when no IDL in the registry has this id.
    pub program: Option<Arc<Program>>,
}

/// A program call and what it resolved to.
#[derive(Clone, Debug)]
pub struct CallInfo {
    /// The name before the dot, e.g. `memo`.
    pub alias: String,
    pub alias_span: Span,
    /// The instruction name as written, e.g. `addMemo`.
    pub instruction_name: String,
    pub instruction_span: Span,
    /// From the alias to the closing parenthesis.
    pub span: Span,
    /// The text between the parentheses.
    pub args_span: Span,
    /// Span of each argument, in order.
    pub arg_spans: Vec<Span>,
    /// Index into `arg_spans` of the accounts object, if the call has one.
    pub accounts_arg: Option<usize>,
    /// Zero-based first line of the call.
    pub line: usize,
    pub program: Option<Arc<Program>>,
    /// Index of the instruction in `program.instructions`.
    pub instruction: Option<usize>,
    /// The RootBit `invoke(...)` this call lowers to, when it is valid.
    pub lowered: Option<String>,
}

impl CallInfo {
    pub fn instruction(&self) -> Option<&Instruction> {
        self.program.as_ref().zip(self.instruction).map(|(program, index)| &program.instructions[index])
    }
}

/// The result of analysing one RootScript file.
#[derive(Clone, Debug)]
pub struct Analysis {
    pub file: SourceFile,
    /// Problems found, in source order.
    pub diagnostics: Vec<Diagnostic>,
    /// The RootBit program. `None` when there are errors.
    pub output: Option<String>,
    pub imports: Vec<ImportInfo>,
    pub calls: Vec<CallInfo>,
    /// What the RootBit lines of the file declare.
    pub symbols: Symbols,
}

impl Analysis {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }

    pub fn import(&self, alias: &str) -> Option<&ImportInfo> {
        self.imports.iter().find(|import| import.alias == alias)
    }
}

/// Analyses `source` against the programs in `registry`.
pub fn analyze(source: &str, registry: &IdlRegistry) -> Analysis {
    let index = LineIndex::new(source);
    let (file, mut diagnostics) = parse(source);

    // First pass: what every line declares. Calls may refer to accounts
    // declared anywhere, so this has to finish before any call is lowered.
    let mut scanner = Scanner::default();
    let mut imports: Vec<ImportInfo> = Vec::new();
    let mut first_statement: Option<usize> = None;
    // For each line, whether it is a RootBit statement (as opposed to a
    // declaration, a blank line or something of RootScript's own).
    let mut is_statement = vec![false; file.lines.len()];
    for (number, line) in file.lines.iter().enumerate() {
        match &line.kind {
            LineKind::Raw if !line.code.is_empty() => {
                let class = scanner.scan(&source[line.code.start..line.code.end], line.code.start);
                if class == LineClass::Statement {
                    first_statement.get_or_insert(number);
                    is_statement[number] = true;
                }
            }
            LineKind::Import(import) => {
                if let Some(statement) = first_statement {
                    diagnostics.push(
                        Diagnostic::warning("imports must come before the first statement", import.span).with_note(format!(
                            "note: RootBit requires declarations to precede statements, and line {} is a statement",
                            statement + 1
                        )),
                    );
                }
                imports.push(resolve_import(import, number, &imports, registry, &mut diagnostics));
            }
            LineKind::Call(_) => {
                first_statement.get_or_insert(number);
            }
            _ => {}
        }
    }
    let symbols = scanner.symbols;
    for import in &imports {
        let clash = symbols
            .accounts
            .iter()
            .map(|account| (&account.name, account.span))
            .chain(symbols.callees.iter().map(|callee| (&callee.name, callee.span)))
            .chain(symbols.inputs.iter().map(|input| (&input.name, input.span)))
            .find(|(name, _)| **name == import.alias);
        if let Some((_, span)) = clash {
            diagnostics.push(
                Diagnostic::error(format!("`{}` is declared twice", import.alias), import.alias_span)
                    .with_note(format!("note: it is also declared on line {}", index.line_of(span.start) + 1)),
            );
        }
    }

    // Second pass: lower each call.
    let lowering = Lowering { imports: &imports, symbols: &symbols };
    let mut calls = Vec::new();
    let mut token_transfers = Vec::new();
    for (number, line) in file.lines.iter().enumerate() {
        if let LineKind::Call(call) = &line.kind {
            let (info, token_transfer) = lowering.call(call, number, &mut diagnostics);
            calls.push(info);
            token_transfers.push(token_transfer);
        }
    }
    check_paths(source, &file, &is_statement, &calls, &token_transfers, &mut diagnostics);

    diagnostics.sort_by_key(|diagnostic| diagnostic.span.map_or(0, |span| span.start));
    let output = (!diagnostics.iter().any(Diagnostic::is_error)).then(|| emit(source, &file, &calls));
    Analysis { file, diagnostics, output, imports, calls, symbols }
}

fn resolve_import(import: &Import, line: usize, earlier: &[ImportInfo], registry: &IdlRegistry, diagnostics: &mut Vec<Diagnostic>) -> ImportInfo {
    let alias = &import.alias.name;
    let id = &import.program_id.value;
    let mut info = ImportInfo {
        alias: alias.clone(),
        alias_span: import.alias.span,
        program_id: id.clone(),
        program_id_span: import.program_id.span,
        span: import.span,
        line,
        program: None,
    };

    if rootbit::is_reserved(alias) {
        diagnostics.push(
            Diagnostic::error(format!("`{alias}` cannot be used as an import name"), import.alias.span)
                .with_note("note: RootBit reserves this word; pick another name for the program"),
        );
    }
    if earlier.iter().any(|other| other.alias == *alias) {
        diagnostics.push(Diagnostic::error(format!("`{alias}` is imported twice"), import.alias.span));
    }
    if let Some(other) = earlier.iter().find(|other| other.program_id == *id) {
        diagnostics.push(
            Diagnostic::error(format!("program `{id}` is already imported as `{}`", other.alias), import.program_id.span)
                .with_note("note: a program can only be passed to a transaction once, so import it under a single name"),
        );
    }
    if decode_address(id).is_none() {
        diagnostics.push(
            Diagnostic::error(format!("`{id}` is not a valid program id"), import.program_id.span)
                .with_note("note: a program id is a base58 string that decodes to 32 bytes"),
        );
        return info;
    }

    info.program = registry.get(id).cloned();
    if info.program.is_none() {
        let mut error = Diagnostic::error(format!("no IDL found for program `{id}`"), import.program_id.span);
        error = match &registry.dir {
            Some(dir) if registry.is_empty() => error.with_note(format!("note: `{}` contains no usable IDL", dir.display())),
            Some(dir) => {
                let known: Vec<String> = registry.programs().iter().map(|program| format!("{} ({})", program.name, program.address)).collect();
                error.with_note(format!("note: `{}` describes: {}", dir.display(), known.join(", ")))
            }
            None => error.with_note("note: no `idls` directory was found next to this file or in any directory above it"),
        };
        diagnostics.push(error.with_note("help: put the program's IDL JSON in the project's `idls` folder, or use `callee` to invoke it by hand"));
    }
    info
}

/// One account that a call passes to the callee, before it is checked
/// against the declarations.
struct PassedAccount<'a> {
    /// The account declared in the RootBit program.
    name: &'a str,
    span: Span,
    /// The IDL account (or account group) it fills.
    role: &'a str,
    writable: bool,
    signer: SignerKind,
}

struct Lowering<'a> {
    imports: &'a [ImportInfo],
    symbols: &'a Symbols,
}

impl Lowering<'_> {
    /// Lowers one call. The flag tells whether it is a classic SPL Token
    /// transfer, the one call RootBit lets another call follow.
    fn call(&self, call: &Call, line: usize, diagnostics: &mut Vec<Diagnostic>) -> (CallInfo, bool) {
        let mut info = CallInfo {
            alias: call.program.name.clone(),
            alias_span: call.program.span,
            instruction_name: call.instruction.name.clone(),
            instruction_span: call.instruction.span,
            span: call.span,
            args_span: call.args_span,
            arg_spans: call.args.iter().map(|arg| arg.span).collect(),
            accounts_arg: None,
            line,
            program: None,
            instruction: None,
            lowered: None,
        };

        let Some(import) = self.imports.iter().find(|import| import.alias == call.program.name) else {
            let name = &call.program.name;
            let mut error = Diagnostic::error(format!("unknown program `{name}`"), call.program.span);
            if let Some(suggestion) = did_you_mean(name, self.imports.iter().map(|import| import.alias.as_str())) {
                error = error.with_note(format!("help: did you mean `{suggestion}`?"));
            } else if self.symbols.callee(name).is_some() {
                error = error.with_note(format!("help: `{name}` is a `callee`; declare it with `import {name} from \"<program id>\"` to call it through its IDL"));
            } else {
                error = error.with_note(format!("help: import it first: `import {name} from \"<program id>\"`"));
            }
            diagnostics.push(error);
            return (info, false);
        };
        // A missing IDL was already reported on the import line.
        let Some(program) = &import.program else { return (info, false) };
        info.program = Some(program.clone());

        let name = &call.instruction.name;
        let Some(instruction) = program.instruction(name) else {
            let mut error = Diagnostic::error(format!("program `{}` has no instruction `{name}`", call.program.name), call.instruction.span);
            let names: Vec<&str> = program.instructions.iter().map(|ix| ix.name.as_str()).collect();
            error = match did_you_mean(name, names.iter().copied()) {
                Some(suggestion) => error.with_note(format!("help: did you mean `{suggestion}`?")),
                None if names.is_empty() => error.with_note("note: its IDL declares no instructions"),
                None => error.with_note(format!("note: its instructions are {}", list(&names))),
            };
            diagnostics.push(error);
            return (info, false);
        };
        info.instruction = program.instructions.iter().position(|ix| std::ptr::eq(ix, instruction));

        let before = diagnostics.len();
        let (data_args, accounts) = self.split_arguments(call, program, instruction);
        info.accounts_arg = accounts.map(|_| call.args.len() - 1);
        let items = self.data(call, data_args, program, instruction, diagnostics);
        let metas = self.accounts(call, accounts, import, instruction, diagnostics);
        if diagnostics.len() > before {
            return (info, false);
        }
        let token_transfer = self.is_token_transfer(import, &metas, &items);

        match format_invoke(&call.program.name, &metas, &items) {
            Ok(invoke) => info.lowered = Some(invoke),
            Err(too_large) => diagnostics.push(
                Diagnostic::error("this call is too large for a single RootBit `invoke`", call.span)
                    .with_note(format!(
                        "note: it needs about {} expression nodes for {} bytes of data and {} accounts; RootBit allows {NODE_LIMIT} per line",
                        too_large.nodes,
                        too_large.data_len,
                        metas.len()
                    ))
                    .with_note("help: shorten the data or pass fewer on-chain expressions"),
            ),
        }
        (info, token_transfer)
    }

    /// Whether a lowered call is what RootBit recognises as a classic SPL
    /// Token `Transfer` between two token accounts.
    fn is_token_transfer(&self, import: &ImportInfo, metas: &[Meta], items: &[Item]) -> bool {
        let is_token_account = |meta: &Meta| self.symbols.account(&meta.account).is_some_and(|account| account.flags.iter().any(|flag| flag == "token"));
        import.program_id == rootbit::SPL_TOKEN
            && matches!(metas, [source, destination, authority]
                if source.mode == MetaMode::Write && destination.mode == MetaMode::Write && authority.mode == MetaMode::Sign
                    && is_token_account(source) && is_token_account(destination))
            && matches!(items, [Item::Byte(3), Item::U64(_) | Item::Word(_)])
    }

    /// Separates the data arguments from the trailing accounts object.
    fn split_arguments<'c>(&self, call: &'c Call, program: &Program, instruction: &Instruction) -> (&'c [Value], Option<&'c Value>) {
        match call.args.split_last() {
            Some((last, rest)) if matches!(last.kind, ValueKind::Object(_)) && program.object_is_accounts(instruction, rest.len()) => (rest, Some(last)),
            _ => (&call.args, None),
        }
    }

    fn data(&self, call: &Call, values: &[Value], program: &Program, instruction: &Instruction, diagnostics: &mut Vec<Diagnostic>) -> Vec<Item> {
        let params = instruction.params().count();
        if values.len() > params {
            let extra = &values[params];
            let mut error = Diagnostic::error(
                format!("`{}` takes {} but {} were given", instruction.name, plural(params, "argument"), values.len()),
                extra.span.to(values[values.len() - 1].span),
            );
            if matches!(extra.kind, ValueKind::Object(_)) && instruction.accounts.is_empty() && instruction.remaining_accounts.is_empty() {
                error = error.with_note(format!("note: `{}` takes no accounts", instruction.name));
            }
            diagnostics.push(error.with_note(format!("note: {}", instruction.signature())));
            return Vec::new();
        }

        let is_account = |name: &str| self.symbols.account(name).is_some() || self.symbols.callee(name).is_some() || self.imports.iter().any(|import| import.alias == name);
        let ctx = encode::Context { types: &program.types, is_account: &is_account, fallback_span: call.instruction.span };
        let mut items = Vec::new();
        let mut supplied = values.iter();
        let mut missing = Vec::new();
        for arg in &instruction.args {
            let given = if arg.hidden { None } else { supplied.next() };
            let result = match (given, &arg.default) {
                (Some(value), _) => encode::encode(&arg.ty, value, &ctx, &mut items),
                (None, Some(default)) => encode::encode(&arg.ty, &Value { kind: default.clone(), span: Span::default() }, &ctx, &mut items)
                    .map_err(|error| Diagnostic { message: format!("cannot encode the IDL's default for `{}`: {}", arg.name, error.message), ..error }),
                (None, None) => {
                    missing.push(format!("`{}`", arg.name));
                    Ok(())
                }
            };
            if let Err(error) = result {
                diagnostics.push(error);
            }
        }
        if !missing.is_empty() {
            let close = Span::new(call.span.end - 1, call.span.end);
            diagnostics.push(
                Diagnostic::error(format!("missing {} {}", if missing.len() == 1 { "argument" } else { "arguments" }, missing.join(", ")), close)
                    .with_note(format!("note: {}", instruction.signature())),
            );
        }
        items
    }

    fn accounts(&self, call: &Call, object: Option<&Value>, import: &ImportInfo, instruction: &Instruction, diagnostics: &mut Vec<Diagnostic>) -> Vec<Meta> {
        let entries: &[Field] = match object.map(|value| &value.kind) {
            Some(ValueKind::Object(entries)) => entries,
            _ => &[],
        };
        let entry = |name: &str| entries.iter().find(|entry| crate::idl::canonical_name(&entry.key.name) == crate::idl::canonical_name(name));

        // Entries that name nothing the instruction takes.
        for field in entries {
            if instruction.account(&field.key.name).is_some() || instruction.remaining(&field.key.name).is_some() {
                continue;
            }
            let names: Vec<&str> =
                instruction.accounts.iter().map(|account| account.name.as_str()).chain(instruction.remaining_accounts.iter().map(|group| group.name.as_str())).collect();
            let error = Diagnostic::error(format!("`{}` takes no account named `{}`", instruction.name, field.key.name), field.key.span);
            diagnostics.push(match did_you_mean(&field.key.name, names.iter().copied()) {
                Some(suggestion) => error.with_note(format!("help: did you mean `{suggestion}`?")),
                None => error.with_note(format!("note: its accounts are {}", list(&names))),
            });
        }

        let mut passed: Vec<PassedAccount> = Vec::new();
        let mut missing: Vec<&str> = Vec::new();
        for spec in &instruction.accounts {
            match entry(&spec.name) {
                Some(field) if field.value.kind == ValueKind::Null => self.omit(spec, import, instruction, field.value.span, diagnostics),
                Some(field) => {
                    if let Some(name) = self.account_name(&field.value, &spec.name, diagnostics) {
                        passed.push(PassedAccount { name, span: field.value.span, role: &spec.name, writable: spec.writable, signer: spec.signer });
                    }
                }
                None => match &spec.default_address {
                    // An account fixed to the address of a program this file
                    // declares is passed without being asked for.
                    Some(address) if spec.may_be_program() && self.program_at(address).is_some() => {
                        let name = self.program_at(address).expect("checked by the guard");
                        passed.push(PassedAccount { name, span: call.instruction.span, role: &spec.name, writable: spec.writable, signer: spec.signer });
                    }
                    _ if spec.optional => self.omit(spec, import, instruction, call.instruction.span, diagnostics),
                    Some(address) if spec.may_be_program() => diagnostics.push(
                        Diagnostic::error(format!("account `{}` is fixed to `{address}`, which this program does not declare", spec.name), call.instruction.span)
                            .with_note(format!("help: if it is a program, add `import <name> from \"{address}\"` or `callee <name> \"{address}\"` and it is passed for you"))
                            .with_note(format!("help: otherwise declare an `account` for it and pass it: `{}: <account>`", spec.name)),
                    ),
                    Some(address) => diagnostics.push(
                        Diagnostic::error(format!("missing account `{}`", spec.name), call.instruction.span)
                            .with_note(format!("note: the IDL fixes it to `{address}`; the called program checks that the account you pass has this address"))
                            .with_note(format!("help: declare an `account` for it and pass it: `{}: <account>`", spec.name)),
                    ),
                    None => missing.push(&spec.name),
                },
            }
        }
        for group in &instruction.remaining_accounts {
            match entry(&group.name) {
                Some(field) => match &field.value.kind {
                    ValueKind::Array(items) => {
                        for item in items {
                            if let Some(name) = self.account_name(item, &group.name, diagnostics) {
                                passed.push(PassedAccount { name, span: item.span, role: &group.name, writable: group.writable, signer: group.signer });
                            }
                        }
                    }
                    other => diagnostics.push(
                        Diagnostic::error(format!("`{}` is a list of accounts, found {}", group.name, other.describe()), field.value.span)
                            .with_note(format!("help: write `{}: [first, second]`", group.name)),
                    ),
                },
                None if group.optional => {}
                None => missing.push(&group.name),
            }
        }
        if !missing.is_empty() {
            let span = object.map_or(Span::new(call.span.end - 1, call.span.end), |value| value.span);
            let quoted: Vec<String> = missing.iter().map(|name| format!("`{name}`")).collect();
            let mut error = Diagnostic::error(format!("missing {} {}", if missing.len() == 1 { "account" } else { "accounts" }, quoted.join(", ")), span);
            if object.is_none() {
                error = error.with_note(format!("help: pass the accounts as the last argument: `{{ {} }}`", missing.join(", ")));
            }
            diagnostics.push(error.with_note(format!("note: {}", instruction.signature())));
        }

        let mut metas: Vec<Meta> = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for account in &passed {
            // The program being called may be one of its own accounts: an
            // Anchor program that emits events by calling itself takes one.
            // RootBit 3.4.0 refuses such a call, which is for it to say.
            if seen.contains(&account.name) {
                diagnostics.push(
                    Diagnostic::error(format!("account `{}` is passed twice", account.name), account.span)
                        .with_note("note: RootBit requires the accounts of a call to be distinct"),
                );
                continue;
            }
            seen.push(account.name);
            if let Some(mode) = self.mode(account, diagnostics) {
                metas.push(Meta { mode, account: account.name.to_string() });
            }
        }
        metas
    }

    /// Handles an optional account the call leaves out.
    fn omit(&self, spec: &AccountSpec, import: &ImportInfo, instruction: &Instruction, span: Span, diagnostics: &mut Vec<Diagnostic>) {
        if !spec.optional {
            diagnostics.push(Diagnostic::error(format!("account `{}` is required and cannot be `null`", spec.name), span));
        } else if instruction.optional_account_strategy == OptionalAccountStrategy::ProgramId {
            diagnostics.push(
                Diagnostic::error(format!("optional account `{}` has to be passed", spec.name), span)
                    .with_note("note: this program expects its own id in place of a missing account")
                    .with_note(format!("help: to leave it out, pass the program itself: `{}: {}`", spec.name, import.alias)),
            );
        }
    }

    /// The declared account a value names, reporting anything else.
    fn account_name<'v>(&self, value: &'v Value, role: &str, diagnostics: &mut Vec<Diagnostic>) -> Option<&'v str> {
        match &value.kind {
            ValueKind::Expr(name) if is_identifier(name) => Some(name),
            ValueKind::Expr(expr) if expr.strip_suffix(".key").is_some_and(is_identifier) => {
                let name = expr.strip_suffix(".key").expect("checked above");
                diagnostics.push(
                    Diagnostic::error(format!("`{role}` takes the account itself, not its key"), value.span).with_note(format!("help: write `{name}`")),
                );
                None
            }
            other => {
                diagnostics.push(
                    Diagnostic::error(format!("`{role}` takes the name of a declared account, found {}", other.describe()), value.span)
                        .with_note("note: RootBit can only pass accounts that the program declares with `account`"),
                );
                None
            }
        }
    }

    /// The name under which this program declares the program at `address`.
    fn program_at(&self, address: &str) -> Option<&str> {
        self.imports
            .iter()
            .find(|import| import.program_id == address)
            .map(|import| import.alias.as_str())
            .or_else(|| self.symbols.callees.iter().find(|callee| callee.address == address).map(|callee| callee.name.as_str()))
    }

    /// Checks a passed account against its declaration and picks the
    /// privilege it is forwarded with.
    fn mode(&self, account: &PassedAccount, diagnostics: &mut Vec<Diagnostic>) -> Option<MetaMode> {
        let name = account.name;
        if let Some(declared) = self.symbols.account(name) {
            let mut ok = true;
            if account.writable && !declared.is_writable() {
                diagnostics.push(
                    Diagnostic::error(format!("`{}` must be writable, but `{name}` is not declared `mut`", account.role), account.span)
                        .with_note(format!("help: declare it as `account {name} mut …`")),
                );
                ok = false;
            }
            if account.signer == SignerKind::Yes && !declared.can_sign() {
                diagnostics.push(
                    Diagnostic::error(format!("`{}` must sign, but `{name}` is neither declared `signer` nor derived with `pda`", account.role), account.span)
                        .with_note(format!("help: declare it as `account {name} signer …`, or derive it with `pda {name} = [...]`")),
                );
                ok = false;
            }
            let signs = account.signer == SignerKind::Yes || (account.signer == SignerKind::Either && declared.can_sign());
            return ok.then_some(MetaMode::new(account.writable, signs));
        }
        let is_program = self.symbols.callee(name).is_some() || self.imports.iter().any(|import| import.alias == name);
        if is_program {
            if account.writable || account.signer == SignerKind::Yes {
                diagnostics.push(Diagnostic::error(
                    format!("`{}` must be {}, but `{name}` is a program", account.role, if account.writable { "writable" } else { "a signer" }),
                    account.span,
                ));
                return None;
            }
            return Some(MetaMode::Read);
        }
        let mut error = Diagnostic::error(format!("unknown account `{name}`"), account.span);
        error = match did_you_mean(name, self.symbols.accounts.iter().map(|declared| declared.name.as_str())) {
            Some(suggestion) => error.with_note(format!("help: did you mean `{suggestion}`?")),
            None => error.with_note(format!("help: declare it first: `account {name}`")),
        };
        diagnostics.push(error);
        None
    }
}

fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn list(names: &[&str]) -> String {
    const SHOWN: usize = 12;
    let mut text = names.iter().take(SHOWN).map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ");
    if names.len() > SHOWN {
        text.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    text
}

/// Warns about statements that follow a program call.
///
/// RootBit ends a path at a cross-program call: after one, only `else`,
/// `end` and the program's final `accept` may follow, and that still holds
/// after the block containing the call has closed. The single exception is
/// a pair of classic SPL Token transfers written back to back. RootBit has
/// the final say, so these are warnings, and its own `invoke(...)` lines
/// are left for it to judge.
fn check_paths(source: &str, file: &SourceFile, is_statement: &[bool], calls: &[CallInfo], token_transfers: &[bool], diagnostics: &mut Vec<Diagnostic>) {
    /// The call that ended the current path.
    #[derive(Clone)]
    struct Ended {
        call: String,
        line: usize,
        /// First half of a token transfer pair; the second may follow.
        awaiting_second_transfer: bool,
    }

    let code = |line: &Line| &source[line.code.start..line.code.end];
    let head = |line: &Line| code(line).split(|c: char| !crate::lexer::is_ident_continue(c)).next().unwrap_or("");
    // Lines that execute, in order: RootBit statements and RootScript calls.
    let executed: Vec<usize> =
        (0..file.lines.len()).filter(|&number| is_statement[number] || matches!(file.lines[number].kind, LineKind::Call(_))).collect();
    let final_accept = executed.last().copied().filter(|&number| code(&file.lines[number]) == "accept");

    let mut ended: Option<Ended> = None;
    // One entry per open `if` / `match`: a call that ended an earlier branch.
    let mut blocks: Vec<Option<Ended>> = Vec::new();
    let mut next_call = 0;
    for (position, &number) in executed.iter().enumerate() {
        let line = &file.lines[number];
        let is_call = matches!(line.kind, LineKind::Call(_));
        let call_index = is_call.then(|| {
            next_call += 1;
            next_call - 1
        });
        let word = if is_call { "" } else { head(line) };
        match word {
            "else" | "case" => {
                if let Some(block) = blocks.last_mut() {
                    *block = block.take().or(ended.take());
                }
                ended = None;
                continue;
            }
            "end" => {
                ended = ended.or(blocks.pop().flatten());
                continue;
            }
            // Loops are unrolled by RootBit before this rule applies.
            "done" => continue,
            _ => {}
        }

        let is_raw_invoke = word == "invoke";
        if let Some(previous) = ended.take() {
            let completes_pair = previous.awaiting_second_transfer && (is_raw_invoke || call_index.is_some_and(|index| token_transfers[index]));
            if completes_pair {
                if let Some(index) = call_index {
                    ended = Some(Ended { call: format!("{}.{}", calls[index].alias, calls[index].instruction_name), line: number, awaiting_second_transfer: false });
                }
                continue;
            }
            if Some(number) != final_accept {
                diagnostics.push(
                    Diagnostic::warning("nothing can run after a program call", line.code)
                        .with_note(format!("note: RootBit ends the path at `{}(…)` on line {}; only `else`, `end` and the final `accept` may follow it", previous.call, previous.line + 1))
                        .with_note("help: make the call the last statement on its path"),
                );
            }
        }
        match word {
            "if" | "match" => blocks.push(None),
            _ => {}
        }
        if let Some(index) = call_index {
            // RootBit pairs a transfer with the statement right after it.
            let followed_by_transfer = executed.get(position + 1).is_some_and(|&next| match &file.lines[next].kind {
                LineKind::Call(_) => token_transfers.get(index + 1).copied().unwrap_or(false),
                _ => head(&file.lines[next]) == "invoke",
            });
            ended = Some(Ended {
                call: format!("{}.{}", calls[index].alias, calls[index].instruction_name),
                line: number,
                awaiting_second_transfer: token_transfers[index] && followed_by_transfer,
            });
        }
    }
}

/// Writes the RootBit program, one output line per source line.
fn emit(source: &str, file: &SourceFile, calls: &[CallInfo]) -> String {
    let mut calls = calls.iter();
    let mut out = String::with_capacity(source.len());
    for (number, line) in file.lines.iter().enumerate() {
        if number > 0 {
            out.push('\n');
        }
        let indent = &source[line.span.start..line.code.start.min(line.comment.map_or(usize::MAX, |comment| comment.start))];
        let code = match &line.kind {
            LineKind::Raw => source[line.code.start..line.code.end].to_string(),
            LineKind::Import(import) => format!("callee {} \"{}\"", import.alias.name, import.program_id.value),
            LineKind::Call(_) => calls.next().and_then(|call| call.lowered.clone()).unwrap_or_default(),
            LineKind::Continuation | LineKind::Invalid => String::new(),
        };
        let mut text = format!("{indent}{code}");
        if let Some(comment) = comment_text(source, line) {
            if !code.is_empty() {
                text.push(' ');
            }
            text.push_str(&comment);
        }
        out.push_str(text.trim_end());
    }
    out
}

/// The line's comment in RootBit form (`#`), if it has one.
fn comment_text(source: &str, line: &Line) -> Option<String> {
    let comment = &source[line.comment?.start..line.comment?.end];
    Some(match comment.strip_prefix("//") {
        Some(body) => format!("#{body}"),
        None => comment.to_string(),
    })
}
