use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use miden_client::{
    account::{
        component::{AccountComponent, AuthNetworkAccount, InitStorageData},
        Account, AccountBuilder, AccountBuilderSchemaCommitmentExt, AccountId, AccountType,
        StorageSlotName,
    },
    assembly::{CodeBuilder, SourceManagerSync},
    crypto::FeltRng,
    note::{
        NetworkAccountTarget, Note, NoteAssets, NoteAttachment, NoteAttachments, NoteExecutionHint,
        NoteRecipient, NoteScript, NoteStorage, NoteTag, NoteType, PartialNoteMetadata,
    },
    vm::Package,
    Deserializable, Word,
};
use rand::RngCore;

use crate::config::PragmaCallConfig;

/// Storage name generated from the Rust component and field names.
pub const PRICE_SLOT_NAME: &str = "price_reader::price_reader::price";

/// MASM template embedded in this binary and rendered before it is compiled into a note script.
const PRAGMA_NOTE_TEMPLATE: &str = include_str!("../../masm/notes/pragma_price_note.masm");

/// Builds the Rust Price Reader component and decodes its `.masp` artifact as a Miden package.
pub fn build_price_reader_package() -> Result<Package> {
    // Resolve the component manifest independently of the directory from which the binary runs.
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../contracts/price-reader/Cargo.toml")
        .canonicalize()
        .context("price-reader Cargo manifest is missing")?;
    let args = vec![
        "cargo".to_owned(),
        "miden".to_owned(),
        "build".to_owned(),
        "--release".to_owned(),
        "--manifest-path".to_owned(),
        manifest_path.display().to_string(),
    ];

    // Compile Rust to the Miden package that supplies the account component and its metadata.
    let output = cargo_miden::run(args.into_iter())?
        .context("cargo miden build returned no package")?
        .unwrap_build_output();
    let artifact_path = output
        .into_iter()
        .next()
        .context("cargo miden build returned no artifact path")?;

    // Load the generated package so its component can be instantiated and linked below.
    let bytes = std::fs::read(&artifact_path).with_context(|| {
        format!(
            "failed to read compiled price-reader package {}",
            artifact_path.display()
        )
    })?;
    Package::read_from_bytes(&bytes).context("failed to decode compiled price-reader package")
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
        .replace("{get_median_root}", &call.get_median_root)
        .replace("{pair_prefix}", &call.pair_prefix.to_string())
        .replace("{pair_suffix}", &call.pair_suffix.to_string())
        .replace("{amount}", &call.amount.to_string())
}

/// Compiles the rendered MASM into the script that will be stored inside the network note.
///
/// Static linking resolves the local `set-price` component call. Pragma itself is not linked into
/// the script: the FPI instruction finds it from the Oracle account ID and procedure root at run
/// time.
pub fn compile_note(
    source_manager: Arc<dyn SourceManagerSync>,
    code: &str,
    price_reader_package: &Package,
) -> Result<NoteScript> {
    CodeBuilder::with_source_manager(source_manager)
        .with_statically_linked_library(price_reader_package.mast.as_ref())?
        .compile_note_script(code)
        .context("failed to compile the Pragma FPI note")
}

/// Constructs the public Price Reader account and authorizes this note script to execute on it.
pub fn build_network_price_reader<R: RngCore>(
    rng: &mut R,
    allowed_note: &NoteScript,
    price_reader_package: &Package,
) -> Result<Account> {
    // Give the Rust component its initial persistent state: no price has been stored yet.
    let mut init_storage = InitStorageData::default();
    init_storage
        .insert_value(PRICE_SLOT_NAME, Word::default())
        .context("failed to initialize the price storage value")?;
    let component = AccountComponent::from_package(price_reader_package, &init_storage)
        .context("failed to instantiate the compiled Rust price-reader component")?;

    // Authorization is granted to the script root, not to one particular NoteId. This becomes the
    // account's effective policy when the newly constructed account is deployed.
    let auth = AuthNetworkAccount::with_allowed_notes(BTreeSet::from([allowed_note.root()]))
        .context("failed to create the network-account note allowlist")?;

    // The random seed makes this a new account with its own unique AccountId.
    let mut seed = [0_u8; 32];
    rng.fill_bytes(&mut seed);

    // The account must be public so the network can load and update its state.
    AccountBuilder::new(seed)
        .account_type(AccountType::Public)
        .with_auth_component(auth)
        .with_component(component)
        .build_with_schema_commitment()
        .context("failed to build the network price-reader account")
}

/// Creates a public, asset-free network note addressed to the Price Reader account.
///
/// The note contains its script and target, but deliberately contains no list of foreign accounts;
/// the embedded script identifies Pragma when it executes the FPI instruction.
pub fn build_network_note<R: FeltRng>(
    rng: &mut R,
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
    let recipient = NoteRecipient::new(rng.draw_word(), script, NoteStorage::new(vec![])?);

    // The note transports an instruction, not funds, so its asset collection is empty.
    Ok(Note::with_attachments(
        NoteAssets::default(),
        metadata,
        recipient,
        attachments,
    ))
}
