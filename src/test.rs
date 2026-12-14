use super::*;
use soroban_sdk::testutils::{Address as _, Ledger as _, MockAuth, MockAuthInvoke};
use soroban_sdk::{token, Address, Env, IntoVal, String, Vec};

const DAILY: i128 = 1_000;
const PER_TX: i128 = 400;

struct Fixture {
    env: Env,
    wallet: AgentWalletClient<'static>,
    token: Address,
    owner: Address,
    agent: Address,
    payee: Address,
    outsider: Address,
}

fn setup() -> Fixture {
    let env = Env::default();
    env.mock_all_auths();
    // Start at a known day boundary + 1h.
    env.ledger().set_timestamp(86_400 * 20_000 + 3_600);

    let owner = Address::generate(&env);
    let agent = Address::generate(&env);
    let payee = Address::generate(&env);
    let outsider = Address::generate(&env);

    let token_admin = Address::generate(&env);
    let token = env
        .register_stellar_asset_contract_v2(token_admin)
        .address();

    let wallet_id = env.register(
        AgentWallet,
        (owner.clone(), agent.clone(), token.clone(), DAILY, PER_TX),
    );
    let wallet = AgentWalletClient::new(&env, &wallet_id);

    // Fund the wallet with 10_000 units.
    token::StellarAssetClient::new(&env, &token).mint(&wallet_id, &10_000);
    wallet.add_payee(&payee);

    Fixture {
        env,
        wallet,
        token,
        owner,
        agent,
        payee,
        outsider,
    }
}

fn balance(f: &Fixture, who: &Address) -> i128 {
    token::Client::new(&f.env, &f.token).balance(who)
}

fn memo(f: &Fixture) -> String {
    String::from_str(&f.env, "test")
}

#[test]
fn pay_within_limits_succeeds_and_records_spend() {
    let f = setup();
    f.wallet.pay(&f.payee, &300, &memo(&f));
    assert_eq!(balance(&f, &f.payee), 300);
    assert_eq!(f.wallet.spent_today(), 300);
    assert_eq!(f.wallet.remaining_today(), DAILY - 300);
}

#[test]
fn pay_over_per_tx_limit_reverts() {
    let f = setup();
    let res = f.wallet.try_pay(&f.payee, &(PER_TX + 1), &memo(&f));
    assert_eq!(res, Err(Ok(WalletError::ExceedsPerTxLimit)));
    assert_eq!(f.wallet.spent_today(), 0);
}

#[test]
fn pay_over_daily_limit_reverts() {
    let f = setup();
    f.wallet.pay(&f.payee, &400, &memo(&f));
    f.wallet.pay(&f.payee, &400, &memo(&f));
    // 800 spent; another 400 fits per-tx but breaks the daily cap.
    let res = f.wallet.try_pay(&f.payee, &400, &memo(&f));
    assert_eq!(res, Err(Ok(WalletError::ExceedsDailyLimit)));
    assert_eq!(f.wallet.spent_today(), 800);
    // Exactly the remainder still works.
    f.wallet.pay(&f.payee, &200, &memo(&f));
    assert_eq!(f.wallet.remaining_today(), 0);
}

#[test]
fn pay_to_non_whitelisted_reverts() {
    let f = setup();
    let res = f.wallet.try_pay(&f.outsider, &100, &memo(&f));
    assert_eq!(res, Err(Ok(WalletError::PayeeNotWhitelisted)));
}

#[test]
fn removed_payee_can_no_longer_be_paid() {
    let f = setup();
    f.wallet.remove_payee(&f.payee);
    assert!(!f.wallet.is_payee(&f.payee));
    let res = f.wallet.try_pay(&f.payee, &100, &memo(&f));
    assert_eq!(res, Err(Ok(WalletError::PayeeNotWhitelisted)));
}

#[test]
fn paused_wallet_rejects_payments_until_unpaused() {
    let f = setup();
    f.wallet.pause();
    assert!(f.wallet.is_paused());
    let res = f.wallet.try_pay(&f.payee, &100, &memo(&f));
    assert_eq!(res, Err(Ok(WalletError::Paused)));
    f.wallet.unpause();
    f.wallet.pay(&f.payee, &100, &memo(&f));
    assert_eq!(f.wallet.spent_today(), 100);
}

