use std::{collections::BTreeSet, sync::Arc};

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
    assembly::{CodeBuilder, SourceManagerSync},
    asset::AssetAmount,
    note::{
        NetworkAccountTarget, Note, NoteAssets, NoteAttachment, NoteAttachments, NoteExecutionHint,
        NoteRecipient, NoteScript, NoteStorage, NoteTag, NoteType, PartialNoteMetadata,
    },
    rng::draw_word,
    vm::Package,
    Deserializable, Word,
};
use rand::Rng;

use crate::config::PragmaCallConfig;

/// Storage name generated from the Rust component and field names.
pub const PRICE_SLOT_NAME: &str = "price_reader::price_reader::price";

/// MASM template embedded in this binary and rendered before it is compiled into a note script.
const PRAGMA_NOTE_TEMPLATE: &str = include_str!("../../masm/notes/pragma_price_note.masm");

/// Loads the guest package compiled by build.rs with the pinned Miden contract SDK.
pub fn load_price_reader_package() -> Result<Package> {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/price-reader.masp"));
    Package::read_from_bytes(bytes).context("failed to decode compiled price-reader package")
}

/// Parses the generated storage name into the validated type used to read account state.
pub fn price_slot_name() -> Result<StorageSlotName> {
    StorageSlotName::new(PRICE_SLOT_NAME).context("invalid price storage slot name")
}

/// Inserts the Pragma deployment and call arguments into the MASM note template.
///
/// Rendering happens before compilation, so these values become part of the resulting note script
/// and therefore affect its `NoteScriptRoot`.
pub fn render_pragma_note(call: &PragmaCallConfig) -> String {
    // Miden account IDs consist of two felts, which MASM expects as separate stack values.
    PRAGMA_NOTE_TEMPLATE
        .replace(
            "{oracle_prefix}",
            &call.oracle_id.prefix().as_u64().to_string(),
        )
        .replace("{oracle_suffix}", &call.oracle_id.suffix().to_string())
        .replace("{get_median_root}", &call.get_median_root.to_hex())
        .replace("{pair_key}", &call.pair_key.to_hex())
}

/// Compiles the rendered MASM into the script that will be stored inside the network note.
///
/// Static linking resolves the local `set_price` call. FPI loads the Pragma procedure using the
/// oracle account ID and procedure root at execution time.
pub fn compile_note(
    source_manager: Arc<dyn SourceManagerSync>,
    code: &str,
    price_reader_package: &Package,
) -> Result<NoteScript> {
    CodeBuilder::with_source_manager(source_manager)
        .with_statically_linked_package(price_reader_package)?
        .compile_note_script(code)
        .context("failed to compile the Pragma FPI note")
}

/// Constructs the public Price Reader account and authorizes this note script to execute on it.
pub fn build_network_price_reader(
    rng: &mut impl Rng,
    allowed_note: &NoteScript,
    price_reader_package: Package,
    fee_faucet_id: AccountId,
) -> Result<Account> {
    // Give the Rust component its initial persistent state: no price has been stored yet.
    let mut init_storage = InitStorageData::default();
    init_storage
        .insert_value(PRICE_SLOT_NAME, Word::default())
        .context("failed to initialize the price storage value")?;
    let component = AccountComponent::from_package(price_reader_package, &init_storage)
        .context("failed to instantiate the compiled Rust price-reader component")?;

    // The reader pays its transaction fees from its own vault. Its allowed notes carry no surcharge.
    let allowed_roots = BTreeSet::from([allowed_note.root()]);
    let fee_policy = BasicConstantFeePolicy::new().with_fees(
        allowed_roots
            .iter()
            .copied()
            .chain(AuthNetworkAccount::default_allowed_note_scripts())
            .map(|root| (root, AssetAmount::ZERO)),
    );
    let fee_manager = FeePolicyManager::builder()
        .fee_faucet_id(fee_faucet_id)
        .active_fee_policy(fee_policy.into())
        .build();
    let auth = AuthNetworkAccount::new(allowed_roots, fee_manager)
        .context("failed to create the network-account note allowlist")?;

    // The random seed makes this a new account with its own unique AccountId.
    let mut seed = [0_u8; 32];
    rng.fill_bytes(&mut seed);

    // The account must be public so the network can load and update its state.
    AccountBuilder::new(seed)
        .account_type(AccountType::Public)
        .with_components(auth)
        .with_component(component)
        .build_with_schema_commitment()
        .context("failed to build the network price-reader account")
}

/// Creates a public, asset-free network note addressed to the Price Reader account.
///
/// The note contains its script and target, but deliberately contains no list of foreign accounts;
/// the embedded script identifies Pragma when it executes the FPI instruction.
pub fn build_network_note(
    rng: &mut impl Rng,
    sender: AccountId,
    target: AccountId,
    script: NoteScript,
) -> Result<Note> {
    // The attachment declares which account must execute this network note.
    let target_attachment = NetworkAccountTarget::new(target, NoteExecutionHint::Always)
        .context("invalid NTX target")?;
    let attachments = NoteAttachments::new(vec![NoteAttachment::from(target_attachment)])?;

    // Public metadata records the publisher and uses the target account in the discovery tag.
    let metadata = PartialNoteMetadata::new(sender, NoteType::Public)
        .with_tag(NoteTag::with_account_target(target));

    // A random serial number makes the recipient unique. This example needs no note inputs.
    let recipient = NoteRecipient::new(draw_word(rng), script, NoteStorage::new(vec![])?);

    // The note transports an instruction, not funds, so its asset collection is empty.
    Ok(Note::with_attachments(
        NoteAssets::default(),
        metadata,
        recipient,
        attachments,
    ))
}
