mod testnet;

use std::path::Path;

use anyhow::{Context, Result};
use integration::{
    build_network_note, build_price_reader, compile_note, format_btc_usd, load_price_reader,
    read_price_word, PragmaOracle,
};
use miden_client::transaction::TransactionRequestBuilder;
use testnet::Testnet;

#[tokio::main]
async fn main() -> Result<()> {
    let oracle = PragmaOracle::testnet()?;
    let mut net = Testnet::connect(Path::new("pragma-fpi-data/v0.19"), &oracle).await?;

    // Compile first so the reader can authorize this exact script.
    let package = load_price_reader()?;
    let script = compile_note(net.client.code_builder(), &oracle, &package)?;
    let reader = build_price_reader(
        net.client.rng(),
        &script,
        package,
        net.fee_asset.faucet_id(),
    )?;
    let before = read_price_word(&reader)?;
    let reader_id = reader.id();
    net.client.add_account(&reader, false).await?;
    net.submit_funded(reader_id, TransactionRequestBuilder::new())
        .await
        .context("failed to deploy the price reader")?;
    println!("Reader deployed at {}", reader_id.to_hex());

    // The wallet publishes the note. The reader executes it in a later transaction.
    let sender = net.create_sender().await?;
    let note = build_network_note(net.client.rng(), sender, reader_id, script)?;
    let note_id = note.id();
    let publish = TransactionRequestBuilder::new().own_output_notes([note]);
    net.submit_funded(sender, publish)
        .await
        .context("failed to publish the price note")?;
    println!("Published note {}", note_id.to_hex());

    // The node can confirm consumption before the local account has synced.
    net.wait_for_consumption(note_id).await?;
    let after = net.wait_for_price(reader_id).await?;
    println!("price slot  {before:?} -> {after:?}");
    println!("BTC/USD     {}", format_btc_usd(after[0]));
    Ok(())
}