#[test]
fn daily_spend_resets_after_day_rollover() {
    let f = setup();
    f.wallet.pay(&f.payee, &400, &memo(&f));
    f.wallet.pay(&f.payee, &400, &memo(&f));
    f.wallet.pay(&f.payee, &200, &memo(&f));
    assert_eq!(f.wallet.remaining_today(), 0);
    // Jump to the next UTC day: views reset lazily, spending works again.
    f.env.ledger().set_timestamp(86_400 * 20_001 + 60);
    assert_eq!(f.wallet.spent_today(), 0);
    assert_eq!(f.wallet.remaining_today(), DAILY);
    f.wallet.pay(&f.payee, &400, &memo(&f));
    assert_eq!(f.wallet.spent_today(), 400);
}

#[test]
fn invalid_amounts_and_self_transfer_revert() {
    let f = setup();
    assert_eq!(
        f.wallet.try_pay(&f.payee, &0, &memo(&f)),
        Err(Ok(WalletError::InvalidAmount))
    );
    assert_eq!(
        f.wallet.try_pay(&f.payee, &-5, &memo(&f)),
        Err(Ok(WalletError::InvalidAmount))
    );
    let wallet_id = f.wallet.address.clone();
    // 合约自身不能进白名单；即便直接 pay 也被自转检查拦截。
    assert_eq!(
        f.wallet.try_add_payee(&wallet_id),
        Err(Ok(WalletError::InvalidAddress))
    );
    assert_eq!(
        f.wallet.try_pay(&wallet_id, &100, &memo(&f)),
        Err(Ok(WalletError::SelfTransferNotAllowed))
    );
}

#[test]
fn owner_can_lower_limit_below_spent_without_underflow() {
    let f = setup();
    f.wallet.pay(&f.payee, &400, &memo(&f));
    f.wallet.set_daily_limit(&100);
    assert_eq!(f.wallet.remaining_today(), 0);
    let res = f.wallet.try_pay(&f.payee, &1, &memo(&f));
    assert_eq!(res, Err(Ok(WalletError::ExceedsDailyLimit)));
}

#[test]
fn negative_limits_rejected() {
    let f = setup();
    assert_eq!(
        f.wallet.try_set_daily_limit(&-1),
        Err(Ok(WalletError::InvalidLimit))
    );
    assert_eq!(
        f.wallet.try_set_per_tx_limit(&-1),
        Err(Ok(WalletError::InvalidLimit))
    );
}

#[test]
fn withdraw_ignores_agent_limits_and_pause() {
    let f = setup();
    f.wallet.pause();
    f.wallet.withdraw(&f.owner, &5_000);
    assert_eq!(balance(&f, &f.owner), 5_000);
    assert_eq!(f.wallet.spent_today(), 0);
}

#[test]
fn agent_rotation_rejects_owner_and_updates_config() {
    let f = setup();
    assert_eq!(
        f.wallet.try_set_agent(&f.owner),
        Err(Ok(WalletError::SameOwnerAndAgent))
    );
    let new_agent = Address::generate(&f.env);
    f.wallet.set_agent(&new_agent);
    let cfg = f.wallet.get_config();
    assert_eq!(cfg.agent, new_agent);
    assert_eq!(cfg.owner, f.owner);
    assert_eq!(cfg.daily_limit, DAILY);
    assert_eq!(cfg.per_tx_limit, PER_TX);
    assert!(!cfg.paused);
    let _ = f.agent; // original agent replaced
}

#[test]
fn admin_calls_require_auth() {
    let f = setup();
    // Drop all mocked auths: owner-only calls must now fail.
    f.env.mock_auths(&[]);
    assert!(f.wallet.try_set_daily_limit(&10).is_err());
    assert!(f.wallet.try_pause().is_err());
    assert!(f.wallet.try_add_payee(&f.outsider).is_err());
    // Agent payment also requires the agent's auth.
    assert!(f.wallet.try_pay(&f.payee, &100, &memo(&f)).is_err());
}

