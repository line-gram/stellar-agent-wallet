#!/usr/bin/env bash
# Leash agent demo：模拟一个 AI agent 用 Leash 钱包给自己买 API credits
#
# 场景：agent 发现 credits 不够了，想付一笔钱给 API 服务商（payee）。
# 它手里只有 agent 钥匙（aw-agent），花钱规则全部由链上合约强制：
# 白名单、单笔限额、每日限额、per-payee 子限额、会话过期、owner 暂停。
# 这个脚本演示 agent 付款前的完整决策流程：
#   1. 只读查询链上状态（--send=no 模拟调用，不上链、不花手续费）
#   2. 按剩余额度算出"最多能付多少"，和期望金额取小
#   3. dry-run（默认）：只模拟 pay()，不发送任何交易
#   4. --live：真付款，但金额必须先过本地 guard 上限
#
# 安全边界：
#   - 默认 dry-run，绝不发送交易；真付款必须显式加 --live；
#   - --max-xlm 是本地硬上限（默认 3 XLM），决策金额超过它直接拒绝，
#     哪怕链上额度还够——本地 guard 和链上规则是两道独立的闸；
#   - 只碰 testnet 演示合约，不碰 owner 钥匙。
#
# 用法：
#   bash scripts/agent-demo.sh                  # dry-run，期望付 2 XLM
#   bash scripts/agent-demo.sh --amount-xlm 5   # dry-run，期望付 5 XLM
#   bash scripts/agent-demo.sh --amount-xlm 2 --live   # 真付（testnet）
# 可选环境变量：STELLAR_BIN（stellar CLI 路径）、LEASH_CONTRACT、LEASH_PAYEE

set -u

# ---------- 配置 ----------
STELLAR_BIN="${STELLAR_BIN:-$HOME/workspace/stellar-hacks/stellar}"
NETWORK="testnet"
# 已部署的演示合约（见 DEPLOYMENT.md）
CONTRACT="${LEASH_CONTRACT:-CD66HT6TDJIISFU67MHP3DYUEEIHNKJETRZWLJ2IW73BA4XMBKZ3JPMK}"
# API 服务商收款地址（已在白名单内，per-payee cap 8 XLM/天）
PAYEE="${LEASH_PAYEE:-GBOBLDIUAI3ERIY6VQBQDDAOQ6XJMEM4SBTNJ72CLJHZU2IKBN2EU7K5}"
AGENT_KEY="aw-agent"          # agent 钥匙别名（~/.config/stellar/identity/）
MEMO="api-credits"            # 付款备注，写进链上 pay 事件方便对账
DESIRED_XLM="2"               # 期望购买金额（XLM），--amount-xlm 可改
MAX_XLM="3"                   # 本地 guard 硬上限（XLM），--max-xlm 可改
LIVE=0                        # 0 = dry-run（默认），1 = 真付款

# ---------- 参数解析 ----------
while [ $# -gt 0 ]; do
  case "$1" in
    --live)        LIVE=1; shift ;;
    --amount-xlm)  DESIRED_XLM="$2"; shift 2 ;;
    --max-xlm)     MAX_XLM="$2"; shift 2 ;;
    --memo)        MEMO="$2"; shift 2 ;;
    --payee)       PAYEE="$2"; shift 2 ;;
    --contract)    CONTRACT="$2"; shift 2 ;;
    -h|--help)
      echo "用法: bash scripts/agent-demo.sh [--amount-xlm N] [--max-xlm N] [--memo TEXT] [--live]"
      echo "默认 dry-run（只模拟不发送）；--live 才真付款，且金额不得超过 --max-xlm（默认 3）。"
      exit 0 ;;
    *) echo "未知参数: $1（--help 看用法）" >&2; exit 64 ;;
  esac
done

# ---------- 小工具函数 ----------

# stroops → XLM 人类可读（1 XLM = 10^7 stroops），去掉多余的尾随零
to_xlm() {
  python3 -c "
import sys
v = int(sys.argv[1]) / 10_000_000
print(f'{v:.7f}'.rstrip('0').rstrip('.') or '0')" "$1"
}

