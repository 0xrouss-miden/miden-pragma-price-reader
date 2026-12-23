use std::{path::PathBuf, sync::Arc, time::Instant};

use anyhow::{bail, ensure, Context, Result};
use integration::config::{PragmaCallConfig, TESTNET_GET_MEDIAN_ROOT, TESTNET_PRAGMA_ORACLE_ID};
use integration::pragma_fpi::{
    build_network_note, build_network_price_reader, compile_note, load_price_reader_package,
    price_slot_name, render_pragma_note,
};
use miden_client::{
    account::{component::BasicWallet, AccountBuilder, AccountId, AccountType},
    asset::AssetId,
    auth::{AuthSecretKey, AuthSingleSig},
    builder::ClientBuilder,
    grpc_support::TESTNET_PROVER_ENDPOINT,
    keystore::{FilesystemKeyStore, Keystore},
    note::{Note, NoteId},
    rpc::{
        domain::account::GetAccountRequest, Endpoint, GrpcClient, NetworkNoteStatus, NodeRpcClient,
    },
    store::TransactionFilter,
    transaction::{TransactionId, TransactionRequestBuilder, TransactionStatus},
    Client, RemoteTransactionProver,
};
use miden_client_sqlite_store::ClientBuilderSqliteExt;
use miden_pow_rate_limiter::Challenge;
use rand::Rng;
use serde::Deserialize;
use tokio::time::{sleep, Duration};

/// Forty attempts at three seconds each give each asynchronous network step about two minutes.
const POLL_ATTEMPTS: usize = 40;
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const FAUCET_URL: &str = "https://faucet-api.testnet.miden.io";
const FAUCET_AMOUNT_BASE_UNITS: u64 = 1_000_000;

/// Deploys a Price Reader, publishes its note, and verifies the price.
#[tokio::main]
async fn main() -> Result<()> {
    let endpoint = Endpoint::testnet();
    let pragma_call = PragmaCallConfig::new(TESTNET_PRAGMA_ORACLE_ID, TESTNET_GET_MEDIAN_ROOT)?;
    let data_dir = PathBuf::from("./pragma-fpi-data/v0.19");
    tokio::fs::create_dir_all(&data_dir).await?;

    // The RPC client talks to the node; the SQLite store and keystore hold this client's local
    // view of chain state and signing keys.
    let rpc = Arc::new(GrpcClient::new(&endpoint, 10_000));
    let keystore = Arc::new(FilesystemKeyStore::new(data_dir.join("keystore"))?);
    let mut client = ClientBuilder::new()
        .rpc(rpc.clone())
        .prover(Arc::new(RemoteTransactionProver::new(
            TESTNET_PROVER_ENDPOINT,
        )))
        .sqlite_store(data_dir.join("store.sqlite3"))
        .authenticator(keystore.clone())
        .build()
        .await?;

    let summary = client.sync_chain().await?;
    println!("Connected to {endpoint} at block {}", summary.block_num);
    verify_oracle(rpc.as_ref(), &pragma_call).await?;
    let header = client.get_latest_block_header().await?;
    let fee_asset = client
        .get_protocol_config(header.protocol_config_commitment())
        .await?
        .fee_asset_id();

    // Load the compiled account component first, then render and compile the exact script that the
    // account will authorize. Changing a rendered value would produce a different script root.
    let price_reader_package = load_price_reader_package()?;
    let note_code = render_pragma_note(&pragma_call);
    let note_script = compile_note(client.source_manager(), &note_code, &price_reader_package)?;
    println!("Pragma FPI note root: {}", note_script.root());

    let network_account = build_network_price_reader(
        client.rng(),
        &note_script,
        price_reader_package,
        fee_asset.faucet_id(),
    )?;
    let network_account_id = network_account.id();

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    client.add_account(&network_account, false).await?;
    // Consuming the faucet note deploys the reader and leaves a balance to pay for execution.
    let reader_funding = fund_account(&mut client, &http, network_account_id, fee_asset).await?;

    let deploy_tx = client
        .submit_new_transaction(
            network_account_id,
            TransactionRequestBuilder::new()
                .input_notes([(reader_funding, None)])
                .build()?,
        )
        .await
        .context("failed to submit network-account deployment")?;
    wait_for_tx(&mut client, deploy_tx).await?;
    println!(
        "Network price reader deployed: {}",
        network_account_id.to_hex()
    );

    // The auxiliary wallet publishes the note addressed to the Price Reader. It neither owns the
    // Price Reader nor performs the Pragma call itself.
    let sender = create_sender(&mut client, &keystore).await?;
    let sender_funding = fund_account(&mut client, &http, sender, fee_asset).await?;
    let note = build_network_note(client.rng(), sender, network_account_id, note_script)?;
    let note_id = note.id();
    let publish_tx = client
        .submit_new_transaction(
            sender,
            TransactionRequestBuilder::new()
                .input_notes([(sender_funding, None)])
                .own_output_notes([note])
                .build()?,
        )
        .await
        .context("failed to publish the network note")?;

    // Committing this transaction publishes the note; it does not mean the note has run yet.
    wait_for_tx(&mut client, publish_tx).await?;
    println!("Network note committed: {}", note_id.to_hex());

    // Wait for the note execution, then independently confirm that its result reached account
    // storage in the local synchronized view.
    wait_for_network_note(&mut client, rpc.as_ref(), note_id).await?;
    let price = wait_for_persisted_price(&mut client, network_account_id).await?;

    println!("Success: NTB executed nested FPI; raw BTC/USD price = {price}");
    Ok(())
}