/// 只 mock 指定签名者对某次调用的授权，用于验证角色分离（谁签才有效）。
fn mock_only(f: &Fixture, signer: &Address, fn_name: &str, args: soroban_sdk::Vec<soroban_sdk::Val>) {
    f.env.mock_auths(&[MockAuth {
        address: signer,
        invoke: &MockAuthInvoke {
            contract: &f.wallet.address,
            fn_name,
            args,
            sub_invokes: &[],
        },
    }]);
}

#[test]
fn pay_exactly_at_per_tx_limit_succeeds() {
    let f = setup();
    f.wallet.pay(&f.payee, &PER_TX, &memo(&f));
    assert_eq!(f.wallet.spent_today(), PER_TX);
}

#[test]
fn role_separation_agent_cannot_admin_owner_cannot_pay() {
    let f = setup();
    let m = memo(&f);
    // agent 签名调用 owner 专属的 withdraw / pause / set_daily_limit：必须失败。
    mock_only(&f, &f.agent, "withdraw", (&f.agent, 100i128).into_val(&f.env));
    assert!(f.wallet.try_withdraw(&f.agent, &100).is_err());
    mock_only(&f, &f.agent, "pause", ().into_val(&f.env));
    assert!(f.wallet.try_pause().is_err());
    mock_only(&f, &f.agent, "set_daily_limit", (10i128,).into_val(&f.env));
    assert!(f.wallet.try_set_daily_limit(&10).is_err());
    // owner 签名调用 agent 专属的 pay：必须失败。
    mock_only(&f, &f.owner, "pay", (&f.payee, 100i128, &m).into_val(&f.env));
    assert!(f.wallet.try_pay(&f.payee, &100, &m).is_err());
    // outsider 签名 pay / withdraw：必须失败。
    mock_only(&f, &f.outsider, "pay", (&f.payee, 100i128, &m).into_val(&f.env));
    assert!(f.wallet.try_pay(&f.payee, &100, &m).is_err());
    mock_only(&f, &f.outsider, "withdraw", (&f.outsider, 100i128).into_val(&f.env));
    assert!(f.wallet.try_withdraw(&f.outsider, &100).is_err());
    // 正确角色签名则成功，且链上记录的授权者正是 owner。
    f.env.mock_all_auths();
    f.wallet.withdraw(&f.owner, &100);
    let auths = f.env.auths();
    assert_eq!(auths[0].0, f.owner);
}

#[test]
fn old_agent_rejected_after_rotation_new_agent_works() {
    let f = setup();
    let m = memo(&f);
    let new_agent = Address::generate(&f.env);
    f.wallet.set_agent(&new_agent);
    // 旧 agent 钥匙已被吊销：签名 pay 必须失败。
    mock_only(&f, &f.agent, "pay", (&f.payee, 100i128, &m).into_val(&f.env));
    assert!(f.wallet.try_pay(&f.payee, &100, &m).is_err());
    // 新 agent 签名 pay 成功。
    mock_only(&f, &new_agent, "pay", (&f.payee, 100i128, &m).into_val(&f.env));
    assert!(f.wallet.try_pay(&f.payee, &100, &m).is_ok());
    assert_eq!(f.wallet.spent_today(), 100);
}

/// 构造参数非法时部署应整体失败（SDK 无 try_register，用 should_panic 验证）。
#[test]
#[should_panic]
fn constructor_rejects_owner_equals_agent() {
    let env = Env::default();
    env.mock_all_auths();
    let owner = Address::generate(&env);
    let admin = Address::generate(&env);
    let token = env.register_stellar_asset_contract_v2(admin).address();
    env.register(AgentWallet, (owner.clone(), owner, token, 1_000i128, 400i128));
}

#[test]
#[should_panic]
fn constructor_rejects_per_tx_above_daily() {
    let env = Env::default();
    env.mock_all_auths();
    let owner = Address::generate(&env);
    let agent = Address::generate(&env);
    let admin = Address::generate(&env);
    let token = env.register_stellar_asset_contract_v2(admin).address();
    env.register(AgentWallet, (owner, agent, token, 100i128, 400i128));
}

#[test]
#[should_panic]
fn constructor_rejects_fake_token_address() {
    let env = Env::default();
    env.mock_all_auths();
    let owner = Address::generate(&env);
    let agent = Address::generate(&env);
    // token 传成普通 G 账户：部署期 balance 探测应 trap，整体回滚。
    let fake_token = Address::generate(&env);
    env.register(AgentWallet, (owner, agent, fake_token, 1_000i128, 400i128));
}

