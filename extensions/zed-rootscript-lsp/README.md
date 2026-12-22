# zed-rootscript-lsp

A Zed extension for RootScript. It does two things:

- Registers the **RootScript** language for `*.rootscript` files: syntax
  colours, the outline, bracket matching, indentation, `//` and `#` comments,
  and auto-closing `()`, `[]`, `{}`, `""` and `''`. These come from the
  tree-sitter grammar in [`tree-sitter-rootscript`](tree-sitter-rootscript)
  and the queries in [`languages/rootscript`](languages/rootscript), and need
  no settings.
- Starts **`rootscript-language-server`** (from `crates/rootscript-language-server`
  in this repository) over stdio. The server provides diagnostics, completion,
  hover, signature help and go-to-definition, using the IDLs in your project's
  `idls` folder.

The extension id is `rootscript`. Zed's extension ids must not contain `zed` or
`extension`, so it is not named after this directory. The language server id
is `rootscript-language-server`.

Written for Zed 1.33.0 and `zed_extension_api` 0.7.0. Stable Zed accepts
extension API versions up to 0.7.0.

## 1. Install the language server

Run this from the root of the RootScript repository:

```sh
cargo install --path crates/rootscript-language-server
```

This puts `rootscript-language-server` in `~/.cargo/bin`, which must be on the
`PATH` that Zed sees. Zed uses your login shell's environment for the project.
To check:

```sh
which rootscript-language-server
```

If the binary is missing, Zed's language server logs show an error. The error
tells you to run the command above or to set a binary path (see "Using a
different binary" below). Colours and the outline work without the server.

## 2. Install the extension as a dev extension

You need Rust installed through [rustup](https://rustup.rs). Zed builds the
extension with your local `cargo` for the `wasm32-wasip2` target, and adds that
target itself when Rust comes from rustup. It also builds the grammar. For that
Zed does not read the `tree-sitter-rootscript` folder beside the extension: it
downloads the commit of this repository that `extension.toml` names, so the
first build needs network access.

1. Open the command palette and run **`zed: install dev extension`**. You can
   also click **Install Dev Extension** on the Extensions page.
2. Choose this directory: `extensions/zed-rootscript-lsp`.

Zed compiles the extension in place, writing `target/`, `grammars/` and
`extension.wasm` here (all git-ignored). After you edit the extension, its
queries or its grammar, run **`zed: rebuild dev extension`**.

## Colours

| In the source | Coloured as |
|---|---|
| `import`, `from`, `program`, `account`, `if`, `accept`, … | keyword |
| the program in `import memo …` and `memo.addMemo(…)` | type |
| the instruction in `memo.addMemo(…)` | function |
| program ids in `import` and `callee` | special string |
| `signer`, `mut`, `owned`, `token`, … | attribute |
| keys in `{ source: vault }`, fields in `amount:u64` and `state.total` | property |
| `u8`, `u64`, `u128`, `pubkey` | built-in type |
| `invoke`, `read`, `write`, `sign`, … | built-in function |
| strings, escapes such as `\n`, numbers, `true` / `false`, `null`, comments | as usual |

Your theme decides the actual colours. RootBit lines are coloured the same way
as in a `.root` file.

### Optional: add the language server's knowledge

The grammar colours by shape. It cannot know, for example, that `spl` in
`invoke(spl, …)` is a program you imported. The language server can, and Zed
will layer what it knows on top of the grammar's colours if you ask it to.
Open your settings with `zed: open settings file` and add:

```jsonc
{
  "languages": {
    "RootScript": {
      "semantic_tokens": "combined"
    }
  }
}
```

The `semantic_tokens` setting takes `"off"` (the default), `"combined"` or
`"full"`. After you change it, run **`editor: restart language server`**. To
see which tokens the server sends, use **`dev: open highlights tree view`**.

## Using a different binary, and passing options

Everything goes under the `lsp` key in your settings, keyed by the language
server id:

```jsonc
{
  "lsp": {
    "rootscript-language-server": {
      "binary": {
        // A relative path is resolved against the project root.
        "path": "/absolute/path/to/RootScript/target/debug/rootscript-language-server",
        "arguments": [],
        // Makes the server log more to stderr (see `dev: open language server logs`).
        "env": { "ROOTSCRIPT_LSP_LOG": "debug" }
      },
      // Sent as `initializationOptions` in the LSP `initialize` request.
      "initialization_options": {},
      // Returned for `workspace/configuration` requests.
      "settings": {}
    }
  }
}
```

The extension picks the binary in this order:

1. `lsp.rootscript-language-server.binary.path`, if you set it.
2. `rootscript-language-server` on the project's `PATH`.

If you set only `arguments` or `env`, they are applied to the binary found on
`PATH`.

## Changing the grammar

The grammar's files are part of this repository, in `tree-sitter-rootscript`.
Zed builds a grammar from a commit of a git repository, so `extension.toml`
names this repository (`repository`), one of its commits (`rev`) and the
grammar's folder in it (`path`). Zed builds the grammar as it is in that
commit, whatever the folder beside the extension holds, so a change takes two
commits: one for the grammar, and one that moves `rev` to it.

```sh
cd tree-sitter-rootscript
npm install          # once: installs the tree-sitter CLI into node_modules
# edit grammar.js
npm run generate     # rewrites src/parser.c
npm test             # runs test/corpus
git commit -am "…"
git push             # Zed downloads the commit, so it has to be published
git rev-parse HEAD   # the commit id to put in `rev` in ../extension.toml
```

Commit the new `rev` as well, then run **`zed: rebuild dev extension`**. The
queries in `languages/rootscript` (`highlights.scm`, `outline.scm`,
`brackets.scm`, `indents.scm`, `overrides.scm`) are plain files and only need
the rebuild.

To try a grammar change before publishing it, commit it locally and point the
extension at your own clone for a while: set `repository` to `file://`
followed by the absolute path of the clone's root, and `rev` to your local
commit. Zed keeps its copy of the grammar in the `grammars` folder here and
will not reuse it for a different `repository`, so delete that folder whenever
you change the setting. Leave the `file://` path out of what you commit. In a
fork, set `repository` to the fork's address.

## Troubleshooting

- **No colours after updating the extension.** Run `zed: rebuild dev extension`;
  Zed does not pick up a new grammar until it has built it. If the build
  fails, `zed: open log` says why.
- **"grammar directory … already exists, but is not a git clone of …".**
  `repository` in `extension.toml` has changed since Zed last built the
  grammar. Delete the `grammars` folder in this directory and rebuild.
- **"failed to fetch revision …".** Zed could not download the commit named by
  `rev`. Check that the commit has been pushed and that `repository` is an
  address you can read without signing in.
- **The server never starts.** In Restricted Mode, Zed waits for you to trust
  the project before it starts any language server. An untrusted project shows
  an exclamation-mark icon in the title bar.
- **For more detail,** run `zed: open log`. You can also start Zed from a
  terminal with `zed --foreground` to see verbose logs.