# XLM（可带小数）→ stroops 整数；非法输入返回空串
to_stroops() {
  python3 -c "
import sys
from decimal import Decimal, InvalidOperation
try:
    print(int(Decimal(sys.argv[1]) * 10_000_000))
except InvalidOperation:
    pass" "$1"
}

# 只读调用合约视图方法：view <方法> [参数...]
# --send=no 表示只做模拟、返回结果，不签名不上链；输出存全局 OUT，返回码 RC
view() {
  OUT="$("$STELLAR_BIN" contract invoke --id "$CONTRACT" --source "$AGENT_KEY" \
        --network "$NETWORK" --send=no -- "$@" 2>&1)"
  RC=$?
}

# 从只读调用输出里提取一个整数（CLI 把 i128 打印成带引号的字符串，如 "950000000"）
view_int() {
  view "$@"
  if [ "$RC" -ne 0 ]; then
    echo "链上查询失败: $* " >&2; echo "$OUT" | head -5 >&2; exit 1
  fi
  echo "$OUT" | tr -d '"[:space:]'
}

# ---------- 前置检查 ----------
if [ ! -x "$STELLAR_BIN" ]; then
  echo "找不到 stellar CLI: $STELLAR_BIN（可用 STELLAR_BIN 环境变量指定）" >&2
  exit 1
fi
DESIRED="$(to_stroops "$DESIRED_XLM")"
MAX_GUARD="$(to_stroops "$MAX_XLM")"
if [ -z "$DESIRED" ] || [ -z "$MAX_GUARD" ] || [ "$DESIRED" -le 0 ]; then
  echo "金额参数非法: --amount-xlm $DESIRED_XLM / --max-xlm $MAX_XLM" >&2
  exit 64
fi

echo "== Leash agent demo: buying API credits =="
echo "contract : $CONTRACT (testnet)"
echo "payee    : $PAYEE"
echo "mode     : $([ "$LIVE" -eq 1 ] && echo 'LIVE (real testnet payment)' || echo 'dry-run (simulate only, nothing sent)')"
echo