/// Fail before requesting funds if this deployment no longer exposes the expected procedure.
async fn verify_oracle(rpc: &GrpcClient, call: &PragmaCallConfig) -> Result<()> {
    let (_, oracle) = rpc
        .get_account(GetAccountRequest::new(call.oracle_id))
        .await
        .context("failed to fetch the Pragma oracle")?;
    let oracle = oracle
        .into_details()
        .context("Pragma oracle has no public account details")?;
    ensure!(
        oracle.code.has_procedure(call.get_median_root),
        "Pragma oracle {} does not expose get_median at {}",
        call.oracle_id.to_hex(),
        call.get_median_root
    );
    Ok(())
}

/// Synchronizes until the Price Reader's public storage contains a non-zero raw median price.
///
/// The first felt of its `StorageValue<Word>` is the raw value returned by Pragma. Zero is only the
/// initial sentinel in this example; this function does not apply decimal formatting.
async fn wait_for_persisted_price(
    client: &mut Client<FilesystemKeyStore>,
    account_id: AccountId,
) -> Result<u64> {
    for _ in 0..POLL_ATTEMPTS {
        // Sync first so the local account snapshot can observe the network's latest state.
        client.sync_chain().await?;
        let account = client
            .get_account(account_id)
            .await?
            .context("network account disappeared from the local store")?;

        // The note stored `[median_price, 0, 0, 0]`, so only the first felt is the price.
        let price = account.storage().get_item(&price_slot_name()?)?[0].as_canonical_u64();
        if price != 0 {
            return Ok(price);
        }
        sleep(POLL_INTERVAL).await;
    }
    bail!("NTB committed the note, but the updated account state did not sync before timeout")
}

/// Creates a simple public wallet whose only role is to publish the output note.
async fn create_sender(
    client: &mut Client<FilesystemKeyStore>,
    keystore: &FilesystemKeyStore,
) -> Result<AccountId> {
    // The seed defines the new account, while the Falcon key authorizes its transactions.
    let mut seed = [0_u8; 32];
    client.rng().fill_bytes(&mut seed);
    let key = AuthSecretKey::new_falcon512_poseidon2_with_rng(client.rng());

    // A BasicWallet is sufficient because the sender only needs to create an output note.
    let account = AccountBuilder::new(seed)
        .account_type(AccountType::Public)
        .with_component(AuthSingleSig::from_public_key(key.public_key()))
        .with_component(BasicWallet)
        .build()?;

    // Register both the account and its secret key locally so the client can transact as it.
    client.add_account(&account, false).await?;
    keystore.add_key(&key, account.id()).await?;
    Ok(account.id())
}

/// Requests a public P2ID note carrying testnet USDCx, then waits for its inclusion proof.
async fn fund_account(
    client: &mut Client<FilesystemKeyStore>,
    http: &reqwest::Client,
    account_id: AccountId,
    fee_asset: AssetId,
) -> Result<Note> {
    #[derive(Deserialize)]
    struct PowResponse {
        challenge: String,
    }

    #[derive(Deserialize)]
    struct FundsResponse {
        note_id: String,
    }

    let account_id = account_id.to_hex();
    let amount = FAUCET_AMOUNT_BASE_UNITS.to_string();
    println!("Requesting testnet USDCx for {account_id}");
    let response: PowResponse = http
        .get(format!("{FAUCET_URL}/pow"))
        .query(&[("account_id", &account_id), ("amount", &amount)])
        .send()
        .await?
        .error_for_status()
        .context("faucet rejected the challenge request")?
        .json()
        .await?;
    let challenge = hex::decode(&response.challenge).context("invalid faucet challenge hex")?;
    let challenge =
        Challenge::try_from(challenge.as_slice()).context("invalid faucet challenge")?;
    let nonce = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(45);
        for nonce in 0.. {
            if challenge.validate_pow(nonce) {
                return Ok(nonce);
            }
            if nonce.is_multiple_of(100_000) && Instant::now() >= deadline {
                break;
            }
        }
        bail!("timed out solving the faucet challenge")
    })
    .await??;
    let funds: FundsResponse = http
        .get(format!("{FAUCET_URL}/get_tokens"))
        .query(&[
            ("account_id", &account_id),
            ("asset_amount", &amount),
            ("challenge", &response.challenge),
            ("nonce", &nonce.to_string()),
        ])
        .send()
        .await?
        .error_for_status()
        .context("faucet rejected the token request")?
        .json()
        .await?;
    let note_id = NoteId::try_from_hex(&funds.note_id).context("invalid faucet note ID")?;
    for _ in 0..POLL_ATTEMPTS {
        client.sync_chain().await?;
        if let Some(record) = client
            .get_input_note(note_id)
            .await?
            .filter(|note| note.is_committed())
        {
            ensure!(
                record.assets().iter_fungible().any(|asset| {
                    asset.id() == fee_asset && asset.amount().as_u64() >= FAUCET_AMOUNT_BASE_UNITS
                }),
                "faucet note {note_id} does not cover the requested amount of the chain's fee asset"
            );
            return record.try_into().context("failed to load the faucet note");
        }
        sleep(POLL_INTERVAL).await;
    }
    bail!("faucet note {note_id} was not committed before timeout")
}

