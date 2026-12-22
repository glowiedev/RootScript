# RootScript language guide

RootScript is [RootBit](https://github.com/SrMessiSOL/rootbit/blob/main/LANGUAGE.md) with higher level syntax. A `.rootscript` file is a RootBit program in which calls to other Solana programs are written as ordinary function calls, checked against the program's IDL:

```rootscript
program hello
import memo from "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"
memo.addMemo("Hello, World")
accept
```

`rootscript compile main.rootscript` turns that into the RootBit you would otherwise write by hand:

```root
program hello
callee memo "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"
invoke(memo, [], [u8(72),u8(101),u8(108),u8(108),u8(111),u8(44),u8(32),u8(87),u8(111),u8(114),u8(108),u8(100)])
accept
```

RootScript adds four things to RootBit and changes nothing else:

| RootScript | Becomes |
|---|---|
| `import name from "<program id>"` | `callee name "<program id>"` |
| `name.instruction(args, { accounts })` | `invoke(name, [...], [...])` |
| `// comment` | `# comment` |
| a trailing `;` on any line | nothing |

Every other line is RootBit and is passed through as written, so the whole of RootBit (accounts, inputs, `require`, `if`, `match`, `for`, functions, PDAs, hand-written `invoke`) is available. RootScript does not check those lines; RootBit does when it compiles the output. Existing `.root` code therefore works in a `.rootscript` file unchanged, and the two can be mixed line by line: see [RootBit compatibility](README.md#rootbit-compatibility) in the README.

**The output is line for line.** Line N of the `.root` file comes from line N of the `.rootscript` file, so a line number in a RootBit error points at the right line of your source. The later lines of a call written across several lines become blank.

## Project layout

```text
my-program/
├── idls/
│   └── memo.json        one IDL per program you call
├── main.rootscript
└── main.root            written by `rootscript compile`
```

Drop the JSON IDL of each program you want to call into `idls/`. File names do not matter: IDLs are matched by the program id they declare. The compiler uses the `idls` folder next to the source file, or failing that the nearest one in a directory above it.

- Codama IDLs (`"standard": "codama"`) and Anchor IDLs are understood. Anchor covers the current format (0.30 and later), the legacy format before it, and the Shank variant of the legacy format.
- **Two IDLs for the same program id are an error**, whether or not the program is imported. So is a JSON file that is an IDL but is broken.
- A Codama IDL can bundle other programs next to its own (the published Token and Token-2022 IDLs both carry the Associated Token program). Bundled programs can be imported too, but never count as duplicates: a bundled description is used only when no IDL in the folder is about that program itself.
- JSON files that are not IDLs at all are skipped with a warning. Other files are ignored.
- Many legacy Anchor IDLs do not say which program they describe. Such a file is reported as invalid until you add a top-level `"address": "<program id>"` to it.

## Imports

```rootscript
import memo from "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr"
```

This pins the program at that address (RootBit's `callee`) and binds its IDL to the name `memo`. The string is the program id; there must be an IDL for it in `idls/`. To pin a program you have no IDL for, use RootBit's `callee` directly and build its `invoke` by hand.

- The name must be one RootBit accepts for a declaration. Its keywords are taken, which rules out `token`, `account`, `input` and similar; `spl` is a good name for the Token program.
- A program can be imported once, under one name.
- Like every RootBit declaration, imports go before the first statement.

## Calling a program

```rootscript
import spl from "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"
input amount:u64
account source mut token
account destination mut token
account authority signer
spl.transfer(amount, { source, destination, authority })
accept
```

A call is `name.instruction(data arguments…, { accounts })`.

- **Data arguments** are positional, in the order the IDL lists them. Arguments the IDL fixes itself, such as discriminators, are filled in for you and are not written. Trailing arguments that have a default in the IDL may be left out.
- **Accounts** go in an object as the last argument, by the names the IDL gives them. Each value is the name of an account your program declares. `{ source }` is short for `{ source: source }`.
- Instruction and account names match regardless of case style, so `addMemo` and `add_memo` are the same name.
- A call may span several lines, and may be indented inside `if`, `match` and `for` blocks.

The call above compiles to

```root
invoke(spl, [write(source), write(destination), sign(authority)], [u8(3),u64(amount)])
```

### Accounts

The IDL decides how each account is passed on, and RootScript checks your declaration can support it:

| The IDL says the account is | RootBit | Your declaration needs |
|---|---|---|
| read-only | `read(x)` | |
| writable | `write(x)` | `mut` |
| a signer | `sign(x)` | `signer`, or a `pda` line deriving it |
| a writable signer | `write_sign(x)` | both |
| a signer "either way" | `sign(x)` if it can sign, otherwise `read(x)` | |

Beyond that:

- **Account lists.** Some instructions take a variable number of extra accounts under a name (Memo's `signers`, Token's `multiSigners`). Pass them as an array: `memo.addMemo("gm", { signers: [authority, second] })`.
- **Fixed addresses.** When the IDL fixes an account to the address of a program (typically `systemProgram` or `tokenProgram`) you may leave it out, provided your program declares that program with `import` or `callee`. RootScript passes it for you. An account fixed to any other address, such as an admin key that must sign, still has to be declared and passed; the called program checks its address.
- **Optional accounts** may be left out, or given as `null`, when the program's IDL says a missing account is simply omitted. Programs that expect their own id as a placeholder (the Codama default, and Anchor's convention) need the account passed. To leave it out of such a call, pass the program itself, as described next.
- **The called program as an account.** Some instructions take their own program as one of their accounts. Anchor programs that report events by calling themselves do: it is the `program` account after `event_authority`. Pass it by the name it was imported under, `{ …, program: pump }`, and RootScript writes `read(pump)`. RootBit 3.4.0 refuses to compile such a call ("duplicate CPI account or target"), so the output builds only with a RootBit that accepts it.
- The accounts of one call must be distinct. This is a RootBit rule.

### Data arguments

What you can write depends on the argument's type in the IDL. A *literal* is known at compile time and becomes constant bytes. An *expression* is any RootBit expression (`amount`, `state.total + 1`, `book.amounts[2]`) and is evaluated on chain.

| IDL type | Write |
|---|---|
| `u8`, `u64` | A number (`42`, `0xff`, `1_000_000`) or an expression. |
| `u16`, `u32` | A number or an expression. An expression is split into bytes on chain; a value too large for the type makes the instruction fail rather than wrap. |
| `u128` | A number, or an expression (a `u64` value, zero-extended). |
| `i8` … `i128` | A number, which may be negative. An expression is passed as raw two's-complement bits of the same width. |
| `f32`, `f64`, `shortU16` | A number only. |
| `bool` | `true`, `false`, or an expression that is 0 or 1. |
| public key | An account name (its address is used), a pubkey input or account field, `program_id()`, or a base58 string. |
| string | A string literal. RootBit has no runtime strings; text that arrives in the transaction is passed as [raw data](#raw-data). |
| bytes, `[u8; n]`, `Vec<u8>` | A string literal (its UTF-8 bytes) or an array such as `[1, 2, flag]`. |
| array, vector, tuple | `[a, b, c]`. Lengths and length prefixes are handled for you. |
| struct | `{ field: value, … }`. Fields with a default in the IDL may be left out. |
| option | The value, or `null`. |
| enum without data | The variant name as a string (`"mintTokens"`), a number, or an expression. |
| enum with data | `{ __kind: "variant", field: value }`, or `{ __kind: "variant", fields: [a, b] }` for tuple variants. |

Strings use `"double"` or `'single'` quotes and the escapes `\n \r \t \0 \\ \" \' \xHH \uHHHH \u{H…}`. Numbers are range checked against the type.

Types this compiler cannot encode (maps, and Anchor generics and 256-bit integers) produce an error on the call. Such an argument can be given as raw data.

### Raw data

Where RootScript cannot encode an argument, lay out its bytes yourself and pass them with `raw(...)`. Here the instruction data holds a title the way the client wrote it, as a Borsh string: its four-byte length, then the text, then zeros up to 16 bytes.

```rootscript
import board from "…"
input title:u64[2]
account author signer
board.post(raw(u64(title[0]), u64(title[1])), { author })
accept
```

The call compiles to

```root
invoke(board, [sign(author)], [u8(…),…,u64(title[0]),u64(title[1])])
```

with the discriminator of `post` in front. The items are RootBit data items, the same as in a hand-written `invoke`: `u8(x)` is one byte, `u64(x)` eight little-endian bytes and `pubkey(x)` thirty-two. They go into the instruction data as they are written, in place of the whole argument. RootScript adds nothing to them, so a length prefix is yours to write, and it does not check them against the IDL. The discriminator, the other arguments and the accounts still come from the IDL.

- `raw(...)` works for an argument of any type, and for a part of one, such as a struct field or an array item.
- Each `raw(...)` stands for one argument. When the bytes of several arguments in a row come as one block, which is how two strings from the transaction arrive, give the block to the first and `raw()`, which is no bytes at all, to the others.
- A number written as an item is range checked: `u8(300)` is an error.

## Rules inherited from RootBit

RootScript reports these early, with RootScript-level messages, where it can.

- **A program call ends its path.** After a call only `else`, `end` and the program's final `accept` may follow, even once the block containing the call has closed. To call a program conditionally, put the other work before the call, or in the other branch. The one exception RootBit makes is two classic SPL Token transfers written directly after each other. RootScript warns about a statement that follows a call; RootBit rejects it.
- **Instruction size.** RootBit limits how large one line's expression may be. Data is written one `u8(…)` per byte while that fits (61 bytes with no accounts), and is otherwise packed eight bytes to a `u64(…)`, which allows up to 488 bytes of constant data. Accounts and on-chain expressions use part of the same budget. A call that cannot fit is an error.
- **Only declared accounts can be passed**, since RootBit needs every account of a cross-program call to be one of the program's own.
- **The called program among its own accounts.** RootBit 3.4.0 refuses this. RootScript does not: some programs need it, and whether your RootBit accepts it is for RootBit to say. See [Accounts](#accounts).

## Command line

```sh
rootscript compile main.rootscript                  # writes main.root next to the source
rootscript compile main.rootscript --out ../out.root
rootscript compile main.rootscript --out -          # writes to stdout
rootscript compile main.rootscript --idls ../shared-idls
```

The exit status is 0 on success and 1 if there were errors, in which case nothing is written. Warnings do not stop the build. Feed the output to RootBit as usual, for example `rootbit build main.root`.

Install the tool with `cargo install --path crates/rootscript-cli`.

## Editor support

`rootscript-language-server` provides diagnostics, completion of instructions and accounts from your IDLs, hover (including the RootBit a call compiles to), signature help, go to definition and semantic highlighting. Install it with `cargo install --path crates/rootscript-language-server`.

The Zed extension in [`extensions/zed-rootscript-lsp`](extensions/zed-rootscript-lsp/README.md) starts that server and adds syntax colours, the outline, bracket matching and indentation from a tree-sitter grammar.
