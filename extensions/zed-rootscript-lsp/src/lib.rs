//! Zed extension for RootScript: registers the language (see
//! `languages/rootscript/config.toml`) and launches `rootscript-language-server`.

use zed_extension_api::{
    self as zed, serde_json::Value, settings::LspSettings, LanguageServerId, Result, Worktree,
};

/// Language server id, as declared in `extension.toml` and used as the key in
/// Zed's `lsp` settings.
const SERVER_ID: &str = "rootscript-language-server";
/// Executable name looked up on the worktree's `PATH`.
const SERVER_BINARY: &str = "rootscript-language-server";

struct RootScriptExtension;

fn lsp_settings(language_server_id: &LanguageServerId, worktree: &Worktree) -> Result<LspSettings> {
    if language_server_id.as_ref() != SERVER_ID {
        return Err(format!(
            "unknown language server `{language_server_id}` (this extension only provides `{SERVER_ID}`)"
        ));
    }
    LspSettings::for_worktree(SERVER_ID, worktree)
        .map_err(|err| format!("failed to read `lsp.{SERVER_ID}` settings: {err}"))
}

impl zed::Extension for RootScriptExtension {
    fn new() -> Self {
        RootScriptExtension
    }

    fn language_server_command(
        &mut self,
        language_server_id: &LanguageServerId,
        worktree: &Worktree,
    ) -> Result<zed::Command> {
        let binary = lsp_settings(language_server_id, worktree)?.binary;
        let (path, args, extra_env) = match binary {
            Some(binary) => (binary.path, binary.arguments, binary.env),
            None => (None, None, None),
        };

        // 1. `lsp.rootscript-language-server.binary.path` from Zed settings.
        //    (Zed itself normally applies this before calling the extension; it
        //    is handled here as well so the order is explicit.)
        // 2. `rootscript-language-server` on the worktree's PATH.
        let command = match path {
            Some(path) => path,
            None => worktree.which(SERVER_BINARY).ok_or_else(|| {
                format!(
                    "`{SERVER_BINARY}` was not found on PATH. Install it by running \
                     `cargo install --path crates/rootscript-language-server` from the \
                     RootScript repository root (and make sure `~/.cargo/bin` is on your \
                     PATH), or set `lsp.{SERVER_ID}.binary.path` in your Zed settings."
                )
            })?,
        };

        // Zed starts the server with the worktree's shell environment and
        // layers this `env` on top, so only the user's extra variables go here.
        Ok(zed::Command {
            command,
            args: args.unwrap_or_default(),
            env: extra_env.into_iter().flatten().collect(),
        })
    }

    // `lsp.rootscript-language-server.initialization_options`. (Zed also merges
    // these over whatever the extension returns; the merge is idempotent.)
    fn language_server_initialization_options(
        &mut self,
        language_server_id: &LanguageServerId,
        worktree: &Worktree,
    ) -> Result<Option<Value>> {
        Ok(lsp_settings(language_server_id, worktree)?.initialization_options)
    }

    // `lsp.rootscript-language-server.settings`, served for
    // `workspace/configuration` and `workspace/didChangeConfiguration`. Zed only
    // sends what the extension returns here.
    fn language_server_workspace_configuration(
        &mut self,
        language_server_id: &LanguageServerId,
        worktree: &Worktree,
    ) -> Result<Option<Value>> {
        Ok(lsp_settings(language_server_id, worktree)?.settings)
    }
}

zed::register_extension!(RootScriptExtension);
