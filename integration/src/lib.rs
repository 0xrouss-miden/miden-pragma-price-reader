//! Build a network note that reads from Pragma and writes to a Miden account.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use miden_client::{
    account::{
        component::{
            AccountComponent, AuthNetworkAccount, BasicConstantFeePolicy, FeePolicyManager,
            InitStorageData,
        },
        Account, AccountBuilder, AccountBuilderSchemaCommitmentExt, AccountId, AccountType,
        StorageSlotName,
    },
    assembly::CodeBuilder,
    asset::AssetAmount,
    crypto::Poseidon2,
    note::{
        NetworkAccountTarget, Note, NoteAssets, NoteAttachment, NoteAttachments, NoteExecutionHint,
        NoteRecipient, NoteScript, NoteStorage, NoteTag, NoteType, PartialNoteMetadata,
    },
    rng::draw_word,
    vm::Package,
    Deserializable, Word,
};
use rand::{Rng, RngExt};

const PRICE_SLOT: &str = "price_reader::price_reader::price";

pub struct PragmaOracle {
    pub id: AccountId,
    pub get_median_root: Word,
}

impl PragmaOracle {
    pub fn testnet() -> Result<Self> {
        Ok(Self {
            id: AccountId::from_hex("0xf86fe46c20e578513374651ecd6d0f")?,
            get_median_root: Word::try_from(
                "0x633ac6865a1c4c27f065c07439d59bffdcd931ed9a706abbe2ae70dcd76031ac",
            )?,
        })
    }
}

/// Cargo builds the Rust component in `integration/build.rs`.
pub fn load_price_reader() -> Result<Package> {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/price-reader.masp"));
    Package::read_from_bytes(bytes).context("failed to decode the price-reader package")
}

pub fn compile_note(
    builder: CodeBuilder,
    oracle: &PragmaOracle,
    reader: &Package,
) -> Result<NoteScript> {
    // The oracle ID, procedure root and pair become part of the note script's root.
    let code = include_str!("../../masm/notes/pragma_price_note.masm")
        .replace("{oracle_prefix}", &oracle.id.prefix().as_u64().to_string())
        .replace("{oracle_suffix}", &oracle.id.suffix().to_string())
        .replace("{get_median_root}", &oracle.get_median_root.to_hex())
        .replace("{pair_key}", &Poseidon2::hash(b"BTC/USD").to_hex());

    // Link set_price locally. The network loads Pragma's get_median during FPI.
    builder
        .with_statically_linked_package(reader)?
        .compile_note_script(code)
        .context("failed to compile the Pragma note")
}

pub fn build_price_reader(
    rng: &mut impl Rng,
    script: &NoteScript,
    package: Package,
    fee_faucet_id: AccountId,
) -> Result<Account> {
    let mut storage = InitStorageData::default();
    storage.insert_value(PRICE_SLOT, Word::default())?;
    let component = AccountComponent::from_package(package, &storage)?;

    // The reader authorizes the compiled script and pays fees from its own vault.
    let allowed = BTreeSet::from([script.root()]);
    let policy = BasicConstantFeePolicy::new().with_fees(
        allowed
            .iter()
            .copied()
            .chain(AuthNetworkAccount::default_allowed_note_scripts())
            .map(|root| (root, AssetAmount::ZERO)),
    );
    let fees = FeePolicyManager::builder()
        .fee_faucet_id(fee_faucet_id)
        .active_fee_policy(policy.into())
        .build();
    let auth = AuthNetworkAccount::new(allowed, fees)?;

    AccountBuilder::new(rng.random())
        .account_type(AccountType::Public)
        .with_components(auth)
        .with_component(component)
        .build_with_schema_commitment()
        .context("failed to build the price reader")
}

pub fn build_network_note(
    rng: &mut impl Rng,
    sender: AccountId,
    reader: AccountId,
    script: NoteScript,
) -> Result<Note> {
    // The tag helps discover the note. The attachment selects the account that executes it.
    let metadata = PartialNoteMetadata::new(sender, NoteType::Public)
        .with_tag(NoteTag::with_account_target(reader));
    let target = NetworkAccountTarget::new(reader, NoteExecutionHint::Always)?;
    let recipient = NoteRecipient::new(draw_word(rng), script, NoteStorage::default());
    Ok(Note::with_attachments(
        NoteAssets::default(),
        metadata,
        recipient,
        NoteAttachments::new(vec![NoteAttachment::from(target)])?,
    ))
}

pub fn read_price_word(reader: &Account) -> Result<[u64; 4]> {
    let slot = StorageSlotName::new(PRICE_SLOT)?;
    Ok(reader.storage().get_item(&slot)?.into())
}

pub fn format_btc_usd(median: u64) -> String {
    const SCALE: u64 = 100_000_000;
    format!("{}.{:08}", median / SCALE, median % SCALE)
}