# ---------- 1. 只读查询链上状态 ----------
echo "-- 1. Reading on-chain policy state (read-only) --"
view get_config
[ "$RC" -eq 0 ] || { echo "get_config 失败:" >&2; echo "$OUT" | head -5 >&2; exit 1; }
CONFIG="$OUT"
# get_config 返回 JSON，数字字段是字符串；用 python3 解析避免依赖 jq
read -r DAILY_LIMIT PER_TX_LIMIT SPENT REMAINING PAUSED <<EOF
$(python3 -c "
import json, sys
c = json.loads(sys.argv[1])
print(c['daily_limit'], c['per_tx_limit'], c['spent_today'],
      c['remaining_today'], str(c['paused']).lower())" "$CONFIG")
EOF
PAYEE_CAP="$(view_int payee_cap --payee "$PAYEE")"
PAYEE_SPENT="$(view_int payee_spent_today --payee "$PAYEE")"
view is_payee --payee "$PAYEE"; IS_PAYEE="$(echo "$OUT" | tr -d '[:space:]')"
EXPIRY="$(view_int agent_expiry)"

echo "  paused            : $PAUSED"
echo "  daily limit       : $(to_xlm "$DAILY_LIMIT") XLM (spent $(to_xlm "$SPENT"), remaining $(to_xlm "$REMAINING"))"
echo "  per-tx limit      : $(to_xlm "$PER_TX_LIMIT") XLM"
echo "  payee whitelisted : $IS_PAYEE"
if [ "$PAYEE_CAP" -gt 0 ]; then
  CAP_HEADROOM=$((PAYEE_CAP - PAYEE_SPENT))
  echo "  payee cap         : $(to_xlm "$PAYEE_CAP") XLM/day (spent $(to_xlm "$PAYEE_SPENT"), headroom $(to_xlm "$CAP_HEADROOM"))"
else
  CAP_HEADROOM=""   # cap=0 表示没设子限额，只受全局额度约束
  echo "  payee cap         : none (global budget only)"
fi
echo "  agent expiry      : $([ "$EXPIRY" -eq 0 ] && echo 'never' || echo "$EXPIRY")"
echo

# ---------- 2. 决策：期望金额 vs 各道额度的最小值 ----------
echo "-- 2. Decision --"
# 先过本地 guard：期望金额本身超过硬上限就直接拒绝，连模拟都不做。
# 这是 agent 自己代码里的闸，和链上规则无关——双保险。
if [ "$DESIRED" -gt "$MAX_GUARD" ]; then
  echo "  REFUSED by local guard: desired $(to_xlm "$DESIRED") XLM > --max-xlm $MAX_XLM."
  echo "  Raise --max-xlm explicitly if this purchase is really intended."
  exit 2
fi
# 状态性拒绝：暂停 / 非白名单时链上必拒（错误码 #1 / #2），提前说清楚
if [ "$PAUSED" = "true" ]; then
  echo "  REFUSED: wallet is paused by owner (on-chain pay would revert #1)."
  exit 2
fi
if [ "$IS_PAYEE" != "true" ]; then
  echo "  REFUSED: payee is not whitelisted (on-chain pay would revert #2)."
  exit 2
fi
# 可付上限 = min(单笔限额, 今日剩余, payee cap 余量)；实际付 min(期望, 上限)
CEILING="$PER_TX_LIMIT"
[ "$REMAINING" -lt "$CEILING" ] && CEILING="$REMAINING"
if [ -n "$CAP_HEADROOM" ] && [ "$CAP_HEADROOM" -lt "$CEILING" ]; then
  CEILING="$CAP_HEADROOM"
fi
AMOUNT="$DESIRED"
[ "$CEILING" -lt "$AMOUNT" ] && AMOUNT="$CEILING"
echo "  desired           : $(to_xlm "$DESIRED") XLM"
echo "  on-chain ceiling  : $(to_xlm "$CEILING") XLM (min of per-tx / remaining / payee headroom)"
if [ "$AMOUNT" -le 0 ]; then
  echo "  REFUSED: no headroom left today. Agent must wait for the UTC day to roll over."
  exit 2
fi
if [ "$AMOUNT" -lt "$DESIRED" ]; then
  echo "  PARTIAL: only $(to_xlm "$AMOUNT") XLM fits the policy; buying a smaller credit pack."
else
  echo "  OK: full $(to_xlm "$AMOUNT") XLM fits the policy."
fi
echo

# ---------- 3. 模拟（dry-run 到此为止）或真付款 ----------
if [ "$LIVE" -eq 0 ]; then
  echo "-- 3. Simulating pay() with --send=no (nothing is sent) --"
  view pay --to "$PAYEE" --amount "$AMOUNT" --memo "$MEMO"
  if [ "$RC" -eq 0 ]; then
    echo "  simulation OK: pay($(to_xlm "$AMOUNT") XLM, memo \"$MEMO\") would succeed on-chain."
  else
    echo "  simulation REJECTED (rc=$RC):"
    echo "$OUT" | sed 's/^/    | /' | head -10
    exit 1
  fi
  echo
  echo "Dry-run complete. No transaction sent, spent_today unchanged."
  echo "To really pay on testnet:  bash scripts/agent-demo.sh --amount-xlm $DESIRED_XLM --live"
  exit 0
fi

echo "-- 3. LIVE payment on testnet --"
echo "  paying $(to_xlm "$AMOUNT") XLM to $PAYEE (memo \"$MEMO\") ..."
OUT="$("$STELLAR_BIN" contract invoke --id "$CONTRACT" --source "$AGENT_KEY" \
      --network "$NETWORK" --send=yes -- \
      pay --to "$PAYEE" --amount "$AMOUNT" --memo "$MEMO" 2>&1)"
RC=$?
if [ "$RC" -ne 0 ]; then
  echo "  payment REJECTED (rc=$RC):"
  echo "$OUT" | sed 's/^/    | /' | head -10
  exit 1
fi
echo "  payment sent."
# 付款后复读今日已花，确认记账（也方便和仪表盘对照）
NEW_SPENT="$(view_int spent_today)"
NEW_PAYEE_SPENT="$(view_int payee_spent_today --payee "$PAYEE")"
echo "  spent_today now   : $(to_xlm "$NEW_SPENT") XLM (payee: $(to_xlm "$NEW_PAYEE_SPENT") XLM)"
echo "  dashboard         : https://line-gram.github.io/stellar-agent-wallet/"
