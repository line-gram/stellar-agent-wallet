# Testnet deployment

- Contract: `CD66HT6TDJIISFU67MHP3DYUEEIHNKJETRZWLJ2IW73BA4XMBKZ3JPMK`
- Network: Stellar testnet
- Wasm hash: `e166e3bc13a0902e0f3183e5cccaf6fcb542f003ec4fa84a5e49b15b89bfe6b1`
- Token: native XLM SAC `CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC`
- Owner: `GD23MD3EQPCWYSLYPZSDONMY2NKXOG3ICE2GOAJW2FDXKYUIDLZUQERR`
- Agent: `GCTJ3NSXJN6RAMZTXDFQUTDATKP2MMITQ7WWMPK642CNHPX2L5M3TA44`
- Limits: daily 100 XLM, per-tx 10 XLM
- Explorer: https://lab.stellar.org/r/testnet/contract/CD66HT6TDJIISFU67MHP3DYUEEIHNKJETRZWLJ2IW73BA4XMBKZ3JPMK

Verified live 2026-12-15: funded 500 XLM, payee whitelisted, agent paid
5 XLM (spent_today 5 / remaining 95); 20 XLM payment rejected
(Contract #5 per-tx limit); payment to non-whitelisted address rejected
(Contract #2).

## Redeploy 2026-12-15 (audit-hardened)
- Contract: `CD66HT6TDJIISFU67MHP3DYUEEIHNKJETRZWLJ2IW73BA4XMBKZ3JPMK` (current)
- Previous: `CDOJ7GGUUU5INSU5JE7RFQSQOTUU7K5P5A5MLNUPYCACHREI6SJPLXAF` (superseded)
- Changes: constructor validation, two-step ownership, rescue withdraw,
  bump_ttl, typed InsufficientBalance, memo cap; 27 unit tests.
- Re-verified live: funded 500 XLM, payee whitelisted, agent paid 5 XLM
  (spent 5 / remaining 95), 20 XLM rejected #5, non-whitelist rejected #2.

## Redeploy 2026-12-15 #2 (per-payee caps + agent expiry)
- Contract: `CD66HT6TDJIISFU67MHP3DYUEEIHNKJETRZWLJ2IW73BA4XMBKZ3JPMK` (current)
- Previous: `CB2PWCRFXC6XRQPVUYSWT7GBWMMQBTFCQ5TT7G7EJC3ZFG526WGXLBWP` (superseded)
- Changes: per-payee daily caps (error #13), agent session expiry (#14); 35 unit tests.
- Re-verified live: funded 500 XLM, payee cap set 8 XLM, agent paid 5 XLM
  (spent 5 / payee spent 5 / remaining 95), further 4 XLM rejected #13.
