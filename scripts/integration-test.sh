#!/usr/bin/env bash
# Leash agent-wallet 集成测试（Stellar testnet）
#
# 做什么：用一次性（throwaway）钥匙在 testnet 上部署一个全新的合约实例，
# 然后完整跑一遍演示节拍（beat sheet）并逐项断言：
#   充值 → 加白名单 → agent 正常付款 → 超单笔限额被拒 →
#   非白名单被拒 → owner 暂停后付款被拒 → 解除暂停 → owner 提现。
#
# 安全边界：
#   - 只碰 testnet，绝不碰已部署的正式演示合约（见 DEPLOYMENT.md）；
#   - 钥匙名带时间戳后缀，每次运行都是新账号，互不干扰；
#   - 测试币来自 friendbot，零成本。
#
# 用法：bash scripts/integration-test.sh
# 可选环境变量：STELLAR_BIN（stellar CLI 路径）、SKIP_BUILD=1（跳过 wasm 构建）

set -u

# ---------- 配置 ----------
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"
STELLAR_BIN="${STELLAR_BIN:-$HOME/workspace/stellar-hacks/stellar}"
WASM="$PROJECT_DIR/target/wasm32v1-none/release/agent_wallet.wasm"
NETWORK="testnet"
# testnet 原生 XLM 的 SAC（Stellar Asset Contract）地址
NATIVE_SAC="CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC"
FRIENDBOT="https://friendbot.stellar.org"

# 金额（stroops，1 XLM = 10^7 stroops）
DAILY_LIMIT=1000000000    # 每日限额 100 XLM
PER_TX_LIMIT=100000000    # 单笔限额 10 XLM
FUND_AMOUNT=5000000000    # 给合约充值 500 XLM
PAY_OK=50000000           # 正常付款 5 XLM
PAY_OVER=200000000        # 超限付款 20 XLM（应被拒，错误码 #5）
PAY_SMALL=10000000        # 小额付款 1 XLM（非白名单/暂停场景用）
WITHDRAW=100000000        # owner 提现 10 XLM

# 一次性钥匙名：时间戳 + PID，避免和已有钥匙重名
SUFFIX="$(date +%s)-$$"
OWNER_KEY="leash-it-owner-$SUFFIX"
AGENT_KEY="leash-it-agent-$SUFFIX"
PAYEE_KEY="leash-it-payee-$SUFFIX"

PASS=0
FAIL=0

# ---------- 小工具函数 ----------

# 记录一条通过的断言
pass() { PASS=$((PASS + 1)); echo "  PASS: $1"; }

# 记录一条失败的断言，并把相关输出缩进打印出来方便排查
fail() {
  FAIL=$((FAIL + 1)); echo "  FAIL: $1"
  if [ -n "${2:-}" ]; then echo "$2" | sed 's/^/    | /' | head -20; fi
}

# 调用合约方法：invoke <签名钥匙名> <合约ID> <方法> [参数...]
# 输出合并 stdout+stderr 到全局变量 OUT，返回码存到 RC
invoke() {
  local source="$1" id="$2"; shift 2
  OUT="$("$STELLAR_BIN" contract invoke --id "$id" --source "$source" \
        --network "$NETWORK" -- "$@" 2>&1)"
  RC=$?
}

# 断言一次调用成功（返回码 0）
expect_ok() {
  local label="$1"; shift
  invoke "$@"
  if [ "$RC" -eq 0 ]; then pass "$label"; else fail "$label（期望成功）" "$OUT"; fi
}

# 断言一次调用被合约以指定错误码拒绝，如 expect_reject "超限被拒" 5 ...
expect_reject() {
  local label="$1" code="$2"; shift 2
  invoke "$@"
  if [ "$RC" -ne 0 ] && echo "$OUT" | grep -q "Error(Contract, #$code)"; then
    pass "$label（合约错误码 #$code）"
  else
    fail "$label（期望合约错误码 #$code，实际 RC=$RC）" "$OUT"
  fi
}

# 断言只读查询的返回值包含期望字符串
expect_view() {
  local label="$1" expected="$2"; shift 2
  invoke "$@"
  if [ "$RC" -eq 0 ] && echo "$OUT" | grep -q "$expected"; then
    pass "$label = $expected"
  else
    fail "$label（期望包含 $expected，实际 RC=$RC）" "$OUT"
  fi
}

# 生成一把一次性钥匙并用 friendbot 充值（CLI 自带 --fund 在本机不可用，走 curl）
make_funded_key() {
  local name="$1"
  "$STELLAR_BIN" keys generate "$name" >/dev/null 2>&1
  local addr
  addr="$("$STELLAR_BIN" keys address "$name")"
  local i
  for i in 1 2 3; do
    if curl -s -m 30 "$FRIENDBOT?addr=$addr" | grep -q '"successful": true'; then
      echo "$addr"; return 0
    fi
    sleep 3
  done
  echo "friendbot 充值失败: $name ($addr)" >&2
  return 1
}

# ---------- 前置检查 ----------
echo "== Leash 集成测试（testnet，全新实例）=="
if [ ! -x "$STELLAR_BIN" ]; then
  echo "找不到 stellar CLI: $STELLAR_BIN（可用 STELLAR_BIN 环境变量指定）" >&2
  exit 1
fi

