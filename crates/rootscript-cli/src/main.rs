//! The `rootscript` command line tool.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use rootscript::{diagnostics::render_all, Diagnostic, OUTPUT_EXTENSION};

#[derive(Parser)]
#[command(name = "rootscript", version, about = "RootScript: RootBit with higher level syntax")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Transpile a .rootscript file to RootBit (.root)
    Compile {
        /// The RootScript source file, e.g. main.rootscript
        input: PathBuf,
        /// Where to write the RootBit output [default: the input path with a .root extension]. Use `-` for stdout
        #[arg(short, long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Directory holding the IDL JSON files [default: the nearest `idls` folder at or above the input]
        #[arg(long, value_name = "DIR")]
        idls: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let Command::Compile { input, out, idls } = Cli::parse().command;
    match compile(&input, out.as_deref(), idls.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            if !message.is_empty() {
                eprintln!("{}: {message}", paint("1;31", "error"));
            }
            ExitCode::FAILURE
        }
    }
}

/// Compiles `input`. An `Err` with an empty message means the problems have
/// already been printed.
fn compile(input: &Path, out: Option<&Path>, idls: Option<&Path>) -> Result<(), String> {
    if let Some(dir) = idls {
        if !dir.is_dir() {
            return Err(format!("`{}` is not a directory", dir.display()));
        }
    }
    let to_stdout = out == Some(Path::new("-"));
    let output_path = out.map(Path::to_path_buf).unwrap_or_else(|| input.with_extension(OUTPUT_EXTENSION));
    if !to_stdout && same_file(input, &output_path) {
        return Err(format!("the output would overwrite the input `{}`; pass --out to choose another path", input.display()));
    }

    let compilation = rootscript::compile_file(input, idls).map_err(|error| format!("cannot read `{}`: {error}", input.display()))?;

    let diagnostics: Vec<Diagnostic> = compilation.diagnostics().cloned().collect();
    eprint!("{}", render_all(&diagnostics, input, &compilation.source, use_color()));
    let errors = diagnostics.iter().filter(|diagnostic| diagnostic.is_error()).count();
    let warnings = diagnostics.len() - errors;

    let Some(output) = compilation.output() else {
        eprintln!("{}: could not compile `{}` ({})", paint("1;31", "error"), input.display(), count(errors, "error"));
        return Err(String::new());
    };

    if to_stdout {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(output.as_bytes()).and_then(|()| stdout.flush()).map_err(|error| format!("cannot write to stdout: {error}"))?;
    } else {
        std::fs::write(&output_path, output).map_err(|error| format!("cannot write `{}`: {error}", output_path.display()))?;
        let summary = if warnings > 0 { format!(" ({})", count(warnings, "warning")) } else { String::new() };
        eprintln!("{} {} -> {}{summary}", paint("1;32", "Compiled"), input.display(), output_path.display());
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn use_color() -> bool {
    std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn paint(code: &str, text: &str) -> String {
    if use_color() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}
