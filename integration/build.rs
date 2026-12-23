use std::{env, fs, path::PathBuf};

use anyhow::{Context, Result};

fn main() -> Result<()> {
    let contract = "../contracts/price-reader";
    for input in [
        "Cargo.toml",
        "Cargo.lock",
        "miden-project.toml",
        "rust-toolchain.toml",
        ".cargo/config.toml",
        "src",
    ] {
        println!("cargo::rerun-if-changed={contract}/{input}");
    }

    // Let rustup select the contract's nightly. Otherwise midenc inherits the host Cargo
    // executable, toolchain and Clippy driver. Do this before the compiler starts any threads.
    env::set_current_dir(contract)?;
    for var in [
        "CARGO",
        "RUSTC",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTUP_TOOLCHAIN",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
    ] {
        env::remove_var(var);
    }

    let package = cargo_miden::BuildCommand {
        args: vec!["--release".into(), "--locked".into()],
    }
    .exec()?
    .context("cargo miden build returned no price-reader package")?;
    let out = PathBuf::from(env::var_os("OUT_DIR").context("missing Cargo output directory")?);
    fs::copy(package, out.join("price-reader.masp"))?;
    Ok(())
}
