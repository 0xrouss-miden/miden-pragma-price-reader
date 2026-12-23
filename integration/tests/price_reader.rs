use std::sync::Arc;

use anyhow::{Context, Result};
use integration::config::{PragmaCallConfig, TESTNET_GET_MEDIAN_ROOT, TESTNET_PRAGMA_ORACLE_ID};
use integration::pragma_fpi::{
    build_network_note, build_network_price_reader, compile_note, load_price_reader_package,
    price_slot_name, render_pragma_note,
};
use miden_client::{
    account::component::AccountComponent,
    assembly::{CodeBuilder, DefaultSourceManager},
    asset::FungibleAsset,
    crypto::Poseidon2,
    note::{NetworkAccountTarget, NoteExecutionHint, NoteTag, NoteType},
    transaction::TransactionExecutorError,
    Word,
};
use miden_protocol::{
    account::component::AccountComponentMetadata, errors::MasmError, transaction::RawOutputNote,
};
use miden_testing::{Auth, MockChain, MockTransaction};

#[test]
fn testnet_note_uses_the_btc_usd_key() -> Result<()> {
    let call = PragmaCallConfig::new(TESTNET_PRAGMA_ORACLE_ID, TESTNET_GET_MEDIAN_ROOT)?;
    assert_eq!(call.pair_key, Poseidon2::hash(b"BTC/USD"));
    let package = load_price_reader_package()?;
    compile_note(
        Arc::new(DefaultSourceManager::default()),
        &render_pragma_note(&call),
        &package,
    )?;
    Ok(())
}

#[tokio::test]
async fn network_note_persists_only_the_median() -> Result<()> {
    let (mut chain, transaction) = prepare_price_note(3, 6_500_012_345_678, 8).await?;
    let reader_id = transaction.account().id();
    let update = transaction.execute().await?;
    chain.add_pending_executed_transaction(&update)?;
    chain.prove_next_block()?;

    let reader = chain.committed_account(reader_id)?;
    let stored = reader.storage().get_item(&price_slot_name()?)?;
    assert_eq!(stored, Word::try_from([6_500_012_345_678_u64, 0, 0, 0])?);
    Ok(())
}

#[tokio::test]
async fn network_note_rejects_invalid_oracle_responses() -> Result<()> {
    for (publishers, median, decimals, reason) in [
        (0, 0, 0, "Pragma returned no fresh publisher prices"),
        (1, 0, 8, "Pragma returned a zero BTC/USD price"),
        (2, 100, 6, "Unexpected BTC/USD decimal scale"),
    ] {
        let (_, transaction) = prepare_price_note(publishers, median, decimals).await?;
        let error = transaction
            .execute()
            .await
            .expect_err("invalid price should fail during note execution");
        let TransactionExecutorError::TransactionProgramExecutionFailed(error) = error else {
            return Err(error.into());
        };
        assert!(
            MasmError::new(reason).matches_execution_error(&error),
            "{error}"
        );
    }
    Ok(())
}

async fn prepare_price_note(
    publishers: u32,
    median: u64,
    decimals: u32,
) -> Result<(MockChain, MockTransaction)> {
    let mut rng = rand::rng();
    let fee_faucet = FungibleAsset::mock_issuer();
    let mut builder = MockChain::builder()
        .fee_faucet_id(fee_faucet)
        .verification_base_fee(500);
    let source_manager = Arc::new(DefaultSourceManager::default());

    // Check the FPI input word and return Pragma's four fields in a 16-felt frame.
    let code = format!(
        r#"
        @account_procedure
        pub proc get_median
            push.{} assert_eqw.err="expected the BTC/USD key"
            push.1730000000.{decimals}.{median}.{publishers} swapw dropw
        end
        "#,
        Poseidon2::hash(b"BTC/USD")
    );
    let oracle = AccountComponent::new(
        CodeBuilder::with_source_manager(source_manager.clone())
            .compile_component_code("test::oracle", code)?,
        vec![],
        AccountComponentMetadata::new("test::oracle"),
    )?;
    let root = oracle
        .get_procedure_root_by_path("test::oracle::get_median")
        .context("missing get_median")?;
    let oracle = builder.add_existing_account_from_components(Auth::IncrNonce, [oracle])?;
    let call = PragmaCallConfig::new(&oracle.id().to_hex(), &root.to_string())?;
    let package = load_price_reader_package()?;
    let script = compile_note(source_manager.clone(), &render_pragma_note(&call), &package)?;
    let reader = build_network_price_reader(&mut rng, &script, package, fee_faucet)?;
    let reader_id = reader.id();
    let slot = price_slot_name()?;
    assert_eq!(reader.storage().get_item(&slot)?, Word::default());

    let sender = builder.add_existing_wallet(Auth::IncrNonce)?;
    let funding = builder.add_p2id_note(
        sender.id(),
        reader_id,
        &[FungibleAsset::mock(1_000_000)],
        NoteType::Public,
    )?;
    let note = build_network_note(&mut rng, sender.id(), reader_id, script)?;
    let target = NetworkAccountTarget::try_from(note.attachments())?;
    assert_eq!(target.target_id(), reader_id);
    assert_eq!(target.execution_hint(), NoteExecutionHint::Always);
    assert_eq!(
        note.metadata().tag(),
        NoteTag::with_account_target(reader_id)
    );
    let note_id = note.id();
    builder.add_output_note(RawOutputNote::Full(note));
    let mut chain = builder.build()?;

    let deploy = chain
        .build_transaction(reader)
        .authenticated_input_note(funding.id())
        .build()?
        .execute()
        .await?;
    chain.add_pending_executed_transaction(&deploy)?;
    chain.prove_next_block()?;

    let transaction = chain
        .build_transaction(reader_id)
        .authenticated_input_note(note_id)
        .foreign_accounts([chain.get_foreign_account_inputs(oracle.id())?])
        .with_source_manager(source_manager)
        .build()?;
    Ok((chain, transaction))
}
