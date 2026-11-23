#!/usr/bin/env bash
# Interleaved A/B benchmark of two builds of the scanner benchmark
# (crates/scan-core/examples/bench.rs). Usage:
#
#   scripts/bench-ab.sh BASE_BIN CAND_BIN PATH ROUNDS [--rescan] [--threads N] [--post]
#
# Each round runs both binaries once, alternating which goes first, and waits
# until the machine is quiet before every run: no compiler or headless browser
# running and other processes using less than $MAX_CPU percent CPU together
# (default 250, i.e. 2.5 cores), polling every 5 s for at most $MAX_WAIT
# seconds (default 900). The load average is logged but not used to decide:
# it still includes the previous benchmark run. With --rescan, a full scan
# made by BASE_BIN is saved once and both binaries rescan with it.
set -euo pipefail

base=$1 cand=$2 path=$3 rounds=$4
shift 4
rescan=0 extra=()
while [ $# -gt 0 ]; do
  case $1 in
    --rescan) rescan=1 ;;
    --threads) extra+=(--threads "$2"); shift ;;
    --post) extra+=(--post) ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
max_cpu=${MAX_CPU:-250}
max_wait=${MAX_WAIT:-900}

load1() { sysctl -n vm.loadavg 2>/dev/null | awk '{print $2}' || cut -d' ' -f1 /proc/loadavg; }
# CPU percent used by everything except the two binaries under test.
others_cpu() {
  ps -A -o %cpu=,command= | grep -vF -e "$base" -e "$cand" | awk '{ s += $1 } END { print int(s) }'
}
busy() {
  pgrep -l 'cargo|rustc|clippy-driver|chrome-headless|Chrome H' >/dev/null && return 0
  [ "$(others_cpu)" -ge "$max_cpu" ]
}
wait_quiet() {
  local waited=0
  while busy && [ $waited -lt "$max_wait" ]; do
    sleep 5
    waited=$((waited + 5))
  done
  [ $waited -ge "$max_wait" ] && echo "warning: still busy after ${max_wait}s, measuring anyway" >&2
  return 0
}

prev=()
if [ $rescan = 1 ]; then
  saved=$(mktemp -t 2drivescan-ab).2ds
  trap 'rm -f "$saved"' EXIT
  "$base" "$path" --single ${extra[@]+"${extra[@]}"} --save "$saved" >/dev/null
  prev=(--previous "$saved")
fi

log=$(mktemp -t 2drivescan-ab-log)
for ((r = 1; r <= rounds; r++)); do
  if [ $((r % 2)) = 1 ]; then order="A B"; else order="B A"; fi
  for which in $order; do
    bin=$base
    [ "$which" = B ] && bin=$cand
    wait_quiet
    load=$(load1) cpu=$(others_cpu)
    line=$("$bin" "$path" --single ${extra[@]+"${extra[@]}"} ${prev[@]+"${prev[@]}"})
    echo "$which load=$load cpu=$cpu $line" | tee -a "$log"
  done
done

# Values of field $2 for binary $1, sorted.
values() { grep "^$1 " "$log" | tr ' ' '\n' | sed -n "s/^$2=//p" | sort -n; }
median() { awk '{ v[NR] = $1 } END { print v[int((NR + 1) / 2)] }'; }
for which in A B; do
  ms=$(values $which ms)
  printf '%s: median %.0f ms (min %.0f, max %.0f, n=%d), RSS median %s MB, others %s-%s%% CPU\n' "$which" \
    "$(median <<<"$ms")" "$(head -1 <<<"$ms")" "$(tail -1 <<<"$ms")" "$(wc -l <<<"$ms")" \
    "$(values $which rss_mb | median)" "$(values $which cpu | head -1)" "$(values $which cpu | tail -1)"
done
grep -o 'fingerprint=[0-9a-f]*' "$log" | sort -u | wc -l | awk '{ print ($1 == 1 ? "results identical" : "RESULTS DIFFER") }'
rm -f "$log"
