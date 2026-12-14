//! Agent Wallet — a Soroban contract wallet for AI agents.
//!
//! The owner (a human) funds this contract and sets the rules; the agent
//! (a separate key) can only pay whitelisted payees, at most
//! `per_tx_limit` per payment and `daily_limit` per UTC day. All limits
//! are enforced on-chain: even a leaked agent key cannot overspend or
//! pay outside the whitelist. The owner can pause spending instantly,
//! rotate the agent key, change limits/whitelist, and withdraw funds.
//!
//! Storage layout (see design notes):
//! - Instance storage: config (owner/agent/token/limits/paused) and the
//!   `(current_day, spent_today)` counter. Never Temporary storage —
//!   TTL expiry there would silently unpause or reset the daily spend.
//! - Persistent storage: one `Payee(Address)` key per whitelisted payee,
//!   so the whitelist scales without bloating the instance entry.

#![no_std]

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short, token, Address, Env,
    MuxedAddress, String,
};

/// ~5s per ledger: renew when below 7 days, extend to ~30 days so the
/// contract stays live through async judging.
const TTL_THRESHOLD: u32 = 120_960;
const TTL_EXTEND_TO: u32 = 518_400;
const SECONDS_PER_DAY: u64 = 86_400;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum WalletError {
    Paused = 1,
    PayeeNotWhitelisted = 2,
    InvalidAmount = 3,
    InvalidLimit = 4,
    ExceedsPerTxLimit = 5,
    ExceedsDailyLimit = 6,
    SameOwnerAndAgent = 7,
    SelfTransferNotAllowed = 8,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Owner,
    Agent,
    Token,
    DailyLimit,
    PerTxLimit,
    Paused,
    CurrentDay,
    SpentToday,
    Payee(Address),
}

/// Snapshot of the wallet configuration for frontends / CLI (one RPC call).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub owner: Address,
    pub agent: Address,
    pub token: Address,
    pub daily_limit: i128,
    pub per_tx_limit: i128,
    pub paused: bool,
    pub spent_today: i128,
    pub remaining_today: i128,
}

#[contract]
pub struct AgentWallet;

#[contractimpl]
impl AgentWallet {
    /// Atomic constructor: initialization happens in the same operation
    /// that creates the contract, so nobody can front-run `init`.
    pub fn __constructor(
        env: Env,
        owner: Address,
        agent: Address,
        token: Address,
        daily_limit: i128,
        per_tx_limit: i128,
    ) -> Result<(), WalletError> {
        if owner == agent {
            return Err(WalletError::SameOwnerAndAgent);
        }
        if daily_limit < 0 || per_tx_limit < 0 {
            return Err(WalletError::InvalidLimit);
        }
        let s = env.storage().instance();
        s.set(&DataKey::Owner, &owner);
        s.set(&DataKey::Agent, &agent);
        s.set(&DataKey::Token, &token);
        s.set(&DataKey::DailyLimit, &daily_limit);
        s.set(&DataKey::PerTxLimit, &per_tx_limit);
        s.set(&DataKey::Paused, &false);
        s.set(&DataKey::CurrentDay, &Self::today(&env));
        s.set(&DataKey::SpentToday, &0i128);
        s.extend_ttl(TTL_THRESHOLD, TTL_EXTEND_TO);
        env.events()
            .publish((symbol_short!("init"), owner), (agent, token));
        Ok(())
    }

    // ---- owner-only administration ----

