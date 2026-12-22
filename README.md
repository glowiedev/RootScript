# RootScript

RootScript is a language for Solana programs that call other Solana programs. RootScript adds imports and program calls, checked against each program's IDL, to [RootBit](https://github.com/SrMessiSOL/rootbit), a small language that compiles directly to Solana program binaries. RootScript compiles to readable RootBit, line for line.

RootScript is to RootBit what TypeScript is to JavaScript: RootBit with higher level syntax. A RootBit program is [already a RootScript program](#rootbit-compatibility), the additions are checked when you compile, and what comes out is plain RootBit that the RootBit compiler builds as usual. The compiler, language server and tooling are written in Rust, and source files use the `.rootscript` extension.

## What it does

Calling another program from RootBit means writing the call out by hand: the program's address, every account with the right privilege, and the instruction data one encoded field at a time. This is "Hello, World" sent to the Memo program:

```root
program hello
callee memo "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"
#                  H      e       l       l       o       ,      space  W      o       r       l       d
invoke(memo, [], [u8(72),u8(101),u8(108),u8(108),u8(111),u8(44),u8(32),u8(87),u8(111),u8(114),u8(108),u8(100)])
accept
```

In RootScript you import the program and call its instruction by name:

```rootscript
program hello
import memo from "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"
memo.addMemo("Hello, World")
accept
```

`rootscript compile` turns the second into the first. It knows how to, because the Memo program's IDL sits in the project's `idls` folder: the IDL says which instructions exist, which accounts each one takes, and how its arguments are laid out as bytes.

The same goes for accounts and for values only known on chain. Here a token transfer takes its amount from the transaction:

```rootscript
program pay
import spl from "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"
input amount:u64
account source mut token
account destination mut token
account authority signer
require amount > 0
spl.transfer(amount, { source, destination, authority })
accept
```

The call compiles to

```root
invoke(spl, [write(source), write(destination), sign(authority)], [u8(3),u64(amount)])
```

RootScript put the accounts in the order the Token program expects, gave each the privilege the IDL asks for, and added the instruction's discriminator (`3`) in front of the amount.

### Mistakes are caught before RootBit sees them

A misspelt instruction, a missing or unknown account, an argument of the wrong type, a number that does not fit: these are compile errors that point at your source.

```text
error: program `memo` has no instruction `addMemoo`
 --> main.rootscript:3:6
  |
3 | memo.addMemoo("Hello, World")
  |      ^^^^^^^^
  = help: did you mean `addMemo`?
```

Declarations are checked against the IDL too. Take `mut` off `destination` in the transfer above, and the Token program would be handed an account it cannot write to:

```text
error: `destination` must be writable, but `destination` is not declared `mut`
 --> main.rootscript:8:32
  |
8 | spl.transfer(amount, { source, destination, authority })
  |                                ^^^^^^^^^^^
  = help: declare it as `account destination mut …`
```

### Everything else is RootBit

RootScript adds four things and changes nothing else:

| RootScript | Becomes |
|---|---|
| `import name from "<program id>"` | `callee name "<program id>"` |
| `name.instruction(args, { accounts })` | `invoke(name, [...], [...])` |
| `// comment` | `# comment` |
| a trailing `;` on any line | nothing |

Every other line is passed through as written, so accounts, inputs, `require`, `if`, `match`, `for`, functions, PDAs and hand-written `invoke` all work as they do in RootBit. Line N of the output comes from line N of the source, so a line number in a RootBit error points at the right line of your `.rootscript` file.

This is what lets existing RootBit code be used as it is. [RootBit compatibility](#rootbit-compatibility) goes through what that covers.

## Installing

RootScript builds with [Rust](https://rustup.rs) 1.85 or newer. From a checkout of this repository:

```sh
cargo install --path crates/rootscript-cli               # the `rootscript` compiler
cargo install --path crates/rootscript-language-server   # optional: editor support
```

To turn the RootBit that RootScript produces into a deployable program you also need the [RootBit compiler](https://github.com/SrMessiSOL/rootbit).

## Getting started

A RootScript project is a folder with your source and an `idls` folder beside it:

```text
my-program/
├── idls/
│   └── memo.json        one IDL per program you call
└── main.rootscript
```

1. Drop the JSON IDL of each program you want to call into `idls/`. Codama IDLs (such as the ones the [solana-program](https://github.com/solana-program) repositories publish) and Anchor IDLs are both understood. File names do not matter; an import finds its IDL by program id.
2. Write `main.rootscript`, importing each program by its id.
3. Compile it, then build the result with RootBit:

```sh
rootscript compile main.rootscript     # writes main.root next to the source
rootbit build main.root                # writes build/main.so
```

`--out <path>` writes the RootBit somewhere else (`-` for stdout) and `--idls <dir>` reads IDLs from another folder. The build fails, and writes nothing, if the source has errors or if two IDLs in the folder describe the same program id.

The [`examples`](examples) folder has two complete projects to start from: [`memo`](examples/memo), the program above, and [`token-transfer`](examples/token-transfer).

## RootBit compatibility

RootScript is a superset of RootBit. Any `.root` code works in a `.rootscript` file as it stands, whether that is a whole program or a few lines among RootScript ones.

### A `.root` file is already a `.rootscript` file

Rename it and compile:

```sh
mv main.root main.rootscript
rootscript compile main.rootscript     # writes main.root: the program you started with
```

Nothing has to be converted first, and no `idls` folder is needed until the file has its first `import`. From then on `main.root` is build output that every compile rewrites, so make your edits in `main.rootscript`.

This works because of how the compiler reads a file. It goes line by line and rewrites only the four forms in [the table above](#everything-else-is-rootbit). Every other line is copied to the output as written. RootScript reads those lines only to learn the names they declare and never rejects one, so it makes no difference which RootBit features a line uses: layouts, generic functions, `prove` contracts, `solana.` library calls, modules brought in with `use`. RootBit checks those lines when it builds the output. Because line numbers are kept, its errors point at the right line of the `.rootscript` file.

The copy keeps indentation, `#` comments and blank lines. Only spacing that RootBit ignores is tidied: spaces at the end of a line are dropped, a comment after code is set one space from it, and Windows line endings become plain newlines.

### Nothing in RootBit changes meaning

The four forms that RootScript reads for itself are ones RootBit rejects, so no working RootBit program contains them:

| RootScript reads | What RootBit makes of the same text |
|---|---|
| a line that starts with `import` | an error: RootBit has no `import` statement, and reserves the word so nothing can be named it |
| a line that starts with `name.name(` | an error. The one exception, RootBit's own `solana.…(…)` library calls, is left alone |
| `//` outside a string | an error: RootBit divides with `/` |
| `;` at the end of a line | an error |

These were checked against RootBit 3.4.0. All 71 `.root` programs in the RootBit repository come out of `rootscript compile` byte for byte as they went in.

### RootBit and RootScript in one file

The two mix line by line, so a program can move over one call at a time. In this one the Token transfer is still the hand-written RootBit it always was, and only the Memo call has become RootScript:

```rootscript
program settle
callee spl "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"
import memo from "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"
input amount:u64
account source mut token
account destination mut token
account authority signer
if amount > 0
    # 3 is the Token program's Transfer instruction
    invoke(spl, [write(source), write(destination), sign(authority)], [u8(3), u64(amount)])
else
    memo.addMemo("none")
end
accept
```

Converting the transfer as well, to `import spl from "…"` and `spl.transfer(amount, { source, destination, authority })`, changes the source and nothing else. The all-RootBit original, this half-converted file and the fully converted one build to the same program binary, byte for byte.

A few things to know when mixing:

* **Programs without an IDL stay on `callee` and `invoke`.** An `import` needs the program's IDL in the `idls` folder. A `callee` needs nothing.
* **A hand-written `invoke` can use an imported name.** `import memo from "…"` becomes `callee memo "…"` in the output, so `invoke(memo, [], [u8(103), u8(109)])` works beside `memo.addMemo(…)`.
* **A call needs an `import`.** `memo.addMemo(…)` on a name declared with `callee` is an error that asks you to change the declaration to `import`.
* **RootBit projects keep their layout.** In a project made with `rootbit new`, put `main.rootscript` in `src/` where `main.root` was, and the `idls` folder at the project root. Compile, then run `rootbit build` as before. Modules added with `rootbit add` and brought in with `use` work unchanged. RootBit reads the module files itself, so those stay plain RootBit.

RootScript's rules apply to RootScript's lines only. A hand-written `invoke` is not checked against an IDL, and what may follow it is for RootBit to judge.

## Editor support

`rootscript-language-server` speaks the Language Server Protocol, so it works with any editor that does. It reports errors as you type, completes instruction and account names from your IDLs, and shows on hover what a program offers and the RootBit a call compiles to. It also provides signature help and go to definition, which jumps into the IDL.

For [Zed](https://zed.dev), the extension in [`extensions/zed-rootscript-lsp`](extensions/zed-rootscript-lsp) starts the server and adds syntax colours, the outline, bracket matching and indentation. Its [README](extensions/zed-rootscript-lsp/README.md) explains how to install it.

## Documentation

* [RootScript language guide](LANGUAGE.md): imports, calls, accounts, what you can write for each argument type, and the rules inherited from RootBit
* [Examples](examples/README.md)
* [Zed extension](extensions/zed-rootscript-lsp/README.md)
* [RootBit language guide](https://github.com/SrMessiSOL/rootbit/blob/main/LANGUAGE.md), for everything RootScript passes through

## What is in this repository

| Path | What it is |
|---|---|
| [`crates/rootscript`](crates/rootscript) | The compiler as a library: parser, IDL loaders, instruction encoder and the RootBit output |
| [`crates/rootscript-cli`](crates/rootscript-cli) | The `rootscript` command |
| [`crates/rootscript-language-server`](crates/rootscript-language-server) | The language server |
| [`extensions/zed-rootscript-lsp`](extensions/zed-rootscript-lsp) | The Zed extension and its tree-sitter grammar |
| [`examples`](examples) | Sample projects with their IDLs and compiled output |

## Contributing

Build and test everything with

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The tests recompile the examples and fail if a checked-in `main.root` no longer matches, so regenerate those with `rootscript compile` when you change the compiler's output. The Zed extension is built by Zed itself and is not part of the Cargo workspace; its grammar has its own tests, described in the extension's README.

## Limits to know about

* A program call ends its path: RootBit lets nothing run after one except `else`, `end` and the final `accept`. RootScript warns when a statement follows a call.
* One call can carry up to 488 bytes of constant instruction data, a limit that comes from RootBit.
* Text and floating point arguments must be literals, because RootBit computes only whole numbers and public keys on chain. Text that arrives in the transaction can be passed as bytes with `raw(...)`.
* Anchor generics, 256-bit integers and map types cannot be encoded yet. Such an argument can be given as bytes with `raw(...)`.
* RootBit 3.4.0 refuses a call that passes the called program as one of its own accounts, which Anchor programs that emit events need. RootScript writes the call; it takes a RootBit that accepts it to build the result.

The [language guide](LANGUAGE.md) covers each of these.