#[test]
fn withdraw_token_rescues_other_assets_and_withdraw_all() {
    let f = setup();
    // 模拟误转入的另一种资产。
    let admin2 = Address::generate(&f.env);
    let other = f.env.register_stellar_asset_contract_v2(admin2).address();
    token::StellarAssetClient::new(&f.env, &other).mint(&f.wallet.address, &777);
    f.wallet.withdraw_token(&other, &f.owner, &777);
    assert_eq!(token::Client::new(&f.env, &other).balance(&f.owner), 777);
    // withdraw_all 一次取走主 token 全部余额。
    let got = f.wallet.withdraw_all(&f.owner);
    assert_eq!(got, 10_000);
    assert_eq!(balance(&f, &f.wallet.address), 0);
    // 余额为 0 时再取返回 0 而不是报错。
    assert_eq!(f.wallet.withdraw_all(&f.owner), 0);
}

#[test]
fn insufficient_balance_is_typed_and_spent_not_recorded() {
    let f = setup();
    assert_eq!(
        f.wallet.try_withdraw(&f.owner, &20_000),
        Err(Ok(WalletError::InsufficientBalance))
    );
    f.wallet.withdraw_all(&f.owner);
    assert_eq!(
        f.wallet.try_pay(&f.payee, &100, &memo(&f)),
        Err(Ok(WalletError::InsufficientBalance))
    );
    assert_eq!(f.wallet.spent_today(), 0);
}

#[test]
fn memo_too_long_rejected() {
    let f = setup();
    let long = String::from_str(&f.env, &"x".repeat(129));
    assert_eq!(
        f.wallet.try_pay(&f.payee, &100, &long),
        Err(Ok(WalletError::MemoTooLong))
    );
}

#[test]
fn agent_cannot_be_payee_and_payee_cannot_become_agent() {
    let f = setup();
    assert_eq!(
        f.wallet.try_add_payee(&f.agent),
        Err(Ok(WalletError::InvalidAddress))
    );
    assert_eq!(
        f.wallet.try_set_agent(&f.payee),
        Err(Ok(WalletError::InvalidAddress))
    );
    assert_eq!(
        f.wallet.try_set_agent(&f.wallet.address),
        Err(Ok(WalletError::InvalidAddress))
    );
}

#[test]
fn two_step_ownership_transfer() {
    let f = setup();
    // 无提名时 accept 报错。
    assert_eq!(f.wallet.try_accept_owner(), Err(Ok(WalletError::NoPendingOwner)));
    let new_owner = Address::generate(&f.env);
    f.wallet.propose_owner(&new_owner);
    assert_eq!(f.wallet.pending_owner(), Some(new_owner.clone()));
    // 只有被提名者签名 accept 才生效。
    mock_only(&f, &f.outsider, "accept_owner", ().into_val(&f.env));
    assert!(f.wallet.try_accept_owner().is_err());
    mock_only(&f, &new_owner, "accept_owner", ().into_val(&f.env));
    assert!(f.wallet.try_accept_owner().is_ok());
    assert_eq!(f.wallet.get_config().owner, new_owner);
    assert_eq!(f.wallet.pending_owner(), None);
    // 旧 owner 已无管理权。
    mock_only(&f, &f.owner, "pause", ().into_val(&f.env));
    assert!(f.wallet.try_pause().is_err());
}

#[test]
fn bump_ttl_is_permissionless() {
    let f = setup();
    f.env.mock_auths(&[]);
    let mut payees = Vec::new(&f.env);
    payees.push_back(f.payee.clone());
    payees.push_back(f.outsider.clone()); // 不存在的条目应被跳过而非报错
    f.wallet.bump_ttl(&payees);
}

#[test]
fn multi_payee_shares_daily_cap_and_pause_preserves_spent() {
    let f = setup();
    let payee_b = Address::generate(&f.env);
    f.wallet.add_payee(&payee_b);
    f.wallet.pay(&f.payee, &400, &memo(&f));
    f.wallet.pay(&payee_b, &400, &memo(&f));
    // 每日上限是全局的，不是每个 payee 各一份。
    assert_eq!(
        f.wallet.try_pay(&payee_b, &300, &memo(&f)),
        Err(Ok(WalletError::ExceedsDailyLimit))
    );
    // pause/unpause 不清零当日已花，防绕过每日上限。
    f.wallet.pause();
    f.wallet.unpause();
    assert_eq!(f.wallet.spent_today(), 800);
}

