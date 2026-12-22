//! `rootscript-language-server`: the RootScript language server.
//!
//! Speaks the Language Server Protocol over stdin/stdout. Everything it logs
//! goes to stderr, because stdout carries the protocol.

/// Logs a line to stderr.
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("[rootscript-language-server] {}", format_args!($($arg)*))
    };
}

/// Logs a line to stderr when `RUST_LOG` or `ROOTSCRIPT_LSP_LOG` asks for
/// debug output.
macro_rules! debug {
    ($($arg:tt)*) => {
        if $crate::debug_enabled() {
            log!($($arg)*)
        }
    };
}

mod completion;
mod context;
mod convert;
mod definition;
mod document;
mod hover;
mod idls;
mod semantic_tokens;
mod server;
#[cfg(test)]
mod test_support;
mod transport;

use std::process::ExitCode;
use std::sync::OnceLock;

const NAME: &str = "rootscript-language-server";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const HELP: &str = "The RootScript language server. It speaks LSP over stdin and stdout.

Usage: rootscript-language-server [--stdio]

Options:
  --stdio      Use stdin/stdout (the default, and the only transport)
  --version    Print the version and exit
  --help       Print this help and exit

Set ROOTSCRIPT_LSP_LOG=debug to log every message to stderr.";

fn debug_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    // `debug`, `trace`, or a `RUST_LOG`-style directive such as
    // `rootscript_language_server=debug`.
    let wants_debug = |directive: &str| {
        let directive = directive.trim().to_ascii_lowercase();
        let level = directive.rsplit('=').next().unwrap_or_default();
        matches!(level, "debug" | "trace") && (!directive.contains('=') || directive.contains("rootscript"))
    };
    *ENABLED.get_or_init(|| ["ROOTSCRIPT_LSP_LOG", "RUST_LOG"].iter().filter_map(|name| std::env::var(name).ok()).any(|value| value.split(',').any(wants_debug)))
}

fn main() -> ExitCode {
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("{NAME} {VERSION}");
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("{NAME} {VERSION}\n{HELP}");
                return ExitCode::SUCCESS;
            }
            "--stdio" => {}
            other => log!("ignoring unknown argument `{other}`"),
        }
    }

    log!("{NAME} {VERSION} starting");
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let code = server::run(stdin.lock(), stdout.lock());
    log!("exiting with code {code}");
    ExitCode::from(code)
}
