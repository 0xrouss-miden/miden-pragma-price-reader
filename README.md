# Miden Price Reader with Pragma FPI

This example uses Miden client 0.19.2 to deploy a public Price Reader on testnet. A network note
reads the BTC/USD median from Pragma oracle v1 through Foreign Procedure Invocation (FPI) and
stores it in the reader's state.

The project has three parts.

- a Rust Price Reader account component with one `StorageValue<Word>`
- a MASM network-note script that calls Pragma and then updates the Price Reader
- a Rust runner that deploys the reader, publishes the note and verifies the stored price.

## Flow

```text
Local program
  |
  +-- Load the compiled Rust Price Reader
  |
  +-- Insert the Pragma account ID, get_median root and BTC/USD key into the note
  |
  +-- Compile the note
  |
  +-- Build the Price Reader with price = 0
  |
  +-- Allow the note script
  |
  +-- Fund and deploy the Price Reader
          |
          v
Create and fund the sender account
          |
          v
Publish the note targeting the Price Reader
          |
          v
The note executes on the Price Reader
          |
          +-- FPI --> Pragma Oracle
          |              |
          |              +-- Query Publishers
          |
          +-- Receive median_price
          |
          +-- Check for a fresh, non-zero BTC/USD price
          |
          +-- call.set_price
                     |
                     v
        Price Reader storage
        price: 0 --> median_price
```

The network transaction builder loads the public Pragma oracle and publisher state during FPI
execution.

## How it works

### 1. Compile the note

Cargo runs `integration/build.rs` to compile `contracts/price-reader` into a Miden `.masp` package.
The runner embeds that package and links its WIT export `set-price` into the MASM note as
`set_price`. The component stores the price in one `StorageValue<Word>`.

The integration renders `masm/notes/pragma_price_note.masm` with the Pragma oracle account ID,
the deployed `get_median` MAST root, and the Poseidon2 hash of `BTC/USD`.

The complete note is compiled first because its `NoteScriptRoot` must be known before the
network account is created.

### 2. Build and deploy the network account

The target account combines these components.

- The compiled Rust component defines the `price_reader::price_reader::price` slot.
- `AuthNetworkAccount` allows the price note and the standard funding note script. Its fee policy
  charges zero per-note surcharges and pays transaction fees from the account's vault.

The runner requests a public P2ID note from the testnet faucet. It checks that the note contains
the requested amount of the chain's fee asset before consuming it to deploy and fund the account.

### 3. Publish the network note

The public note carries both of these routing values.

- `NoteTag::with_account_target(price_reader_id)`
- `NetworkAccountTarget(price_reader_id, NoteExecutionHint::Always)`.

The sender consumes its own faucet note in the transaction that publishes the price note.

### 4. Execute the note and query Pragma

When the NTB consumes the note, `execute_foreign_procedure` loads Pragma's public Oracle. The Oracle
reads its Publisher registry and performs nested FPI into every active Publisher required to
calculate the median.

### 5. Verify two independent results

The runner waits for both outcomes.

1. The network note reaches `NullifierCommitted`.
2. The price-reader storage contains a non-zero median.

These are polled separately because the NTB status can become visible before the local client has
synchronized the updated account state.

## Pragma `get_median` FPI call

Immediately before `execute_foreign_procedure`, the top of the stack contains the account ID,
procedure root, and 16-felt input frame.

```text
[account_id_suffix, account_id_prefix, procedure_root(4), pair_key(4), pad(12), ...]
```

```masm
padw padw padw push.{pair_key}
push.{get_median_root}
push.{oracle_prefix}.{oracle_suffix}
exec.tx::execute_foreign_procedure
```

The returned stack gives the number of publishers whose prices met the oracle's freshness window,
the median, its decimal scale, and the newest update timestamp.

```text
[num_publishers, median_price, decimals, last_updated, ...]
```

The note requires at least one fresh publisher, a non-zero median, and eight decimal places.
It calls the Rust component's `set_price` export to write `[median_price, 0, 0, 0]` through
`StorageValue<Word>`.

## Testnet configuration

