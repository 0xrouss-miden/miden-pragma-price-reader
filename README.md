# Read BTC/USD from Pragma with Miden FPI

A Miden network note calls Pragma's `get_median` through Foreign Procedure Invocation (FPI).
The call reads another account's data. The note then writes the median to the reader's own storage.

## Run locally

Install [rustup](https://rustup.rs/) and run this command from the repository root.
Rustup selects the pinned toolchains. Cargo builds the contract, then the test compiles the note.

```sh
cargo test --locked --test price_reader network_note_persists_only_the_median -- --nocapture
```

The [test](integration/tests/price_reader.rs) runs the compiled contract and note on a local
Miden chain. The note uses FPI to call a mock oracle account that returns a fixed quote.
You need no wallet or testnet funds.

```text
price slot  [0, 0, 0, 0] -> [6500012345678, 0, 0, 0]
BTC/USD     65000.12345678
```

Change `median` in the test to another positive value and run it again. The first element
of the stored word changes. Divide it by 100,000,000 to get the price in USD.

## Follow the price

1. **Authorize the note.** The [Rust setup](integration/src/lib.rs) compiles the oracle ID,
   the `get_median` procedure root and the BTC/USD key into the script. The procedure root
   identifies the code to run on Pragma. The reader uses the note's script root to
   authorize it. Changing the oracle ID, procedure root or pair key changes the script root.
2. **Read from Pragma.** The [MASM note](masm/notes/pragma_price_note.masm) calls
   `exec.tx::execute_foreign_procedure`. [Pragma](https://github.com/astraly-labs/pragma-miden/blob/a64f6339a58b9d10bb334e70c4f834e623ec3b51/docs/oracle-v1-consumer.md)
   filters stale quotes and returns the publisher count, median, decimals and timestamp.
   The note requires at least one fresh publisher, a nonzero median and eight decimal places.
3. **Write to the reader.** The note drops the decimals and timestamp, then `call.set_price`
   invokes the [local Rust component](contracts/price-reader/src/lib.rs). Its `StorageValue<Word>`
   holds only the latest `[median, 0, 0, 0]`. After the block commits, the test reads the
   `price_reader::price_reader::price` slot and checks all four elements.

Run `cargo test --workspace --locked` to check the rejection cases too.

## Run on testnet

```sh
cargo run --locked --bin pragma_network_note
```

The [runner](integration/src/bin/pragma_network_note.rs) creates a public reader and a sender
wallet. Each receives 1 testnet USDCx from the faucet. The local database and signing keys
stay in `pragma-fpi-data/v0.19/`.

The sender publishes the note. When the network executes it on the reader, Pragma queries
its publishers through nested FPI. The runner waits for consumption, syncs the reader and
prints the stored word and BTC/USD price. The stored price is a snapshot at the transaction's
reference block. Run the example again for a new quote.