#[test]
fn set_per_tx_limit_cannot_exceed_daily() {
    let f = setup();
    assert_eq!(
        f.wallet.try_set_per_tx_limit(&(DAILY + 1)),
        Err(Ok(WalletError::InvalidLimit))
    );
    f.wallet.set_per_tx_limit(&DAILY);
    assert_eq!(f.wallet.get_config().per_tx_limit, DAILY);
}

// ---- per-payee cap 与 agent 会话过期（审计建议追加） ----

#[test]
fn payee_cap_enforced_in_addition_to_global_limits() {
    let f = setup();
    // cap 500 < 全局 daily 1000：单笔 400 合规，第二笔 200 超 cap 被拒，
    // 即便全局额度还够。
    f.wallet.set_payee_cap(&f.payee, &500);
    assert_eq!(f.wallet.payee_cap(&f.payee), 500);
    f.wallet.pay(&f.payee, &400, &memo(&f));
    assert_eq!(f.wallet.payee_spent_today(&f.payee), 400);
    assert_eq!(
        f.wallet.try_pay(&f.payee, &200, &memo(&f)),
        Err(Ok(WalletError::ExceedsPayeeCap))
    );
    // 恰好花满 cap 可以，拒绝的付款不记账。
    f.wallet.pay(&f.payee, &100, &memo(&f));
    assert_eq!(f.wallet.payee_spent_today(&f.payee), 500);
    assert_eq!(f.wallet.spent_today(), 500);
    assert_eq!(
        f.wallet.try_pay(&f.payee, &1, &memo(&f)),
        Err(Ok(WalletError::ExceedsPayeeCap))
    );
}

#[test]
fn payee_cap_zero_removes_cap_and_negative_rejected() {
    let f = setup();
    assert_eq!(
        f.wallet.try_set_payee_cap(&f.payee, &-1),
        Err(Ok(WalletError::InvalidLimit))
    );
    f.wallet.set_payee_cap(&f.payee, &100);
    assert_eq!(
        f.wallet.try_pay(&f.payee, &200, &memo(&f)),
        Err(Ok(WalletError::ExceedsPayeeCap))
    );
    // cap 设 0 = 移除专属上限，恢复只受全局额度约束。
    f.wallet.set_payee_cap(&f.payee, &0);
    assert_eq!(f.wallet.payee_cap(&f.payee), 0);
    f.wallet.pay(&f.payee, &400, &memo(&f));
    assert_eq!(f.wallet.payee_spent_today(&f.payee), 400);
}

#[test]
fn payee_caps_are_independent_per_payee() {
    let f = setup();
    let payee_b = Address::generate(&f.env);
    f.wallet.add_payee(&payee_b);
    // 只给 payee 设 cap；payee_b 不受影响，两边已花分别记账。
    f.wallet.set_payee_cap(&f.payee, &300);
    f.wallet.pay(&f.payee, &300, &memo(&f));
    assert_eq!(
        f.wallet.try_pay(&f.payee, &1, &memo(&f)),
        Err(Ok(WalletError::ExceedsPayeeCap))
    );
    f.wallet.pay(&payee_b, &400, &memo(&f));
    assert_eq!(f.wallet.payee_cap(&payee_b), 0);
    assert_eq!(f.wallet.payee_spent_today(&payee_b), 400);
    assert_eq!(f.wallet.payee_spent_today(&f.payee), 300);
    assert_eq!(f.wallet.spent_today(), 700);
}

