#!/bin/bash
# One fuzz target's run in CI (.github/actions/fuzz-target): every input
# of its corpus and seeds replayed; then new inputs for
# SECONDS_PER_TARGET; its rate against its floor when FLOOR is set; and
# with MINIMIZE set, its corpus cut to the inputs that add coverage.
#   bash tools/ci/fuzz-target.sh <target>
# libFuzzer's own -max_total_time counts the replay: as the corpora grew,
# the slow targets replayed for all their time, tried nothing new and
# passed (run 51497673431: pipeline, input, dom_api and others). A target
# that tries nothing new fails here, and both times are said, so that a
# replay that keeps growing shows.
# No process lives long: the address sanitizer's own records grow with
# every input, which in one process took frames to its 2 GB (run
# 51531750823, 54 MB of it the target's). The replay goes in batches, as
# large as leaves each well under the limit; the search in rounds, each
# from the seeds and a random part of the corpus. An input that takes the
# limit by itself fails as ever; the most any process took is said, with
# a warning from three quarters of the limit.
# TRIPLE, FEATURE, SECONDS_PER_TARGET and LIMIT (the seconds that end a
# run that is stuck, its replay in them) are the job's. Says ok=true or
# ok=false to GITHUB_OUTPUT, for the steps after, and a line to the job's
# summary.
set -uo pipefail
target=$1
log=fuzz-$target.log
rss=2048
# The new inputs' seconds in one round (ROUND for the test), and those its corpus may load in.
round=${ROUND:-300}
load=60
# The random order, the same for the same run.
draw=${GITHUB_RUN_ID:-0}
# A page nested to the parser's cap needs about 17 MiB of stack under the
# address sanitizer (engine::STACK_SIZE): more than the main thread's 8.
ulimit -s 65536 2>/dev/null
corpus=fuzz/corpus/$target
seeds=fuzz/seeds/$target
mkdir -p "$corpus" "$seeds"
# Beside the corpus, whose files are linked into it.
work=$(mktemp -d fuzz/work.XXXXXX)
trap 'rm -rf "$work"' EXIT
build=(--target "$TRIPLE" ${FEATURE:+--features "$FEATURE"})
# An input is a failure past 30 s (-timeout): the slowest a green run's
# targets took under the address sanitizer was 12 s.
limits=(-max_len=4096 -timeout=30)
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
began=$SECONDS
peak=0 # the most memory a process took, in MB
ran=0  # the inputs run, by all of them
busy=0 # and libFuzzer's seconds for them
# The first number, or the last, of the log's last text like $1.
number() {
  local end=head
  [ "${2:-}" = last ] && end=tail
  grep -oE "$1" "$work/log" | tail -1 | grep -oE '[0-9]+' | $end -1
}
# One process of the target over the directories given, and, with seconds,
# new inputs for as long from the end of its replay: its count of the
# inputs replayed, `replay`, and of all, `all`. Ends the script if it fails.
process() { # <seconds of new inputs, or 0> <directory>...
  local seconds=$1 replayed="" run shown code left
  shift
  # libFuzzer ends where it finds the stop file, looked for between inputs.
  local flags=(-print_final_stats=1 -rss_limit_mb=$rss "${limits[@]}")
  [ "$seconds" = 0 ] && flags+=(-runs=0) || flags+=(-stop_file="$work/stop")
  rm -f "$work/stop"
  : > "$work/log"
  left=$((LIMIT - SECONDS + began))
  timeout $((left > 0 ? left : 1)) cargo fuzz run "${build[@]}" "$target" "$@" -- "${flags[@]}" > "$work/log" 2>&1 &
  run=$!
  tail -n +1 -f --pid=$run "$work/log" &
  shown=$!
  while kill -0 $run 2>/dev/null; do
    if [ -z "$replayed" ]; then
      grep -qE '^#[0-9]+[[:space:]]+INITED' "$work/log" && replayed=$SECONDS
    elif [ "$seconds" != 0 ] && [ $((SECONDS - replayed)) -ge "$seconds" ]; then
      echo stop > "$work/stop"
    fi
    sleep 0.2
  done
  wait $run
  code=$?
  wait $shown 2>/dev/null
  cat "$work/log" >> "$log"
  took=$(number 'peak_rss_mb: +[0-9]+')
  took=${took:-0}
  [ "$took" -le "$peak" ] || peak=$took
  if [ $code = 124 ]; then
    say "**stopped** at $LIMIT s"
  elif [ $code != 0 ]; then
    say "**failed** (exit $code) after $((SECONDS - began)) s, $ran inputs before this process"
  fi
  [ $code = 0 ] || finish false
  all=$(number 'Done [0-9]+ runs')
  replay=$(number '#[0-9]+[[:space:]]+INITED')
  if [ -z "$all" ] || [ -z "$replay" ]; then
    say "**no count** of the inputs run"
    finish false
  fi
  ran=$((ran + all))
  busy=$((busy + $(number 'Done [0-9]+ runs in [0-9]+' last)))
}
# The files listed on standard input, linked into the directory $work/$1.
link() {
  rm -rf "${work:?}/$1"
  mkdir "$work/$1"
  xargs -r -d '\n' cp -l --parents -t "$work/$1"
}
: > "$log"
# Built apart, so that the times said are the inputs'.
timeout "$LIMIT" cargo fuzz build "${build[@]}" "$target" 2>&1 | tee "$log"
if [ "${PIPESTATUS[0]}" != 0 ]; then
  say "**not built**"
  finish false
