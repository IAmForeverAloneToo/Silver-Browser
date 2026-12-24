#!/bin/bash
# One fuzz target's run in CI (.github/actions/fuzz-target): its corpus
# and seeds replayed, then SECONDS_PER_TARGET of new inputs, counted from
# the replay's end; its rate against its floor when FLOOR is set; and
# with MINIMIZE set, its corpus cut to the inputs that add coverage.
#   bash tools/ci/fuzz-target.sh <target>
# libFuzzer's own -max_total_time counts the replay: as the corpora grew,
# the slow targets replayed for all their time, tried nothing new and
# passed (run 51497673431: pipeline, input, dom_api and others). A target
# that tries nothing new fails here, and both times are said, so that a
# replay that keeps growing shows.
# TRIPLE, FEATURE, SECONDS_PER_TARGET and LIMIT (what ends a run that is
# stuck, its replay in it) are the job's. Says ok=true or ok=false to
# GITHUB_OUTPUT, for the steps after, and a line to the job's summary.
set -uo pipefail
target=$1
log=fuzz-$target.log
# A page nested to the parser's cap needs about 17 MiB of stack under the
# address sanitizer (engine::STACK_SIZE): more than the main thread's 8.
ulimit -s 65536 2>/dev/null
mkdir -p "fuzz/corpus/$target" "fuzz/seeds/$target"
build=(--target "$TRIPLE" ${FEATURE:+--features "$FEATURE"})
# An input is a failure past 30 s (-timeout): the slowest a green run's
# targets took under the address sanitizer was 12 s.
limits=(-max_len=4096 -rss_limit_mb=2048 -timeout=30)
say() {
  echo "$target: $*"
  [ -z "${GITHUB_STEP_SUMMARY:-}" ] || echo "- \`$target\`: $*" >> "$GITHUB_STEP_SUMMARY"
}
finish() {
  [ -z "${GITHUB_OUTPUT:-}" ] || echo "ok=$1" >> "$GITHUB_OUTPUT"
  [ "$1" = true ] && exit 0
  echo "::error::fuzz target $target failed"
  exit 1
}
# libFuzzer ends where it finds this file, looked for between inputs.
stop=$(mktemp -u)
began=$SECONDS
timeout "$LIMIT" cargo fuzz run "${build[@]}" "$target" "fuzz/corpus/$target" "fuzz/seeds/$target" \
  -- -stop_file="$stop" "${limits[@]}" > "$log" 2>&1 &
run=$!
tail -n +1 -f --pid=$run "$log" &
shown=$!
replayed=""
while kill -0 $run 2>/dev/null; do
  if [ -z "$replayed" ]; then
    grep -qE '^#[0-9]+[[:space:]]+INITED' "$log" && replayed=$SECONDS
  elif [ $((SECONDS - replayed)) -ge "$SECONDS_PER_TARGET" ]; then
    echo stop > "$stop"
  fi
  sleep 0.5
done
wait $run
code=$?
wait $shown 2>/dev/null
rm -f "$stop"
ended=$SECONDS
if [ "$code" = 124 ]; then
  say "**stopped** at $LIMIT"
elif [ "$code" != 0 ]; then
  say "**failed** (exit $code) after $((ended - began)) s"
fi
[ "$code" = 0 ] || finish false
first() { grep -oE "$1" "$log" | tail -1 | grep -oE '[0-9]+' | head -1; }
all=$(first 'Done [0-9]+ runs')
replay=$(first '#[0-9]+[[:space:]]+INITED')
new=$((${all:-0} - ${replay:-0}))
search=$((ended - ${replayed:-$ended}))
said="${replay:-0} inputs replayed in $((ended - began - search)) s, $new new in $search s"
if [ -z "$all" ] || [ -z "$replay" ] || [ "$new" -lt 1 ]; then
  say "**nothing new tried**: $said"
  finish false
fi
# Its rate over the whole run, replay and all, which is what the floors
# are of.
if [ -n "${FLOOR:-}" ] && ! bash fuzz/throughput.sh "$target" "$log" fuzz/throughput-floors.txt; then
  say "**under its floor**, or none to hold it to: $said"
  finish false
fi
if [ -n "${MINIMIZE:-}" ]; then
  count() { find "fuzz/corpus/$target" -type f | wc -l; }
  before=$(count)
  # What fails here leaves the corpus as it was, and is no failure of the
  # target's.
  if timeout "$LIMIT" cargo fuzz cmin "${build[@]}" "$target" "fuzz/corpus/$target" -- "${limits[@]}" > "$log.cmin" 2>&1; then
    said="$said; corpus $before to $(count) files"
  else
    tail -5 "$log.cmin"
    said="$said; its corpus of $before files not minimized"
  fi
fi
say "$said"
finish true
