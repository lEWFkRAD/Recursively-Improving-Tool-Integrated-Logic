#!/usr/bin/env bash
# Qwen4 3090 soak: N rounds of generation, checking Xids + temps each round.
# Usage: soak.sh [rounds]   (default 20)
set -uo pipefail
ROUNDS="${1:-20}"
LOG=~/modesty-work/qwen4-3090/soak.log
# Count Xids as a single integer; grep -c prints "0" (not "0\n0") when count is 0.
count_xids() { sudo dmesg 2>/dev/null | grep -c "Xid" | head -1; }
XID_BEFORE=$(count_xids)
echo "$(date +%T) soak start rounds=$ROUNDS xid_before=$XID_BEFORE" >> $LOG
for i in $(seq 1 "$ROUNDS"); do
  R=$(curl -sS -m 180 http://127.0.0.1:8094/v1/chat/completions -H "Content-Type: application/json" \
    -d '{"model":"qwen4-35b-a3b","messages":[{"role":"user","content":"Count from 1 to 40, comma separated."}],"max_tokens":400}' 2>&1)
  TOK=$(echo "$R" | python3 -c "import json,sys; d=json.load(sys.stdin); print(d.get('usage',{}).get('completion_tokens','ERR'), d['choices'][0].get('finish_reason','?'))" 2>/dev/null || echo "PARSE_FAIL")
  GPU=$(nvidia-smi --query-gpu=temperature.gpu,power.draw,memory.used,fan.speed --format=csv,noheader,nounits 2>/dev/null)
  XID_NEW=$(count_xids)
  echo "$(date +%T) round=$i tokens/finish=$TOK gpu=$GPU xid_total=$XID_NEW" >> $LOG
  if [ "$XID_NEW" -gt "$XID_BEFORE" ]; then echo "$(date +%T) *** NEW XID DETECTED — stopping soak ***" >> $LOG; break; fi
  sleep 5
done
echo "$(date +%T) soak end" >> $LOG
