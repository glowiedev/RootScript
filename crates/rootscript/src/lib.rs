//! RootScript: RootBit with higher level syntax.
//!
//! A `.rootscript` file is a RootBit program plus two conveniences:
//!
//! ```text
//! import memo from "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"
//! memo.addMemo("Hello, World")
//! ```
//!
//! `import` pins a program by id and binds its IDL (found in the project's
//! `idls` folder) to a name. A call through that name is lowered to a
//! RootBit `invoke(...)` whose accounts and instruction data are worked out
//! from the IDL. Everything else is passed through to RootBit unchanged.
//!
//! The entry points are [`analyze`] for source text already in memory and
//! [`compile_file`] for a file on disk.

pub mod ast;
pub mod diagnostics;
pub mod encode;
pub mod highlight;
pub mod idl;
pub mod lexer;
pub mod parser;
pub mod rootbit;
pub mod span;
pub mod transpile;

use std::path::{Path, PathBuf};

pub use diagnostics::{Diagnostic, Severity};
pub use highlight::{highlight, HighlightKind, HighlightToken};
pub use idl::{find_idls_dir, IdlRegistry};
pub use span::{LineIndex, Position, Span};
pub use transpile::{analyze, Analysis, CallInfo, ImportInfo};

/// File extension of RootScript sources, without the dot.
pub const SOURCE_EXTENSION: &str = "rootscript";
/// File extension of the RootBit output, without the dot.
pub const OUTPUT_EXTENSION: &str = "root";

/// The outcome of compiling a file from disk.
#[derive(Debug)]
pub struct Compilation {
    pub source: String,
    /// The `idls` directory that was used, if one was found.
    pub idls_dir: Option<PathBuf>,
    /// Problems with the IDL files themselves, such as two IDLs describing
    /// the same program id. These are not tied to a place in the source.
    pub idl_diagnostics: Vec<Diagnostic>,
    pub analysis: Analysis,
}

impl Compilation {
    /// The RootBit program, unless the IDLs or the source have errors.
    pub fn output(&self) -> Option<&str> {
        if self.idl_diagnostics.iter().any(Diagnostic::is_error) {
            return None;
        }
        self.analysis.output.as_deref()
    }

    /// Every diagnostic, IDL problems first.
    pub fn diagnostics(&self) -> impl Iterator<Item = &Diagnostic> {
        self.idl_diagnostics.iter().chain(&self.analysis.diagnostics)
    }
}

/// Compiles the RootScript file at `path`.
///
/// IDLs are read from `idls_dir` when given. Otherwise the nearest `idls`
/// directory is used: the one next to the source file, or failing that the
/// one in the closest directory above it.
pub fn compile_file(path: &Path, idls_dir: Option<&Path>) -> std::io::Result<Compilation> {
    let source = std::fs::read_to_string(path)?;
    let idls_dir = idls_dir.map(Path::to_path_buf).or_else(|| find_idls_dir(path));
    let (registry, idl_diagnostics) = match &idls_dir {
        Some(dir) => IdlRegistry::load_dir(dir),
        None => (IdlRegistry::empty(), Vec::new()),
    };
    let analysis = analyze(&source, &registry);
    Ok(Compilation { source, idls_dir, idl_diagnostics, analysis })
}
