use anyhow::{Context, Result};
use integration::{
    build_network_note, build_price_reader, compile_note, format_btc_usd, load_price_reader,
    read_price_word, PragmaOracle,
};
use miden_client::{
    account::component::AccountComponent,
    assembly::CodeBuilder,
    asset::FungibleAsset,
    note::{NetworkAccountTarget, NoteExecutionHint, NoteTag, NoteType},
    transaction::TransactionExecutorError,
};
use miden_protocol::{
    account::component::AccountComponentMetadata, errors::MasmError, transaction::RawOutputNote,
};
use miden_testing::{Auth, MockChain, MockTransaction};

#[tokio::test]
async fn network_note_persists_only_the_median() -> Result<()> {
    let median = 6_500_012_345_678;
    let (mut chain, transaction) = prepare_price_note(3, median, 8).await?;
    let reader_id = transaction.account().id();
    let before = read_price_word(chain.committed_account(reader_id)?)?;
    assert_eq!(before, [0; 4]);

    let update = transaction.execute().await?;
    chain.add_pending_executed_transaction(&update)?;
    chain.prove_next_block()?;

    let after = read_price_word(chain.committed_account(reader_id)?)?;
    assert_eq!(after, [median, 0, 0, 0]);
    println!("price slot  {before:?} -> {after:?}");
    println!("BTC/USD     {}", format_btc_usd(after[0]));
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

#[test]
fn testnet_note_compiles() -> Result<()> {
    compile_note(
        CodeBuilder::new(),
        &PragmaOracle::testnet()?,
        &load_price_reader()?,
    )?;
    Ok(())
}

#[test]
fn btc_usd_has_eight_decimal_places() {
    assert_eq!(format_btc_usd(6_500_000_000_001), "65000.00000001");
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
    let compiler = CodeBuilder::new();
    let source_manager = compiler.source_manager();

    // Check the key against Pragma's published BTC/USD value, then return a fixed quote.
    let btc_usd_key = "0xd189b4e9c38c367ba926ddb0044b781ca8fff18dcc10a0c75ff5600a1eb4d0eb";
    let code = format!(
        r#"
        @account_procedure
        pub proc get_median
            push.{btc_usd_key} assert_eqw.err="expected the BTC/USD key"
            push.1730000000.{decimals}.{median}.{publishers} swapw dropw
        end
        "#
    );
    let oracle = AccountComponent::new(
        compiler
            .clone()
            .compile_component_code("test::oracle", code)?,
        vec![],
        AccountComponentMetadata::new("test::oracle"),
    )?;
    let get_median_root = oracle
        .get_procedure_root_by_path("test::oracle::get_median")
        .context("missing get_median")?;
    let oracle = builder.add_existing_account_from_components(Auth::IncrNonce, [oracle])?;
    let oracle = PragmaOracle {
        id: oracle.id(),
        get_median_root: get_median_root.into(),
    };
    let package = load_price_reader()?;
    let script = compile_note(compiler, &oracle, &package)?;
    let reader = build_price_reader(&mut rng, &script, package, fee_faucet)?;
    let reader_id = reader.id();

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
        // On testnet the network fetches this public account when FPI runs.
        .foreign_accounts([chain.get_foreign_account_inputs(oracle.id)?])
        .with_source_manager(source_manager)
        .build()?;
    Ok((chain, transaction))
}
