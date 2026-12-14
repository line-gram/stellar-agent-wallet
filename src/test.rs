use super::*;
use soroban_sdk::testutils::{Address as _, Ledger as _};
use soroban_sdk::{token, Address, Env, String};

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
    f.wallet.add_payee(&wallet_id);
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