    pub fn set_daily_limit(env: Env, amount: i128) -> Result<(), WalletError> {
        Self::require_owner(&env);
        if amount < 0 {
            return Err(WalletError::InvalidLimit);
        }
        env.storage().instance().set(&DataKey::DailyLimit, &amount);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("limit"), symbol_short!("daily")), amount);
        Ok(())
    }

    pub fn set_per_tx_limit(env: Env, amount: i128) -> Result<(), WalletError> {
        Self::require_owner(&env);
        if amount < 0 {
            return Err(WalletError::InvalidLimit);
        }
        env.storage()
            .instance()
            .set(&DataKey::PerTxLimit, &amount);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("limit"), symbol_short!("per_tx")), amount);
        Ok(())
    }

    pub fn add_payee(env: Env, payee: Address) {
        Self::require_owner(&env);
        let key = DataKey::Payee(payee.clone());
        env.storage().persistent().set(&key, &());
        env.storage()
            .persistent()
            .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND_TO);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("payee_add"), payee), ());
    }

    pub fn remove_payee(env: Env, payee: Address) {
        Self::require_owner(&env);
        env.storage()
            .persistent()
            .remove(&DataKey::Payee(payee.clone()));
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("payee_rm"), payee), ());
    }

    pub fn pause(env: Env) {
        Self::require_owner(&env);
        env.storage().instance().set(&DataKey::Paused, &true);
        Self::extend_instance_ttl(&env);
        env.events().publish((symbol_short!("paused"),), true);
    }

    pub fn unpause(env: Env) {
        Self::require_owner(&env);
        env.storage().instance().set(&DataKey::Paused, &false);
        Self::extend_instance_ttl(&env);
        env.events().publish((symbol_short!("paused"),), false);
    }

    /// Rotate the agent key (e.g. after a suspected leak): pause, rotate,
    /// unpause — whitelist, limits and address stay intact.
    pub fn set_agent(env: Env, new_agent: Address) -> Result<(), WalletError> {
        Self::require_owner(&env);
        if new_agent == Self::owner(&env) {
            return Err(WalletError::SameOwnerAndAgent);
        }
        env.storage().instance().set(&DataKey::Agent, &new_agent);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("agent_set"), new_agent), ());
        Ok(())
    }

    /// Owner withdraws the main token to any address. Not subject to the
    /// agent limits or pause — the owner always keeps an exit.
    pub fn withdraw(env: Env, to: Address, amount: i128) -> Result<(), WalletError> {
        Self::require_owner(&env);
        if amount <= 0 {
            return Err(WalletError::InvalidAmount);
        }
        if to == env.current_contract_address() {
            return Err(WalletError::SelfTransferNotAllowed);
        }
        Self::transfer(&env, &to, amount);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("withdraw"), to), amount);
        Ok(())
    }

    // ---- agent spending ----

    /// Agent payment. Enforces, in order: not paused, positive amount,
    /// no self-transfer, payee whitelisted, per-tx limit, daily limit.
    /// The daily window rolls over automatically by ledger timestamp.
    pub fn pay(env: Env, to: Address, amount: i128, memo: String) -> Result<(), WalletError> {
        Self::agent(&env).require_auth();
        Self::enforce_and_record_spend(&env, &to, amount)?;
        Self::transfer(&env, &to, amount);
        env.events()
            .publish((symbol_short!("pay"), to), (amount, memo));
        Ok(())
    }

    // ---- views ----

    pub fn is_payee(env: Env, payee: Address) -> bool {
        env.storage()
            .persistent()
            .has(&DataKey::Payee(payee))
    }

    pub fn is_paused(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&DataKey::Paused)
            .unwrap_or(false)
    }

    pub fn spent_today(env: Env) -> i128 {
        Self::spent_today_inner(&env)
    }

    pub fn remaining_today(env: Env) -> i128 {
        let limit: i128 = env
            .storage()
            .instance()
            .get(&DataKey::DailyLimit)
            .unwrap_or(0);
        // Saturating: owner may lower the limit below today's spend.
        limit.saturating_sub(Self::spent_today_inner(&env)).max(0)
    }

    pub fn get_config(env: Env) -> Config {
        let s = env.storage().instance();
        Config {
            owner: Self::owner(&env),
            agent: Self::agent(&env),
            token: s.get(&DataKey::Token).unwrap(),
            daily_limit: s.get(&DataKey::DailyLimit).unwrap_or(0),
            per_tx_limit: s.get(&DataKey::PerTxLimit).unwrap_or(0),
            paused: Self::is_paused(env.clone()),
            spent_today: Self::spent_today_inner(&env),
            remaining_today: Self::remaining_today(env),
        }
    }

    // ---- internals ----

    fn today(env: &Env) -> u64 {
        env.ledger().timestamp() / SECONDS_PER_DAY
    }

    fn owner(env: &Env) -> Address {
        env.storage().instance().get(&DataKey::Owner).unwrap()
    }

    fn agent(env: &Env) -> Address {
        env.storage().instance().get(&DataKey::Agent).unwrap()
    }

    fn require_owner(env: &Env) {
        Self::owner(env).require_auth();
    }

    fn extend_instance_ttl(env: &Env) {
        env.storage()
            .instance()
            .extend_ttl(TTL_THRESHOLD, TTL_EXTEND_TO);
    }

    /// Spend so far in the current UTC day; lazily zero after rollover
    /// so views never report yesterday's number.
    fn spent_today_inner(env: &Env) -> i128 {
        let s = env.storage().instance();
        let current_day: u64 = s.get(&DataKey::CurrentDay).unwrap_or(0);
        if Self::today(env) > current_day {
            0
        } else {
            s.get(&DataKey::SpentToday).unwrap_or(0)
        }
    }

    /// Shared policy kernel: validate a spend and record it. Used by
    /// `pay()` today; the planned `__check_auth` (x402 / external
    /// SEP-41 transfer) path will reuse exactly this function.
    fn enforce_and_record_spend(
        env: &Env,
        to: &Address,
        amount: i128,
    ) -> Result<(), WalletError> {
        if Self::is_paused(env.clone()) {
            return Err(WalletError::Paused);
        }
        if amount <= 0 {
            return Err(WalletError::InvalidAmount);
        }
        if *to == env.current_contract_address() {
            return Err(WalletError::SelfTransferNotAllowed);
        }
        let payee_key = DataKey::Payee(to.clone());
        if !env.storage().persistent().has(&payee_key) {
            return Err(WalletError::PayeeNotWhitelisted);
        }
        env.storage()
            .persistent()
            .extend_ttl(&payee_key, TTL_THRESHOLD, TTL_EXTEND_TO);

        let s = env.storage().instance();
        let per_tx_limit: i128 = s.get(&DataKey::PerTxLimit).unwrap_or(0);
        if amount > per_tx_limit {
            return Err(WalletError::ExceedsPerTxLimit);
        }
        let daily_limit: i128 = s.get(&DataKey::DailyLimit).unwrap_or(0);
        let new_spent = Self::spent_today_inner(env)
            .checked_add(amount)
            .ok_or(WalletError::ExceedsDailyLimit)?;
        if new_spent > daily_limit {
            return Err(WalletError::ExceedsDailyLimit);
        }
        s.set(&DataKey::CurrentDay, &Self::today(env));
        s.set(&DataKey::SpentToday, &new_spent);
        Self::extend_instance_ttl(env);
        Ok(())
    }

    fn transfer(env: &Env, to: &Address, amount: i128) {
        let token: Address = env.storage().instance().get(&DataKey::Token).unwrap();
        token::Client::new(env, &token).transfer(
            &env.current_contract_address(),
            &MuxedAddress::from(to.clone()),
            &amount,
        );
    }
}

#[cfg(test)]
mod test;
