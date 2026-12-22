# Examples

Each folder is a complete RootScript project: a source file, the `idls/` folder it reads, and the RootBit it compiles to (`main.root`, checked in so you can see the result without building).

| Example | Shows |
|---|---|
| [`memo`](memo) | The smallest program: import the Memo program and call `addMemo` with a string. |
| [`token-transfer`](token-transfer) | Accounts and runtime data: an SPL Token `transfer` whose amount comes from the instruction input. |

Build one with

```sh
cargo run -p rootscript-cli -- compile examples/memo/main.rootscript
```

or, with the tool installed (`cargo install --path crates/rootscript-cli`),

```sh
cd examples/memo
rootscript compile main.rootscript
```

The IDLs are the ones published by the programs' maintainers: [`memo`](https://github.com/solana-program/memo) (the revision that declares the `MemoSq4gq…` address; the current upstream file targets the newer `Memo4c2p…` deployment, which takes the same instruction) and [`token`](https://github.com/solana-program/token).

The test suite recompiles both examples and fails if a checked-in `main.root` is out of date.