`integration/src/config.rs` pins the Pragma v1 account `0xf86fe46c20e578513374651ecd6d0f`, the
deployed `get_median` root and the published BTC/USD key. The runner checks the procedure root
against the live account before requesting faucet funds.

## Build and test

Use rustup and run the commands below from the repository root. The host and the Rust contract
have separate `rust-toolchain.toml` files and lockfiles. Rustup installs the pinned toolchains on
first use. Cargo builds `cargo-miden` automatically.

| Target | Rust toolchain | Miden crates |
| --- | --- | --- |
| Host | `nightly-2026-10-09` | `miden-client` and `miden-client-sqlite-store` 0.19.2, protocol 0.19.0 |
| Contract | `nightly-2026-09-01` with `rust-src` and `wasm32-wasip2` | `miden` 0.15.0, `cargo-miden` 0.11.0 |

Run the contract tests from the workspace root. The contract uses Miden VM intrinsics, so the
integration tests execute the compiled `.masp` on a 0.19 mock chain with fees enabled. They deploy
the reader with a funding note, call a simulated Pragma account through FPI and check the stored
word after the block commits. They also check that the note rejects missing publishers, a zero
price and an unexpected decimal scale.

```bash
cargo test --workspace --locked
```

The optional read-only test syncs past the testnet validator quorum change, reopens a temporary
SQLite store, syncs again and checks the deployed Pragma procedure. It uses no wallet or funds.

```bash
cargo test --locked -p integration --bin pragma_network_note -- --ignored --nocapture
```

## Run on testnet

```bash
cargo run --locked -p integration --bin pragma_network_note
```

The runner requests 1 testnet USDCx for each new account and stores its database and keys under
`pragma-fpi-data/v0.19/`, leaving older stores and keys untouched. It uses Miden's testnet prover
for deployment and publication. On success it reports the raw BTC/USD price with eight decimal
places implied.

```text
NTB status=NullifierCommitted attempts=0 block=None error=-
Success: NTB executed nested FPI; raw BTC/USD price = <non-zero value>
```

## Repository map

| Path                                         | Purpose                                                                                                 |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `contracts/price-reader/src/lib.rs`          | Rust account component with one `StorageValue<Word>` and a typed setter.                                |
| `contracts/price-reader/Cargo.toml`          | Configures the Rust component and its Miden compiler dependency.                                        |
| `contracts/price-reader/miden-project.toml`  | Declares the account-component namespace and supported account type.                                    |
| `masm/notes/pragma_price_note.masm`          | Constructs the explicit FPI call and persists its result.                                               |
| `integration/src/config.rs`                  | Deployment-specific Oracle ID/root and pair parameters.                                                 |
| `integration/build.rs`                       | Builds the Rust account package with the contract toolchain.                                            |
| `integration/src/pragma_fpi.rs`              | Loads the package, compiles MASM and constructs the account, allowlist and note attachment.              |
| `integration/tests/price_reader.rs`          | Tests the compiled contract and network note on a local mock chain.                                     |
| `integration/src/bin/pragma_network_note.rs` | Funds the accounts, deploys the reader, publishes the note and verifies storage.                         |

The MASM note and Rust component are purpose-built for this example.

## References

- [Pragma oracle v1 deployment](https://github.com/astraly-labs/pragma-miden/blob/a64f6339a58b9d10bb334e70c4f834e623ec3b51/README.md)
- [Pragma oracle v1 return values and pair keys](https://github.com/astraly-labs/pragma-miden/blob/a64f6339a58b9d10bb334e70c4f834e623ec3b51/docs/oracle-v1-consumer.md)
- [Miden network FPI example in Rust SDK 0.19.2](https://github.com/0xMiden/rust-sdk/blob/v0.19.2/bin/integration-tests/src/tests/network_fpi.rs)
- [Miden testnet faucet API](https://github.com/0xMiden/faucet/blob/main/docs/src/rest-api.md)
- [Miden 0.19 host and contract compiler compatibility](https://docs.miden.xyz/builder/migration/rust-sdk-compiler)
