//! Token operations for the NTT Manager.
//!
//! # Token Contract Requirements
//!
//! ## Locking Mode
//!
//! Standard SEP-41 tokens (Stellar Asset Contracts) are fully supported.
//! The NTT Manager contract requires no special permissions—it uses the
//! standard `transfer` function to move tokens between accounts and itself.
//! The token's `transfer` must credit exactly `amount`: fee-on-transfer tokens
//! are rejected with `BadAmountAfterTransfer`.
//!
//! ## Burning Mode
//!
//! Burning mode uses two token operations:
//!
//! - `burn(from, amount)` — Part of the standard `TokenInterface` (SEP-41).
//!   The sender authorizes the burn of their own tokens. Works with any
//!   compliant token, including Stellar Asset Contracts.
//! - `mint(to, amount)` — Part of the `StellarAssetInterface` (admin-only).
//!   The NTT Manager must be set as the token admin (or the token contract
//!   must have custom authorization allowing the NTT Manager to mint).
//!
//! ## Recommendation
//!
//! - Use **Locking mode** with existing SEP-41 tokens (simplest setup)
//! - Use **Burning mode** only with a custom NTT-compatible token contract

use soroban_ntt_client::NttManagerError;
use soroban_sdk::{token, Address, Env};

use crate::{state::Mode, storage::InstanceStorage};

/// Queries the token contract for its decimal precision.
///
/// Makes a cross-contract call to the token's `decimals()` function and
/// returns `InvalidDecimals` if the value does not fit a `u8`.
pub fn query_token_decimals(env: &Env, token: &Address) -> Result<u8, NttManagerError> {
    u8::try_from(token::Client::new(env, token).decimals())
        .map_err(|_| NttManagerError::InvalidDecimals)
}

/// Queries the managed token for its decimals on every call, as EVM, Solana
/// and Sui do, rather than caching them.
///
/// Returns `NotInitialized` if the contract has not been initialized, or
/// `InvalidDecimals` if the token reports more than 255.
pub fn get_token_decimals(env: &Env) -> Result<u8, NttManagerError> {
    let token = InstanceStorage::new(env).token()?;
    query_token_decimals(env, &token)
}

/// Transfers tokens from the sender to this contract (locking mode).
///
/// Used for outbound transfers on the canonical chain. The sender must have
/// previously authorized the transfer via `require_auth`.
///
/// Returns `BadAmountAfterTransfer` unless this contract's balance grows by
/// exactly `amount`, so the message never carries more than is locked.
fn lock_tokens(
    env: &Env,
    token_addr: &Address,
    from: &Address,
    amount: i128,
) -> Result<(), NttManagerError> {
    let contract = env.current_contract_address();
    let client = token::Client::new(env, token_addr);
    let before = client.balance(&contract);
    client.transfer(from, &contract, &amount);
    if before.checked_add(amount) != Some(client.balance(&contract)) {
        return Err(NttManagerError::BadAmountAfterTransfer);
    }
    Ok(())
}

/// Transfers tokens from this contract to the recipient (locking mode).
///
/// Used for inbound transfers on the canonical chain to release previously
/// locked tokens to the destination address.
fn unlock_tokens(env: &Env, token_addr: &Address, to: &Address, amount: i128) {
    let contract = env.current_contract_address();
    let client = token::Client::new(env, token_addr);
    client.transfer(&contract, to, &amount);
}

/// Burns tokens from the sender (burning mode).
///
/// Uses the standard `TokenInterface::burn` — the sender authorizes the
/// burn of their own tokens. Works with any SEP-41 compliant token.
fn burn_tokens(env: &Env, token_addr: &Address, from: &Address, amount: i128) {
    let client = token::Client::new(env, token_addr);
    client.burn(from, &amount);
}

/// Mints tokens to the recipient (burning mode).
///
/// Uses `StellarAssetInterface::mint` — an admin-only operation. The NTT
/// Manager must be the token admin or otherwise authorized to mint.
fn mint_tokens(env: &Env, token_addr: &Address, to: &Address, amount: i128) {
    let client = token::StellarAssetClient::new(env, token_addr);
    client.mint(to, &amount);
}

/// Takes custody of tokens for an outbound transfer.
///
/// Dispatches to `lock_tokens` or `burn_tokens` based on the configured mode.
/// This is the primary entry point for outbound token operations.
pub fn custody_tokens(env: &Env, from: &Address, amount: i128) -> Result<(), NttManagerError> {
    let storage = InstanceStorage::new(env);
    let token_addr = storage.token()?;
    let mode = storage.mode()?;
    match mode {
        Mode::Locking => lock_tokens(env, &token_addr, from, amount)?,
        Mode::Burning => burn_tokens(env, &token_addr, from, amount),
    }
    Ok(())
}

/// Releases tokens to the recipient for an inbound transfer.
///
/// Dispatches to `unlock_tokens` or `mint_tokens` based on the configured mode.
/// This is the primary entry point for inbound token operations.
pub fn release_tokens(env: &Env, to: &Address, amount: i128) -> Result<(), NttManagerError> {
    let storage = InstanceStorage::new(env);
    let token_addr = storage.token()?;
    let mode = storage.mode()?;
    match mode {
        Mode::Locking => unlock_tokens(env, &token_addr, to, amount),
        Mode::Burning => mint_tokens(env, &token_addr, to, amount),
    }
    Ok(())
}