/// Polls the synchronized local transaction store until a deployment or publication is committed.
///
/// This confirms the transaction that created an output note, but not the later execution of that
/// note; `wait_for_network_note` handles that separate lifecycle.
async fn wait_for_tx(client: &mut Client<FilesystemKeyStore>, tx_id: TransactionId) -> Result<()> {
    for _ in 0..POLL_ATTEMPTS {
        // Refresh the local store before checking whether the node committed the transaction.
        client.sync_chain().await?;
        let transactions = client
            .get_transactions(TransactionFilter::Ids(vec![tx_id]))
            .await?;
        match transactions.first().map(|tx| &tx.status) {
            Some(TransactionStatus::Committed { .. }) => return Ok(()),
            Some(TransactionStatus::Discarded(reason)) => {
                bail!("transaction {tx_id} was discarded: {reason}")
            }
            Some(TransactionStatus::Pending) | None => {}
        }
        sleep(POLL_INTERVAL).await;
    }
    bail!(
        "transaction {} was not committed before timeout",
        tx_id.to_hex()
    )
}

/// Polls the network-note service until the note is consumed or permanently discarded.
async fn wait_for_network_note(
    client: &mut Client<FilesystemKeyStore>,
    rpc: &GrpcClient,
    note_id: NoteId,
) -> Result<()> {
    for _ in 0..POLL_ATTEMPTS {
        client.sync_chain().await?;
        match rpc.get_network_note_status(note_id).await {
            Ok(info) => {
                println!(
                    "NTB status={} attempts={} block={:?} error={}",
                    info.status,
                    info.attempt_count,
                    info.last_attempt_block_num,
                    info.last_error.as_deref().unwrap_or("-")
                );
                match info.status {
                    // A committed nullifier proves that this note has been consumed successfully.
                    NetworkNoteStatus::NullifierCommitted => return Ok(()),
                    // Discarded is terminal, so surface the execution error instead of polling.
                    NetworkNoteStatus::Discarded => {
                        bail!(
                            "NTB discarded the Pragma FPI note: {}",
                            info.last_error
                                .as_deref()
                                .unwrap_or("no error was returned")
                        );
                    }
                    // Pending and inflight are normal intermediate states.
                    NetworkNoteStatus::Pending | NetworkNoteStatus::NullifierInflight => {}
                }
            }
            // The note may not be indexed immediately after publication, so retry transient lookup
            // failures until the shared polling deadline.
            Err(error) => println!("NTB status not available yet: {error}"),
        }
        sleep(POLL_INTERVAL).await;
    }
    bail!(
        "network note {} was not consumed before timeout",
        note_id.to_hex()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires the public Miden testnet RPC"]
    async fn testnet_sync_reopens_sqlite_and_checks_pragma() -> Result<()> {
        const FIRST_QUORUM_CHANGE: u32 = 1_841_999;

        let directory = tempfile::tempdir()?;
        let store = directory.path().join("store.sqlite3");
        let call = PragmaCallConfig::new(TESTNET_PRAGMA_ORACLE_ID, TESTNET_GET_MEDIAN_ROOT)?;
        let mut height = 0;
        for _ in 0..2 {
            let rpc = Arc::new(GrpcClient::new(&Endpoint::testnet(), 30_000));
            let mut client = ClientBuilder::<FilesystemKeyStore>::new()
                .rpc(rpc.clone())
                .sqlite_store(store.clone())
                .build()
                .await?;
            assert_eq!(client.get_sync_height().await?.as_u32(), height);
            client.sync_chain().await?;
            let synced = client.get_sync_height().await?.as_u32();
            println!("Synced to testnet block {synced}");
            assert!(synced > FIRST_QUORUM_CHANGE);
            assert!(synced >= height);
            height = synced;
            verify_oracle(rpc.as_ref(), &call).await?;
        }
        Ok(())
    }
}
