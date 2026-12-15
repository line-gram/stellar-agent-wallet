<!-- README 片段：把下面整段贴进 README.md 的 Build & test 之后即可 -->
## Agent demo: an AI agent buying API credits

`scripts/agent-demo.sh` simulates the intended user of Leash: an AI
agent that holds only the agent key and needs to pay an API provider
for credits. Before paying, the agent reads the on-chain policy state
(read-only `--send=no` simulations, no fees), computes how much it may
spend — `min(per-tx limit, remaining today, per-payee cap headroom)` —
and only then pays. Two independent gates protect the funds: a local
`--max-xlm` guard in the agent's own code (default 3 XLM, refuses
anything above it) and the contract rules themselves (whitelist,
limits, cap, expiry, pause), which revert on-chain even if the agent
code is buggy or compromised.

Dry-run is the default and sends nothing; `--live` is required for a
real (testnet) payment:

```sh
bash scripts/agent-demo.sh                    # dry-run: desired 2 XLM
bash scripts/agent-demo.sh --amount-xlm 5     # refused by local guard (> 3)
bash scripts/agent-demo.sh --amount-xlm 9 --max-xlm 20
                                              # partial: payee cap headroom is 8
bash scripts/agent-demo.sh --amount-xlm 2 --live   # real testnet payment
```

Example dry-run against the deployed demo contract
(`CD66HT6TDJIISFU67MHP3DYUEEIHNKJETRZWLJ2IW73BA4XMBKZ3JPMK`, daily
100 XLM, per-tx 10 XLM, demo payee cap 8 XLM/day):

```
== Leash agent demo: buying API credits ==
mode     : dry-run (simulate only, nothing sent)

-- 1. Reading on-chain policy state (read-only) --
  paused            : false
  daily limit       : 100 XLM (spent 0, remaining 100)
  per-tx limit      : 10 XLM
  payee whitelisted : true
  payee cap         : 8 XLM/day (spent 0, headroom 8)
  agent expiry      : never

-- 2. Decision --
  desired           : 2 XLM
  on-chain ceiling  : 8 XLM (min of per-tx / remaining / payee headroom)
  OK: full 2 XLM fits the policy.

-- 3. Simulating pay() with --send=no (nothing is sent) --
  simulation OK: pay(2 XLM, memo "api-credits") would succeed on-chain.
```

Options: `--amount-xlm N` (desired purchase), `--max-xlm N` (local
guard ceiling), `--memo TEXT`, `--payee ADDR`, `--contract ID`,
`--live`. Env: `STELLAR_BIN`, `LEASH_CONTRACT`, `LEASH_PAYEE`.
Exit codes: 0 = simulated/paid, 2 = refused by guard or policy state,
64 = bad arguments.
