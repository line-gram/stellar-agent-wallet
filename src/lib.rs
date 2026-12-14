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
    MuxedAddress, String, Vec,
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
    InvalidAddress = 9,
    InsufficientBalance = 10,
    MemoTooLong = 11,
    NoPendingOwner = 12,
    ExceedsPayeeCap = 13,
    AgentSessionExpired = 14,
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
    PendingOwner,
    Payee(Address),
    // 以下为追加变体（不改变既有变体的 XDR 判别值）：
    /// agent 会话过期时间戳（instance，u64，0 = 永不过期）。
    AgentExpiry,
    /// 单个 payee 的每日上限（persistent，i128，无条目 = 无上限）。
    PayeeCap(Address),
    /// 单个 payee 的当日已花记录（persistent，PayeeSpend）。
    PayeeSpent(Address),
}

/// 某个 payee 在某 UTC 日的累计已花；day 与全局 CurrentDay 一样只单调前进，
/// 时钟回退不会把窗口拉回去清零。
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PayeeSpend {
    pub day: u64,
    pub spent: i128,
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
    /// 部署时校验全部地址并探测 token 合约，避免参数写错把钱包永久锁死。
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
        // owner/agent/token 任一等于合约自身都会让对应功能永久失效。
        let this = env.current_contract_address();
        if owner == this || agent == this || token == this {
            return Err(WalletError::InvalidAddress);
        }
        if daily_limit < 0 || per_tx_limit < 0 || per_tx_limit > daily_limit {
            return Err(WalletError::InvalidLimit);
        }
        // 探测 token 是否为活的 SEP-41 合约：传错地址（如 G 账户）会在此
        // trap，部署整体回滚，而不是等存入资金后才发现取不出。
        let _ = token::Client::new(&env, &token).balance(&this);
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
        // 单笔上限不得超过每日上限，避免配置自相矛盾、报错误导。
        // （set_daily_limit 不受此约束，owner 可临时把每日上限压到 0 熔断。）
        let daily_limit: i128 = env
            .storage()
            .instance()
            .get(&DataKey::DailyLimit)
            .unwrap_or(0);
        if amount < 0 || amount > daily_limit {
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

    /// 加入白名单；拒绝合约自身与 agent 本人，防止 agent 合法给自己付款。
    pub fn add_payee(env: Env, payee: Address) -> Result<(), WalletError> {
        Self::require_owner(&env);
        if payee == env.current_contract_address() || payee == Self::agent(&env) {
            return Err(WalletError::InvalidAddress);
        }
        let key = DataKey::Payee(payee.clone());
        env.storage().persistent().set(&key, &());
        env.storage()
            .persistent()
            .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND_TO);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("payee_add"), payee), ());
        Ok(())
    }

    pub fn remove_payee(env: Env, payee: Address) {
        Self::require_owner(&env);
        // 只删白名单条目，保留 cap 与当日已花：同日 remove 再 add
        // 不能绕过 per-payee 上限；cap 需用 set_payee_cap(payee, 0) 显式清除。
        env.storage()
            .persistent()
            .remove(&DataKey::Payee(payee.clone()));
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("payee_rm"), payee), ());
    }

    /// 设置单个 payee 的每日上限（在全局 daily/per-tx 之外再加一道）。
    /// cap = 0 表示移除该 payee 的专属上限（只受全局额度约束）；
    /// 负数拒绝。可在加入白名单前预设，加入后立即生效。
    pub fn set_payee_cap(env: Env, payee: Address, cap: i128) -> Result<(), WalletError> {
        Self::require_owner(&env);
        if cap < 0 {
            return Err(WalletError::InvalidLimit);
        }
        if payee == env.current_contract_address() || payee == Self::agent(&env) {
            return Err(WalletError::InvalidAddress);
        }
        let key = DataKey::PayeeCap(payee.clone());
        if cap == 0 {
            env.storage().persistent().remove(&key);
        } else {
            env.storage().persistent().set(&key, &cap);
            env.storage()
                .persistent()
                .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND_TO);
        }
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("payee_cap"), payee), cap);
        Ok(())
    }

    /// 设置 agent 会话过期时间戳（Unix 秒）：到达该时刻起 pay() 一律拒绝，
    /// 直到 owner 重新设置。0 = 永不过期（默认）。轮换 agent 不自动清除，
    /// fail-closed，owner 需显式续期或清零。
    pub fn set_agent_expiry(env: Env, timestamp: u64) {
        Self::require_owner(&env);
        env.storage()
            .instance()
            .set(&DataKey::AgentExpiry, &timestamp);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("agent_exp"),), timestamp);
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
        // 新 agent 不能是合约自身，也不能已在白名单里（防自付）。
        if new_agent == env.current_contract_address()
            || env
                .storage()
                .persistent()
                .has(&DataKey::Payee(new_agent.clone()))
        {
            return Err(WalletError::InvalidAddress);
        }
        env.storage().instance().set(&DataKey::Agent, &new_agent);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("agent_set"), new_agent), ());
        Ok(())
    }

    /// 两步所有权转移第一步：现 owner 提名新 owner（写错地址不会锁死，
    /// 对方不 accept 就不生效，可再次 propose 覆盖）。
    pub fn propose_owner(env: Env, new_owner: Address) -> Result<(), WalletError> {
        Self::require_owner(&env);
        if new_owner == Self::agent(&env) {
            return Err(WalletError::SameOwnerAndAgent);
        }
        if new_owner == env.current_contract_address() {
            return Err(WalletError::InvalidAddress);
        }
        env.storage()
            .instance()
            .set(&DataKey::PendingOwner, &new_owner);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("own_prop"), new_owner), ());
        Ok(())
    }

    /// 两步所有权转移第二步：被提名者亲自签名 accept 后才真正换 owner。
    pub fn accept_owner(env: Env) -> Result<(), WalletError> {
        let pending: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingOwner)
            .ok_or(WalletError::NoPendingOwner)?;
        pending.require_auth();
        if pending == Self::agent(&env) {
            return Err(WalletError::SameOwnerAndAgent);
        }
        let old_owner = Self::owner(&env);
        env.storage().instance().set(&DataKey::Owner, &pending);
        env.storage().instance().remove(&DataKey::PendingOwner);
        Self::extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("own_acc"), pending), old_owner);
        Ok(())
    }

    /// 查看待接受的 owner 提名（无提名时为 None）。
    pub fn pending_owner(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::PendingOwner)
    }

    /// Owner withdraws the main token to any address. Not subject to the
    /// agent limits or pause — the owner always keeps an exit.
    pub fn withdraw(env: Env, to: Address, amount: i128) -> Result<(), WalletError> {
        Self::require_owner(&env);
        let token: Address = env.storage().instance().get(&DataKey::Token).unwrap();
        Self::withdraw_token_inner(&env, &token, &to, amount)
    }

    /// 救援入口：取回误转入本钱包的其他资产（空投、转错的币种等），
    /// 否则非主 token 会被永久锁死。仅 owner 可调用。
    pub fn withdraw_token(
        env: Env,
        token: Address,
        to: Address,
        amount: i128,
    ) -> Result<(), WalletError> {
        Self::require_owner(&env);
        Self::withdraw_token_inner(&env, &token, &to, amount)
    }

    /// 一次性取走主 token 全部余额，避免先查余额再提款的竞态。返回实际金额。
    pub fn withdraw_all(env: Env, to: Address) -> Result<i128, WalletError> {
        Self::require_owner(&env);
        if to == env.current_contract_address() {
            return Err(WalletError::SelfTransferNotAllowed);
        }
        let token: Address = env.storage().instance().get(&DataKey::Token).unwrap();
        let amount = Self::balance_of(&env, &token);
        if amount > 0 {
            Self::transfer_token(&env, &token, &to, amount);
            env.events()
                .publish((symbol_short!("withdraw"), to), (token, amount));
        }
        Self::extend_instance_ttl(&env);
        Ok(amount)
    }

    /// 提款共用逻辑：校验金额/自转/余额后转账，余额不足返回类型化错误
    /// 而不是让 token 合约 trap 出不可解析的宿主错误。
    fn withdraw_token_inner(
        env: &Env,
        token: &Address,
        to: &Address,
        amount: i128,
    ) -> Result<(), WalletError> {
        if amount <= 0 {
            return Err(WalletError::InvalidAmount);
        }
        if *to == env.current_contract_address() {
            return Err(WalletError::SelfTransferNotAllowed);
        }
        if Self::balance_of(env, token) < amount {
            return Err(WalletError::InsufficientBalance);
        }
        Self::transfer_token(env, token, to, amount);
        Self::extend_instance_ttl(env);
        env.events()
            .publish((symbol_short!("withdraw"), to.clone()), (token.clone(), amount));
        Ok(())
    }

    // ---- agent spending ----

    /// Agent payment. Enforces, in order: not paused, agent session not
    /// expired, positive amount, no self-transfer, payee whitelisted,
    /// per-tx limit, daily limit, per-payee daily cap (if set).
    /// The daily window rolls over automatically by ledger timestamp.
    /// 注意：窗口是 UTC 自然日，跨午夜瞬间最坏可花出 2× daily_limit，
    /// 设定额度时应按此最坏情况预留（见审计 M-01，滑动窗口为后续升级）。
    pub fn pay(env: Env, to: Address, amount: i128, memo: String) -> Result<(), WalletError> {
        Self::agent(&env).require_auth();
        // memo 会原样进事件，限制长度防超大事件载荷。
        if memo.len() > 128 {
            return Err(WalletError::MemoTooLong);
        }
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

    /// 查看某 payee 的每日专属上限；0 = 未设置（只受全局额度约束）。
    pub fn payee_cap(env: Env, payee: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::PayeeCap(payee))
            .unwrap_or(0)
    }

    /// 查看某 payee 今日已花（跨 UTC 日懒清零，与全局 spent_today 一致）。
    pub fn payee_spent_today(env: Env, payee: Address) -> i128 {
        Self::payee_spent_today_inner(&env, &payee)
    }

    /// 查看 agent 会话过期时间戳；0 = 永不过期。
    pub fn agent_expiry(env: Env) -> u64 {
        env.storage()
            .instance()
            .get(&DataKey::AgentExpiry)
            .unwrap_or(0)
    }

    pub fn is_paused(env: Env) -> bool {
        // Fail-closed：状态缺失时视为暂停，绝不静默放行。
        env.storage()
            .instance()
            .get(&DataKey::Paused)
            .unwrap_or(true)
    }

    /// 无需授权的 TTL 续命：任何人（keeper/前端）都可延长实例与指定
    /// 白名单条目的存活期，避免闲置钱包或久未付款的 payee 被归档。
    pub fn bump_ttl(env: Env, payees: Vec<Address>) {
        Self::extend_instance_ttl(&env);
        let persistent = env.storage().persistent();
        for payee in payees.iter() {
            // 白名单、cap、当日已花三条 persistent 记录一起续命，
            // 否则 cap 先被归档会静默变成“无上限”。
            for key in [
                DataKey::Payee(payee.clone()),
                DataKey::PayeeCap(payee.clone()),
                DataKey::PayeeSpent(payee),
            ] {
                if persistent.has(&key) {
                    persistent.extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND_TO);
                }
            }
        }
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

    /// 读取某 payee 的当日已花记录（无记录时为 None）。
    fn payee_spend_record(env: &Env, payee: &Address) -> Option<PayeeSpend> {
        env.storage()
            .persistent()
            .get(&DataKey::PayeeSpent(payee.clone()))
    }

    /// 某 payee 今日已花：记录日早于今天视为已跨日清零；时钟回退
    /// （今天早于记录日）不清零，防窗口被拉回去重复花。
    fn payee_spent_today_inner(env: &Env, payee: &Address) -> i128 {
        match Self::payee_spend_record(env, payee) {
            Some(rec) if Self::today(env) <= rec.day => rec.spent,
            _ => 0,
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
        // agent 会话过期后一律拒绝（0 = 永不过期）；到达过期时刻即失效。
        let expiry = Self::agent_expiry(env.clone());
        if expiry != 0 && env.ledger().timestamp() >= expiry {
            return Err(WalletError::AgentSessionExpired);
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
        // per-payee 每日上限（0 = 未设置）：与全局额度同时生效，取更严者。
        let payee_cap: i128 = env
            .storage()
            .persistent()
            .get(&DataKey::PayeeCap(to.clone()))
            .unwrap_or(0);
        let new_payee_spent = Self::payee_spent_today_inner(env, to)
            .checked_add(amount)
            .ok_or(WalletError::ExceedsPayeeCap)?;
        if payee_cap > 0 && new_payee_spent > payee_cap {
            return Err(WalletError::ExceedsPayeeCap);
        }
        // 余额不足返回类型化错误，避免 token 合约 trap 的不透明报错，
        // 且在记账前拦截，spent 不会被污染。
        let token: Address = s.get(&DataKey::Token).unwrap();
        if Self::balance_of(env, &token) < amount {
            return Err(WalletError::InsufficientBalance);
        }
        // CurrentDay 只单调前进：时钟异常回退时不把窗口拉回去，
        // 否则时钟恢复后会误判跨日、提前清零当日已花。
        let today = Self::today(env);
        let current_day: u64 = s.get(&DataKey::CurrentDay).unwrap_or(0);
        if today > current_day {
            s.set(&DataKey::CurrentDay, &today);
        }
        s.set(&DataKey::SpentToday, &new_spent);
        // 记录该 payee 当日已花；day 同样只单调前进（时钟回退时保留记录日）。
        let spent_key = DataKey::PayeeSpent(to.clone());
        let record_day = Self::payee_spend_record(env, to)
            .map(|rec| rec.day.max(today))
            .unwrap_or(today);
        env.storage().persistent().set(
            &spent_key,
            &PayeeSpend {
                day: record_day,
                spent: new_payee_spent,
            },
        );
        env.storage()
            .persistent()
            .extend_ttl(&spent_key, TTL_THRESHOLD, TTL_EXTEND_TO);
        // cap 条目一并续 TTL，防止闲置后被归档静默失效。
        let cap_key = DataKey::PayeeCap(to.clone());
        if env.storage().persistent().has(&cap_key) {
            env.storage()
                .persistent()
                .extend_ttl(&cap_key, TTL_THRESHOLD, TTL_EXTEND_TO);
        }
        // 全部校验通过后才续 payee 的 TTL，拒绝的付款不做无用功。
        env.storage()
            .persistent()
            .extend_ttl(&payee_key, TTL_THRESHOLD, TTL_EXTEND_TO);
        Self::extend_instance_ttl(env);
        Ok(())
    }

    /// 查询本钱包在指定 token 上的余额。
    fn balance_of(env: &Env, token: &Address) -> i128 {
        token::Client::new(env, token).balance(&env.current_contract_address())
    }

    fn transfer(env: &Env, to: &Address, amount: i128) {
        let token: Address = env.storage().instance().get(&DataKey::Token).unwrap();
        Self::transfer_token(env, &token, to, amount);
    }

    /// 从本钱包转出指定 token（主 token 与救援提款共用）。
    fn transfer_token(env: &Env, token: &Address, to: &Address, amount: i128) {
        token::Client::new(env, token).transfer(
            &env.current_contract_address(),
            &MuxedAddress::from(to.clone()),
            &amount,
        );
    }
}

#[cfg(test)]
mod test;
