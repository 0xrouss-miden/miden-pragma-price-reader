# Miden Price Reader with Pragma FPI

This example deploys a public Price Reader account on Miden testnet, publishes a network note that
reads the BTC/USD median from Pragma through Foreign Procedure Invocation (FPI), and stores the
returned value in the Price Reader's state.

The project has three small parts:

- a Rust Price Reader account component with one `StorageValue<Word>`;
- a MASM network-note script that calls Pragma and then updates the Price Reader;
- a Rust runner that builds, deploys, publishes, waits for execution, and verifies the stored price.

## Flow

```text
Local program
  |
  +-- Compile the Rust Price Reader
  |
  +-- Insert Pragma ID + get_median + BTC/USD into the note
  |
  +-- Compile the note
  |
  +-- Build the Price Reader with price = 0
  |
  +-- Allow the note script
  |
  +-- Deploy the Price Reader
          |
          v
Create sender account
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
          +-- Check is_tracked == 1
          |
          +-- call.set_price
                     |
                     v
        Price Reader storage
        price: 0 --> median_price
```

The accounts and note change as follows:

| Object               | State before                | State after                           |
| -------------------- | --------------------------- | ------------------------------------- |
| Sender account       | Nonce `n`, no output note   | Nonce `n + 1`, network note published |
| Network note         | Does not exist              | Committed, then consumed/nullified    |
| Price-reader account | `price = 0`, nonce `r`      | `price = median_price`, nonce `r + 1` |
| Pragma Oracle        | Publisher registry and code | Unchanged; read through FPI           |
| Pragma Publishers    | BTC/USD entries             | Unchanged; read through nested FPI    |

Foreign public-account state is loaded during FPI execution. The sender only publishes the targeted
note; it does not supply the Oracle or Publisher state.

## How it works

### 1. Compile the note

First, `cargo miden build` compiles `contracts/price-reader` from Rust/Wasm into a Miden `.masp`
package. The component declares one typed `StorageValue<Word>` and exposes only `set_price`. Its
generated WIT export is linked into the MASM note.

The integration then renders `masm/notes/pragma_price_note.masm` with:

- the Pragma Oracle account ID;
- the deployed MAST root of `get_median`;
- the BTC/USD pair (`1:0`);
- an amount of zero.

The complete note is compiled first because its exact `NoteScriptRoot` must be known before the
network account is created.

### 2. Build and deploy the network account

The target account combines:

- the compiled Rust `price-reader` component, whose generated metadata defines and initializes the
  `price_reader::price_reader::price` storage slot;
- `AuthNetworkAccount`, configured with the exact note root in its allowed-note set;
- public account visibility, so the NTB can load its state.

### 3. Publish the network note

The note is public and includes:

- `NoteTag::with_account_target(price_reader_id)`;
- `NetworkAccountTarget(price_reader_id, NoteExecutionHint::Always)`.

Network-note creation does not attach a `ForeignAccount` list. The public Oracle and Publishers are
resolved during FPI execution. The sender publishes the note but does not construct the later
consuming network transaction.

### 4. Execute the note and query Pragma

When the NTB consumes the note, `execute_foreign_procedure` loads Pragma's public Oracle. The Oracle
reads its Publisher registry and performs nested FPI into every active Publisher required to
calculate the median.

### 5. Verify two independent results

The runner waits for:

1. the network note to reach `NullifierCommitted`;
2. the price-reader storage to change from zero to a non-zero median.

These are polled separately because the NTB status can become visible before the local client has
synchronized the updated account state.

## Pragma `get_median` FPI call

The relevant Miden terminology is:

- **FPI**: the mechanism used to invoke a procedure belonging to another account;
- **procedure interface**: the logical inputs and outputs of `get_median`;
- **FPI calling convention**: the account ID, procedure root and input-frame arrangement;
- **stack contract**: the exact order of felts before and after execution;
- **WIT interface**: the typed interface generated for the Rust price-reader component. The note
  imports its generated `set-price` export; the Pragma Oracle call itself still uses the direct FPI
  calling convention below.

