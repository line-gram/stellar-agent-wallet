# Agent Wallet (Soroban)

A contract wallet that lets an AI agent spend — but only inside rules the
owner sets on-chain.

**Problem.** Giving an agent a normal Stellar key means giving it your
whole balance: SEP-41 `approve` is a one-shot total allowance to any
address, and classic multisig thresholds can't express "at most X per
payment, Y per day, only to these payees". If the agent key leaks, the
funds are gone.

**This contract.** The owner (human) and agent (bot) are separate keys.
The agent can only call `pay(to, amount, memo)`, and the contract
enforces, on-chain:

- `to` must be on the owner-managed payee whitelist
- `amount <= per_tx_limit`
- cumulative spend per UTC day `<= daily_limit` (window rolls over
  automatically by ledger timestamp, no keeper needed)
- each payee can have its own daily sub-limit (`set_payee_cap`, error
  #13 when exceeded) inside the global budget
- the agent key can be time-boxed (`set_agent_expiry`; after the
  deadline payments revert with error #14, 0 = never expires)
- spending stops instantly when the owner calls `pause()`

A leaked agent key can therefore never overspend or pay outside the
whitelist. The owner can change limits/whitelist, rotate the agent key
(`set_agent`), pause/unpause, and withdraw at any time (withdrawals are
not subject to agent limits or pause).

## Interface

| Function | Caller | Notes |
|---|---|---|
| `__constructor(owner, agent, token, daily_limit, per_tx_limit)` | deployer | atomic init, no front-runnable `init` |
| `pay(to, amount, memo)` | agent | pause + expiry + whitelist + per-tx + daily + per-payee checks, emits `pay` event |
| `set_daily_limit(amount)` / `set_per_tx_limit(amount)` | owner | |
| `set_payee_cap(payee, cap)` / `payee_cap(payee)` / `payee_spent_today(payee)` | owner / view | per-payee daily sub-limit, 0 removes it |
| `set_agent_expiry(timestamp)` / `agent_expiry()` | owner / view | time-boxed agent session, 0 = never |
| `add_payee(address)` / `remove_payee(address)` / `is_payee(address)` | owner / view | persistent storage, one key per payee |
| `pause()` / `unpause()` / `is_paused()` | owner / view | |
| `set_agent(new_agent)` | owner | key rotation after a leak |
| `propose_owner(new_owner)` / `accept_owner()` / `pending_owner()` | owner / new owner | two-step ownership transfer |
| `withdraw(to, amount)` / `withdraw_all(to)` / `withdraw_token(token, to, amount)` | owner | ignores agent limits and pause; rescue path |
| `bump_ttl(payees)` | anyone | permissionless TTL extension |
| `spent_today()` / `remaining_today()` / `get_config()` | view | lazy day-rollover, saturating remainder |

Storage: config and the daily counter live in instance storage (never
temporary storage, whose TTL expiry would silently unpause or reset the
daily spend); the whitelist is one persistent key per payee so it scales
past the 64 KiB instance-entry cap. Write paths extend TTLs toward
~30 days.

Keepalive: Soroban entries that sit idle past their TTL are archived
and must be restored (a transaction with the restore footprint for
those keys) before they can be read or written again — `bump_ttl()`
only extends entries that are still live, it does not restore archived
ones. Anyone can call `bump_ttl(payees)` permissionlessly; a keeper
should call it at least every ~2 weeks for the instance and each known
payee (the contract does not enumerate payees, so the caller supplies
the list, batched to stay within transaction resource limits). Normal
owner/agent activity also renews the entries it touches.

## Status

Built for **Stellar Hacks: Full Orbit** (submission period from
2026-12-15). Work in progress:

- [x] Contract core + unit tests (35 tests, `cargo test --lib`)
- [x] Deployed to Stellar testnet: `CD66HT6TDJIISFU67MHP3DYUEEIHNKJETRZWLJ2IW73BA4XMBKZ3JPMK` (see DEPLOYMENT.md)
- [x] Live dashboard: https://line-gram.github.io/stellar-agent-wallet/
- [x] Integration test script (`scripts/integration-test.sh`, 16/16 on testnet)
- [x] Demo video: [demo.mp4](demo.mp4) (90s)
- [x] Per-payee caps + agent session expiry, verified live: demo payee
      cap 8 XLM/day, 5 XLM paid, further 4 XLM rejected (#13)
- [ ] `__check_auth` smart-account path for x402 / external SEP-41
      transfers, reusing the same policy kernel as `pay()`

## Build & test

```sh
cargo test --lib         # 35 unit tests (plain `cargo test` hits a doctest issue with cdylib)
stellar contract build   # wasm32v1-none, needs stellar-cli >= 25.2
./scripts/integration-test.sh   # full testnet beat sheet on a fresh instance
```

## License

MIT