fi
built=$SECONDS
find "$seeds" "$corpus" -type f -size +0 | sort | shuf --random-source=<(yes "$draw") > "$work/files"
files=$(wc -l < "$work/files")
at=0
batch=500
processes=0
while [ $at -lt "$files" ]; do
  sed -n "$((at + 1)),$((at + batch))p" "$work/files" | link batch
  process 0 "$work/batch"
  processes=$((processes + 1))
  at=$((at + batch))
  if [ $((took * 100)) -lt $((rss * 35)) ]; then
    batch=$((batch * 2))
  elif [ $((took * 100)) -gt $((rss * 60)) ] && [ $batch -gt 50 ]; then
    batch=$((batch / 2))
  fi
done
replayed=$((SECONDS - built))
# What of the corpus a round starts from: no more than a batch, nor than
# loads in its time.
part=$((files * load / (replayed > 0 ? replayed : 1)))
[ $part -le $batch ] || part=$batch
new=0
searched=0
mkdir "$work/found"
while [ $searched -lt "$SECONDS_PER_TARGET" ]; do
  seconds=$((SECONDS_PER_TARGET - searched))
  [ $seconds -le $round ] || seconds=$round
  { find "$seeds" -type f; grep "^$corpus/" "$work/files" |
    shuf -n "$part" --random-source=<(yes "$draw $searched"); } | link start
  process "$seconds" "$work/found" "$work/start"
  processes=$((processes + 1))
  new=$((new + all - replay))
  searched=$((searched + seconds))
done
# The names are the contents' hashes.
find "$work/found" -type f -exec cp -n -t "$corpus" {} +
said="$files inputs replayed in $replayed s, $new new in $searched s; $processes processes, the largest $peak MB"
if [ $((peak * 4)) -ge $((rss * 3)) ]; then
  echo "::warning::fuzz target $target took $peak MB of its $rss"
  said="$said (**near its $rss**)"
fi
if [ $new -lt 1 ]; then
  say "**nothing new tried**: $said"
  finish false
fi
# Its rate over the whole run, replay and all, which is what the floors
# are of.
echo "Done $ran runs in $busy second(s)" >> "$log"
if [ -n "${FLOOR:-}" ] && ! bash fuzz/throughput.sh "$target" "$log" fuzz/throughput-floors.txt; then
  say "**under its floor**, or none to hold it to: $said"
  finish false
fi
if [ -n "${MINIMIZE:-}" ]; then
  count() { find "$corpus" -type f | wc -l; }
  before=$(count)
  left=$((LIMIT - SECONDS + began))
  # What fails here leaves the corpus as it was, and is no failure of the
  # target's. It holds no input to the memory limit, every one having
  # been replayed under it: its processes are long.
  if timeout $((left > 0 ? left : 1)) cargo fuzz cmin "${build[@]}" "$target" "$corpus" -- -rss_limit_mb=$((rss * 4)) "${limits[@]}" > "$log.cmin" 2>&1; then
    said="$said; corpus $before to $(count) files"
  else
    tail -5 "$log.cmin"
    said="$said; its corpus of $before files not minimized"
  fi
fi
say "$said"
finish true
