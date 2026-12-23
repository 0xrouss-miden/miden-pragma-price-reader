use std::{path::Path, sync::Arc, time::Instant};

use anyhow::{bail, ensure, Context, Result};
use integration::{read_price_word, PragmaOracle};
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
    transaction::{TransactionRequestBuilder, TransactionStatus},
    Client, RemoteTransactionProver,
};
use miden_client_sqlite_store::ClientBuilderSqliteExt;
use miden_pow_rate_limiter::Challenge;
use rand::RngExt;
use serde::{de::DeserializeOwned, Deserialize};
use tokio::time::{sleep, Duration};

const POLL_ATTEMPTS: usize = 40;
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const FAUCET_URL: &str = "https://faucet-api.testnet.miden.io";
const FAUCET_AMOUNT_BASE_UNITS: u64 = 1_000_000;

pub struct Testnet {
    pub client: Client<FilesystemKeyStore>,
    pub fee_asset: AssetId,
    rpc: Arc<GrpcClient>,
    keystore: Arc<FilesystemKeyStore>,
    http: reqwest::Client,
}

impl Testnet {
    pub async fn connect(data_dir: &Path, oracle: &PragmaOracle) -> Result<Self> {
        let endpoint = Endpoint::testnet();
        tokio::fs::create_dir_all(data_dir).await?;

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
        verify_oracle(rpc.as_ref(), oracle).await?;
        let header = client.get_latest_block_header().await?;
        let fee_asset = client
            .get_protocol_config(header.protocol_config_commitment())
            .await?
            .fee_asset_id();

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            fee_asset,
            rpc,
            keystore,
            http,
        })
    }

    pub async fn create_sender(&mut self) -> Result<AccountId> {
        let key = AuthSecretKey::new_falcon512_poseidon2_with_rng(self.client.rng());

        let account = AccountBuilder::new(self.client.rng().random())
            .account_type(AccountType::Public)
            .with_component(AuthSingleSig::from_public_key(key.public_key()))
            .with_component(BasicWallet)
            .build()?;

        self.client.add_account(&account, false).await?;
        self.keystore.add_key(&key, account.id()).await?;
        Ok(account.id())
    }

    // Each new account consumes its faucet note in its first transaction.
    pub async fn submit_funded(
        &mut self,
        account: AccountId,
        request: TransactionRequestBuilder,
    ) -> Result<()> {
        let funds = fund_account(&mut self.client, &self.http, account, self.fee_asset).await?;
        let request = request.input_notes([(funds, None)]).build()?;
        let tx_id = self.client.submit_new_transaction(account, request).await?;
        for _ in 0..POLL_ATTEMPTS {
            self.client.sync_chain().await?;
            let transactions = self
                .client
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

    pub async fn wait_for_consumption(&self, id: NoteId) -> Result<()> {
        for _ in 0..POLL_ATTEMPTS {
            match self.rpc.get_network_note_status(id).await {
                Ok(info) => match info.status {
                    NetworkNoteStatus::NullifierCommitted => return Ok(()),
                    NetworkNoteStatus::Discarded => bail!(
                        "network discarded the note: {}",
                        info.last_error.as_deref().unwrap_or("unknown error")
                    ),
                    NetworkNoteStatus::Pending | NetworkNoteStatus::NullifierInflight => {}
                },
                // The node can take a few blocks to index a published note.
                Err(error) => eprintln!("Waiting for note status: {error}"),
            }
            sleep(POLL_INTERVAL).await;
        }
        bail!("network note {id} was not consumed before timeout")
    }

    pub async fn wait_for_price(&mut self, reader: AccountId) -> Result<[u64; 4]> {
        for _ in 0..POLL_ATTEMPTS {
            self.client.sync_chain().await?;
            let account = self
                .client
                .get_account(reader)
                .await?
                .context("price reader missing from the local store")?;
            let word = read_price_word(&account)?;
            ensure!(word[1..] == [0; 3], "invalid price word {word:?}");
            if word[0] != 0 {
                return Ok(word);
            }
            sleep(POLL_INTERVAL).await;
        }
        bail!("note consumed but price storage did not update before timeout")
    }
}

/// Fail before requesting funds if this deployment no longer exposes the expected procedure.
async fn verify_oracle(rpc: &GrpcClient, oracle: &PragmaOracle) -> Result<()> {
    let (_, account) = rpc
        .get_account(GetAccountRequest::new(oracle.id))
        .await
        .context("failed to fetch the Pragma oracle")?;
    let account = account
        .into_details()
        .context("Pragma oracle has no public account details")?;
    ensure!(
        account.code.has_procedure(oracle.get_median_root),
        "Pragma oracle {} does not expose get_median at {}",
        oracle.id.to_hex(),
        oracle.get_median_root
    );
    Ok(())
}

async fn faucet_request<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
    let response = request.send().await.map_err(reqwest::Error::without_url)?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await?;
        bail!("faucet returned {status} ({})", body.trim());
    }
    Ok(response.json().await?)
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
    let response: PowResponse = faucet_request(
        http.get(format!("{FAUCET_URL}/pow"))
            .query(&[("account_id", &account_id), ("amount", &amount)]),
    )
    .await
    .context("failed to request the faucet challenge")?;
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
    let funds: FundsResponse =
        faucet_request(http.get(format!("{FAUCET_URL}/get_tokens")).query(&[
            ("account_id", &account_id),
            ("asset_amount", &amount),
            ("challenge", &response.challenge),
            ("nonce", &nonce.to_string()),
        ]))
        .await
        .context("failed to request testnet USDCx")?;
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

#[tokio::test]
#[ignore = "requires the public Miden testnet RPC"]
async fn testnet_sync_and_pragma() -> Result<()> {
    let directory = tempfile::tempdir()?;
    Testnet::connect(directory.path(), &PragmaOracle::testnet()?).await?;
    Ok(())
}
