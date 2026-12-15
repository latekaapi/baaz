#!/usr/bin/env bash
# Two sim Macs on one local relay (`wrangler dev`, workerd, no account):
# each authenticates with its own state dir's identity, and a stand-in phone
# sees each of them online. Exits 0 only if both are.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"   # remote/
repo="$(cd "$here/.." && pwd)"
port="${PORT:-8787}"
relay="ws://127.0.0.1:$port"
work="$(mktemp -d "${TMPDIR:-/tmp}/baaz-two-macs.XXXXXX")"
pids=()
cleanup() {
  for pid in ${pids[@]+"${pids[@]}"}; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

cd "$here"
node scripts/relay-dev-keys.mjs >/dev/null
enroll="$(sed -n 's/^RELAY_ENROLL_SECRET=//p' relay/.dev.vars)"

WRANGLER_SEND_METRICS=false npx wrangler dev --local --ip 127.0.0.1 --port "$port" \
  --config relay/wrangler.toml --persist-to "$work/relay" >"$work/wrangler.log" 2>&1 &
pids+=($!)
for _ in $(seq 1 120); do
  curl -sf "http://127.0.0.1:$port/v1/vapid" >/dev/null 2>&1 && break
  sleep 0.5
done
curl -sf "http://127.0.0.1:$port/v1/vapid" >/dev/null || { echo "relay did not start"; tail -20 "$work/wrangler.log"; exit 1; }

(cd "$repo" && cargo build -q -p baaz-remote-sim)
sim="$(cd "$repo" && cargo metadata --format-version 1 --no-deps | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).target_directory))')/debug/baaz-remote-sim"

# bash 3.2 (macOS): no associative arrays.
new_token() { node -e 'console.log(Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64url"))'; }
start_mac() { # <letter> <token>
  BAAZ_RELAY_ENROLL="$enroll" BAAZ_SIM_PROBE_TOKEN="$2" \
    "$sim" --state "$work/mac-$1" --name "Sim Mac $1" --relay "$relay" >"$work/$1.log" 2>&1 &
  pids+=($!)
}
mac_id() { # <letter>: waits for the sim's "online <mac_id>" line
  for _ in $(seq 1 60); do
    grep -q '^online ' "$work/$1.log" && break
    sleep 0.5
  done
  sed -n 's/^online \([a-z2-7]*\) .*/\1/p' "$work/$1.log"
}
token_a="$(new_token)"
token_b="$(new_token)"
start_mac a "$token_a"
start_mac b "$token_b"
id_a="$(mac_id a)"
id_b="$(mac_id b)"
[ -n "$id_a" ] || { echo "mac a did not come online:"; cat "$work/a.log"; exit 1; }
[ -n "$id_b" ] || { echo "mac b did not come online:"; cat "$work/b.log"; exit 1; }
[ "$id_a" != "$id_b" ] || { echo "both state dirs gave the same Mac id"; exit 1; }
node scripts/probe-phone.mjs "$relay" "$id_a" "$token_a"
node scripts/probe-phone.mjs "$relay" "$id_b" "$token_b"
echo "both online: $id_a $id_b"