# wasm 不存在时先构建。注意：soroban-sdk 29 拒绝裸 cargo build，
# 必须用 stellar contract build（它会处理 spec shaking 元数据）
if [ "${SKIP_BUILD:-0}" != "1" ] && [ ! -f "$WASM" ]; then
  echo "-- 构建 wasm（stellar contract build）--"
  (cd "$PROJECT_DIR" && PATH="$HOME/.cargo/bin:$PATH" "$STELLAR_BIN" contract build) || exit 1
fi
[ -f "$WASM" ] || { echo "wasm 不存在: $WASM" >&2; exit 1; }

# ---------- 1. 生成一次性账号 ----------
echo "-- 生成一次性账号并领测试币 --"
OWNER="$(make_funded_key "$OWNER_KEY")" || exit 1
AGENT="$(make_funded_key "$AGENT_KEY")" || exit 1
PAYEE="$(make_funded_key "$PAYEE_KEY")" || exit 1
echo "  owner: $OWNER"
echo "  agent: $AGENT"
echo "  payee: $PAYEE"

# ---------- 2. 部署全新合约实例 ----------
echo "-- 部署全新合约（每日 100 XLM / 单笔 10 XLM）--"
CONTRACT="$("$STELLAR_BIN" contract deploy --wasm "$WASM" \
  --source "$OWNER_KEY" --network "$NETWORK" -- \
  --owner "$OWNER" --agent "$AGENT" --token "$NATIVE_SAC" \
  --daily_limit "$DAILY_LIMIT" --per_tx_limit "$PER_TX_LIMIT" 2>/tmp/leash-it-deploy.log)"
if [ -z "$CONTRACT" ]; then
  fail "部署合约" "$(cat /tmp/leash-it-deploy.log)"
  echo "== 结果: $PASS 通过, $FAIL 失败 =="; exit 1
fi
pass "部署合约: $CONTRACT"
echo "  https://lab.stellar.org/r/testnet/contract/$CONTRACT"

# ---------- 3. 给合约充值 500 XLM（经原生 SAC transfer）----------
echo "-- 充值与白名单 --"
expect_ok "owner 给合约充值 500 XLM" \
  "$OWNER_KEY" "$NATIVE_SAC" transfer \
  --from "$OWNER" --to "$CONTRACT" --amount "$FUND_AMOUNT"
expect_ok "owner 把 payee 加入白名单" \
  "$OWNER_KEY" "$CONTRACT" add_payee --payee "$PAYEE"
expect_view "is_payee(payee)" "true" \
  "$OWNER_KEY" "$CONTRACT" is_payee --payee "$PAYEE"

# ---------- 4. agent 正常付款 5 XLM ----------
echo "-- agent 付款节拍 --"
expect_ok "agent 付 5 XLM 给白名单 payee" \
  "$AGENT_KEY" "$CONTRACT" pay --to "$PAYEE" --amount "$PAY_OK" --memo "api-credits"
expect_view "spent_today" "50000000" \
  "$OWNER_KEY" "$CONTRACT" spent_today
expect_view "remaining_today" "950000000" \
  "$OWNER_KEY" "$CONTRACT" remaining_today

# ---------- 5. 超单笔限额 20 XLM 应被拒（错误码 #5）----------
expect_reject "agent 付 20 XLM 超单笔限额被拒" 5 \
  "$AGENT_KEY" "$CONTRACT" pay --to "$PAYEE" --amount "$PAY_OVER" --memo "too-big"

# ---------- 6. 非白名单收款方应被拒（错误码 #2，用 owner 地址冒充陌生人）----------
expect_reject "agent 付给非白名单地址被拒" 2 \
  "$AGENT_KEY" "$CONTRACT" pay --to "$OWNER" --amount "$PAY_SMALL" --memo "not-whitelisted"

# ---------- 7. owner 暂停后付款应被拒（错误码 #1）----------
echo "-- 暂停 / 恢复 / 提现 --"
expect_ok "owner 暂停钱包" "$OWNER_KEY" "$CONTRACT" pause
expect_view "is_paused" "true" "$OWNER_KEY" "$CONTRACT" is_paused
expect_reject "暂停期间 agent 付款被拒" 1 \
  "$AGENT_KEY" "$CONTRACT" pay --to "$PAYEE" --amount "$PAY_SMALL" --memo "while-paused"

# ---------- 8. 解除暂停后恢复付款 ----------
expect_ok "owner 解除暂停" "$OWNER_KEY" "$CONTRACT" unpause
expect_view "is_paused" "false" "$OWNER_KEY" "$CONTRACT" is_paused
expect_ok "恢复后 agent 再付 1 XLM" \
  "$AGENT_KEY" "$CONTRACT" pay --to "$PAYEE" --amount "$PAY_SMALL" --memo "resumed"

# ---------- 9. owner 提现（不受 agent 限额/暂停约束）----------
expect_ok "owner 提现 10 XLM" \
  "$OWNER_KEY" "$CONTRACT" withdraw --to "$OWNER" --amount "$WITHDRAW"

# ---------- 汇总 ----------
echo "== 结果: $PASS 通过, $FAIL 失败 =="
echo "合约: $CONTRACT（一次性实例，钥匙 $OWNER_KEY / $AGENT_KEY / $PAYEE_KEY 留在 ~/.config/stellar/identity/）"
[ "$FAIL" -eq 0 ]
