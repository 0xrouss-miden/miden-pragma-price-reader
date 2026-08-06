//! Pragma deployment and call parameters used by the reproduction.
//!
//! These values identify a specific deployment; they are not the procedure interface or FPI
//! calling convention. Their provenance and update procedure are documented in the repository
//! README.

use anyhow::{bail, Context, Result};
use miden_client::account::AccountId;

/// Public account ID of the Pragma Oracle deployment.
pub const TESTNET_PRAGMA_ORACLE_ID: &str = "0x7ad4aa02b1816c117e32853e210c28";
/// MAST root that identifies Pragma's deployed `get_median` procedure.
pub const TESTNET_GET_MEDIAN_ROOT: &str =
    "0xaa3a12d4e9de2dad37c50dba93809b9c17226d512e642d3d620c77088a85da71";
/// First felt of the BTC/USD pair identifier expected by Pragma.
pub const BTC_USD_PREFIX: u64 = 1;
/// Second felt of the BTC/USD pair identifier expected by Pragma.
pub const BTC_USD_SUFFIX: u64 = 0;

/// Everything required to encode one Pragma::get_median FPI call.
pub struct PragmaCallConfig {
    /// Foreign Pragma account that owns the procedure and oracle state.
    pub oracle_id: AccountId,
    /// Hex-encoded MAST root of the `get_median` procedure deployed in `oracle_id`.
    pub get_median_root: String,
    /// First felt of the requested price-pair identifier.
    pub pair_prefix: u64,
    /// Second felt of the requested price-pair identifier.
    pub pair_suffix: u64,
    /// Optional asset amount passed to Pragma; this price-only example uses zero.
    pub amount: u64,
}

impl PragmaCallConfig {
    /// Creates the fixed BTC/USD call after validating both deployment identifiers.
    ///
    /// Validation only checks their encoding; it does not query the network to prove that the
    /// account and procedure are deployed.
    pub fn new(oracle_id: &str, get_median_root: &str) -> Result<Self> {
        // Validate the procedure root separately because it remains a string until it is inserted
        // into the MASM source. The account ID has its own parser below.
        validate_mast_root(get_median_root)?;
        Ok(Self {
            oracle_id: AccountId::from_hex(oracle_id)
                .context("invalid Pragma Oracle account ID")?,
            get_median_root: get_median_root.to_owned(),
            pair_prefix: BTC_USD_PREFIX,
            pair_suffix: BTC_USD_SUFFIX,
            amount: 0,
        })
    }
}

/// Checks that a procedure root has the `0x` plus 64 hexadecimal digits expected by MASM.
///
/// This verifies the shape of the value, not whether that procedure exists in the Oracle account.
fn validate_mast_root(root: &str) -> Result<()> {
    if root.len() != 66
        || !root.starts_with("0x")
        || !root[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        bail!("get_median MAST root must be a 0x-prefixed 32-byte hex digest");
    }
    Ok(())
}
