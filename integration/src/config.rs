//! Pragma oracle v1 deployment and BTC/USD pair configuration.

use anyhow::{Context, Result};
use miden_client::{account::AccountId, Word};

/// Public account ID of the Pragma oracle v1 deployment.
pub const TESTNET_PRAGMA_ORACLE_ID: &str = "0xf86fe46c20e578513374651ecd6d0f";
/// MAST root that identifies Pragma's deployed `get_median` procedure.
pub const TESTNET_GET_MEDIAN_ROOT: &str =
    "0x633ac6865a1c4c27f065c07439d59bffdcd931ed9a706abbe2ae70dcd76031ac";
/// Poseidon2 hash of the UTF-8 bytes of `BTC/USD`, as published by Pragma.
const BTC_USD_KEY: &str = "0xd189b4e9c38c367ba926ddb0044b781ca8fff18dcc10a0c75ff5600a1eb4d0eb";

/// Everything required to encode one Pragma::get_median FPI call.
pub struct PragmaCallConfig {
    /// Foreign Pragma account that owns the procedure and oracle state.
    pub oracle_id: AccountId,
    /// MAST root of the `get_median` procedure deployed in `oracle_id`.
    pub get_median_root: Word,
    /// BTC/USD key accepted by Pragma oracle v1.
    pub pair_key: Word,
}

impl PragmaCallConfig {
    /// Parses the deployment identifiers and the fixed BTC/USD key.
    pub fn new(oracle_id: &str, get_median_root: &str) -> Result<Self> {
        Ok(Self {
            oracle_id: AccountId::from_hex(oracle_id)
                .context("invalid Pragma oracle account ID")?,
            get_median_root: Word::try_from(get_median_root).context("invalid get_median root")?,
            pair_key: Word::try_from(BTC_USD_KEY).context("invalid BTC/USD key")?,
        })
    }
}