Immediately before `execute_foreign_procedure`, the stack contract is:

```text
[account_id_suffix, account_id_prefix, procedure_root(4), foreign_inputs(16), ...]
```

The MASM note constructs it with:

```masm
padw padw padw
push.0.{amount}.{pair_suffix}.{pair_prefix}
push.{get_median_root}
push.{oracle_prefix}.{oracle_suffix}
exec.tx::execute_foreign_procedure
```

The logical procedure inputs are:

| Position | Meaning            | BTC/USD value |
| -------- | ------------------ | ------------- |
| 0        | Pair/faucet prefix | `1`           |
| 1        | Pair/faucet suffix | `0`           |
| 2        | Amount             | `0`           |
| 3        | Reserved zero      | `0`           |

The returned stack begins with:

```text
[is_tracked, median_price, amount, 0, ...]
```

The note asserts `is_tracked == 1` and passes `[median_price, 0, 0, 0]` to the Rust component's
`set_price(Word)` procedure, which writes that word through `StorageValue<Word>`. The generated
MASM-facing export is named `set-price` because WIT uses kebab-case procedure names.

## Testnet configuration

These values identify one deployed version of Pragma; they are not permanent parts of the
procedure interface:

| Value                  | Default                                                              |
| ---------------------- | -------------------------------------------------------------------- |
| Oracle ID              | `0x7ad4aa02b1816c117e32853e210c28`                                   |
| `get_median` MAST root | `0xaa3a12d4e9de2dad37c50dba93809b9c17226d512e642d3d620c77088a85da71` |
| Pair                   | BTC/USD (`1:0`)                                                      |

If Pragma changes or redeploys its Oracle code, verify both the account ID and the procedure root.

## Run

```bash
cargo run -p integration --bin pragma_network_note
```

A successful run ends with:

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
| `integration/src/pragma_fpi.rs`              | Builds/loads the Rust package, compiles MASM and constructs the account, allowlist and note attachment. |
| `integration/src/bin/pragma_network_note.rs` | Deploys, submits, polls NTB status and verifies storage.                                                |

The MASM note and Rust component are purpose-built for this example.

## References

- [Miden Oracle reader, pinned commit](https://github.com/0xMiden/miden-tutorials/blob/7c7ea4f00526ab4af71c395cb7ac61cf7eb3dd0f/masm/accounts/oracle_reader.masm): explicit FPI calling convention, Oracle ID/root and BTC/USD input.
- [Miden network-FPI test, rust-sdk v0.15.5](https://github.com/0xMiden/rust-sdk/blob/v0.15.5/bin/integration-tests/src/tests/network_fpi.rs): network account, allowed note root and public targeted note pattern.
- [Miden network-transaction helpers, rust-sdk v0.15.5](https://github.com/0xMiden/rust-sdk/blob/v0.15.5/bin/integration-tests/src/tests/network_transaction.rs): note construction and `NetworkAccountTarget` attachment.
- [Pragma Miden at pinned commit](https://github.com/astraly-labs/pragma-miden/tree/acd2a4e99720e95b5ed30994fc4f725539526b3a): deployed Oracle and nested Publisher behavior.
- [Pragma Oracle MASM](https://github.com/astraly-labs/pragma-miden/blob/acd2a4e99720e95b5ed30994fc4f725539526b3a/crates/accounts/src/oracle/oracle.masm): `get_median` procedure interface and Publisher iteration.
- [Miden NTB data store, node v0.15.0](https://github.com/0xMiden/node/blob/v0.15.0/bin/ntx-builder/src/actor/execute.rs): lazy public foreign-account and witness loading.

The runner uses `miden-client` and `miden-client-sqlite-store` `0.15.5`. The Price Reader uses the
published Miden Rust SDK `0.13.1`, which is the compiler SDK line compatible with this Miden 0.15
example. The two crates follow separate version lines, and no compiler Git commit is required.
