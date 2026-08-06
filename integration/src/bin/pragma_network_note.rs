use std::{path::PathBuf, sync::Arc};

use anyhow::{bail, Context, Result};
use integration::config::{PragmaCallConfig, TESTNET_GET_MEDIAN_ROOT, TESTNET_PRAGMA_ORACLE_ID};
use integration::pragma_fpi::{
    build_network_note, build_network_price_reader, build_price_reader_package, compile_note,
    price_slot_name, render_pragma_note,
};
use miden_client::{
    account::{component::BasicWallet, AccountBuilder, AccountId, AccountType},
    auth::{AuthSchemeId, AuthSecretKey, AuthSingleSig},
    builder::ClientBuilder,
    keystore::{FilesystemKeyStore, Keystore},
    note::NoteId,
    rpc::{Endpoint, GrpcClient, NetworkNoteStatus, NodeRpcClient},
    store::TransactionFilter,
    transaction::{TransactionId, TransactionRequestBuilder, TransactionStatus},
    Client,
};
use miden_client_sqlite_store::ClientBuilderSqliteExt;
use rand::RngCore;
use tokio::time::{sleep, Duration};

/// Forty attempts at three seconds each give each asynchronous network step about two minutes.
const POLL_ATTEMPTS: usize = 40;
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Runs the complete reproduction: deploy a Price Reader, publish its note, and verify the price.
#[tokio::main]
async fn main() -> Result<()> {
    // Use the fixed testnet Pragma deployment and keep the client database between executions.
    let endpoint = Endpoint::testnet();
    let pragma_call = PragmaCallConfig::new(TESTNET_PRAGMA_ORACLE_ID, TESTNET_GET_MEDIAN_ROOT)?;
    let data_dir = PathBuf::from("./pragma-fpi-data");
    tokio::fs::create_dir_all(&data_dir).await?;

    // The RPC client talks to the node; the SQLite store and keystore hold this client's local
    // view of chain state and signing keys.
    let rpc = Arc::new(GrpcClient::new(&endpoint, 10_000));
    let keystore = Arc::new(FilesystemKeyStore::new(data_dir.join("keystore"))?);
    let mut client = ClientBuilder::new()
        .rpc(rpc.clone())
        .sqlite_store(data_dir.join("store.sqlite3"))
        .authenticator(keystore.clone())
        .in_debug_mode(true.into())
        .build()
        .await?;

    let summary = client.sync_state().await?;
    println!("Connected to {endpoint} at block {}", summary.block_num);
    println!("Pragma oracle: {}", pragma_call.oracle_id.to_hex());

    // Compile the account component first, then render and compile the exact script that the
    // account will authorize. Changing a rendered value would produce a different script root.
    let price_reader_package = build_price_reader_package()?;
    let note_code = render_pragma_note(&pragma_call);
    let note_script = compile_note(client.source_manager(), &note_code, &price_reader_package)?;
    println!("Pragma FPI note root: {}", note_script.root());

    let network_account =
        build_network_price_reader(client.rng(), &note_script, &price_reader_package)?;
    let network_account_id = network_account.id();

    // This only imports the new account into the local client. The transaction below is what
    // deploys it to the network with the note-script authorization already in its state.
    client.add_account(&network_account, false).await?;

    let deploy_tx = client
        .submit_new_transaction(
            network_account_id,
            TransactionRequestBuilder::new().build()?,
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
    let note = build_network_note(client.rng(), sender, network_account_id, note_script)?;
    let note_id = note.id();
    let publish_tx = client
        .submit_new_transaction(
            sender,
            TransactionRequestBuilder::new()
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
        client.sync_state().await?;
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
        .with_auth_component(AuthSingleSig::new(
            key.public_key().to_commitment(),
            AuthSchemeId::Falcon512Poseidon2,
        ))
        .with_component(BasicWallet)
        .build()?;

    // Register both the account and its secret key locally so the client can transact as it.
    client.add_account(&account, false).await?;
    keystore.add_key(&key, account.id()).await?;
    Ok(account.id())
}

/// Polls the synchronized local transaction store until a deployment or publication is committed.
///
/// This confirms the transaction that created an output note, but not the later execution of that
/// note; `wait_for_network_note` handles that separate lifecycle.
async fn wait_for_tx(client: &mut Client<FilesystemKeyStore>, tx_id: TransactionId) -> Result<()> {
    for _ in 0..POLL_ATTEMPTS {
        // Refresh the local store before checking whether the node committed the transaction.
        client.sync_state().await?;
        let transactions = client
            .get_transactions(TransactionFilter::Ids(vec![tx_id]))
            .await?;
        if transactions
            .first()
            .is_some_and(|tx| matches!(tx.status, TransactionStatus::Committed { .. }))
        {
            return Ok(());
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
        client.sync_state().await?;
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