#[test]
fn payee_spent_resets_after_day_rollover() {
    let f = setup();
    f.wallet.set_payee_cap(&f.payee, &300);
    f.wallet.pay(&f.payee, &300, &memo(&f));
    assert_eq!(
        f.wallet.try_pay(&f.payee, &1, &memo(&f)),
        Err(Ok(WalletError::ExceedsPayeeCap))
    );
    // 跨 UTC 日：per-payee 已花懒清零，cap 重新可用（cap 本身不消失）。
    f.env.ledger().set_timestamp(86_400 * 20_001 + 60);
    assert_eq!(f.wallet.payee_spent_today(&f.payee), 0);
    assert_eq!(f.wallet.payee_cap(&f.payee), 300);
    f.wallet.pay(&f.payee, &300, &memo(&f));
    assert_eq!(f.wallet.payee_spent_today(&f.payee), 300);
}

#[test]
fn remove_and_readd_payee_keeps_cap_and_spent() {
    let f = setup();
    f.wallet.set_payee_cap(&f.payee, &300);
    f.wallet.pay(&f.payee, &300, &memo(&f));
    // 同日 remove 再 add 不能绕过 cap / 清零已花。
    f.wallet.remove_payee(&f.payee);
    f.wallet.add_payee(&f.payee);
    assert_eq!(f.wallet.payee_cap(&f.payee), 300);
    assert_eq!(f.wallet.payee_spent_today(&f.payee), 300);
    assert_eq!(
        f.wallet.try_pay(&f.payee, &1, &memo(&f)),
        Err(Ok(WalletError::ExceedsPayeeCap))
    );
}

#[test]
fn agent_expiry_blocks_pay_after_deadline() {
    let f = setup();
    let now = f.env.ledger().timestamp();
    f.wallet.set_agent_expiry(&(now + 3_600));
    assert_eq!(f.wallet.agent_expiry(), now + 3_600);
    // 过期前可正常付款。
    f.wallet.pay(&f.payee, &100, &memo(&f));
    // 到达过期时刻即失效，返回类型化错误且不记账。
    f.env.ledger().set_timestamp(now + 3_600);
    assert_eq!(
        f.wallet.try_pay(&f.payee, &100, &memo(&f)),
        Err(Ok(WalletError::AgentSessionExpired))
    );
    assert_eq!(f.wallet.spent_today(), 100);
    // owner 续期后恢复。
    f.wallet.set_agent_expiry(&(now + 7_200));
    f.wallet.pay(&f.payee, &100, &memo(&f));
    assert_eq!(f.wallet.spent_today(), 200);
}

#[test]
fn agent_expiry_zero_never_blocks() {
    let f = setup();
    // 默认 0 = 永不过期；显式设 0 同样解除已有过期。
    assert_eq!(f.wallet.agent_expiry(), 0);
    let now = f.env.ledger().timestamp();
    f.wallet.set_agent_expiry(&(now + 60));
    f.env.ledger().set_timestamp(now + 3_600);
    assert_eq!(
        f.wallet.try_pay(&f.payee, &100, &memo(&f)),
        Err(Ok(WalletError::AgentSessionExpired))
    );
    f.wallet.set_agent_expiry(&0);
    assert_eq!(f.wallet.agent_expiry(), 0);
    // 时间再往后跳很久也不拦截。
    f.env.ledger().set_timestamp(now + 86_400 * 365);
    f.wallet.pay(&f.payee, &100, &memo(&f));
    assert_eq!(balance(&f, &f.payee), 100);
}

#[test]
fn non_owner_cannot_set_payee_cap_or_agent_expiry() {
    let f = setup();
    // agent 与 outsider 签名调用 owner 专属的 set_payee_cap / set_agent_expiry 必须失败。
    mock_only(
        &f,
        &f.agent,
        "set_payee_cap",
        (&f.payee, 100i128).into_val(&f.env),
    );
    assert!(f.wallet.try_set_payee_cap(&f.payee, &100).is_err());
    mock_only(
        &f,
        &f.outsider,
        "set_agent_expiry",
        (9_999_999_999u64,).into_val(&f.env),
    );
    assert!(f.wallet.try_set_agent_expiry(&9_999_999_999).is_err());
    // 无任何授权时同样失败，且状态未被改动。
    f.env.mock_auths(&[]);
    assert!(f.wallet.try_set_payee_cap(&f.payee, &100).is_err());
    assert!(f.wallet.try_set_agent_expiry(&1).is_err());
    f.env.mock_all_auths();
    assert_eq!(f.wallet.payee_cap(&f.payee), 0);
    assert_eq!(f.wallet.agent_expiry(), 0);
}
