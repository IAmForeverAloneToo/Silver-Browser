#!/bin/bash
# One fuzz target's run in CI (.github/actions/fuzz-target): its seeds
# and its corpus replayed; then new inputs for
# SECONDS_PER_TARGET; its rate against its floor when FLOOR is set; and
# with MINIMIZE set, its corpus cut to the inputs that add coverage.
#   bash tools/ci/fuzz-target.sh <target>
# libFuzzer's own -max_total_time counts the replay: as the corpora grew,
# the slow targets replayed for all their time, tried nothing new and
# passed (run 51497673431: pipeline, input, dom_api and others). A target
# that tries nothing new fails here, and both times are said, so that a
# replay that keeps growing shows. The replay has REPLAY seconds, as all of
# mutation's corpus did not fit in 75 minutes (run 51598918030): the seeds
# go first, then what failed before, then the rest in an order drawn from
# the run's number, which is said. What is left over is said, and is a
# failure with FULL set, as the nightly has it.
# An input that fails goes into the corpus as failed-<its name>, for every
# run after to try until it passes: another draw might leave it out.
# With SHRINK set it only cuts the corpus, with all of LIMIT for it.
# No process lives long: the address sanitizer's own records grow with
# every input, which in one process took frames to its 2 GB (run
# 51531750823, 54 MB of it the target's). The replay goes in batches, as
# large as leaves each well under the limit; the search in rounds, each
# from a part no larger than loads in a minute, half of it drawn from
# the seeds and half from the corpus and what the rounds before it
# found. (Each began with every seed until 2027-01-01: dom_api's six
# rounds read its 2,614 for 76 minutes to search for 30, run
# 52963966495.) An input that takes the limit by itself fails as ever;
# the most any process took is said, with a warning from three quarters
# of the limit. TRIPLE, FEATURE, SECONDS_PER_TARGET and LIMIT (the
# seconds that end a run that is stuck, its replay in them) are the
# job's. Says ok=true or ok=false to GITHUB_OUTPUT, for the steps after,
# and a line to the job's summary.
#
# With AGAIN set it only repeats the reading of a run's first search, that
# many times: the run's number in DRAW, how many inputs it replayed in
# COUNT and that search started from in PART, and libFuzzer's SEED, all of
# which the run's log says (.github/workflows/fuzz-again.yml).
set -uo pipefail
target=$1
log=fuzz-$target.log
rss=2048
# The new inputs' seconds in one round (ROUND for the test), and those its corpus may load in.
round=${ROUND:-300}
load=60
most=${REPLAY:-$((LIMIT / 3))}
# The random order: GITHUB_RUN_ID=<it> gives a run's again.
draw=${DRAW:-${GITHUB_RUN_ID:-0}}
# A page nested to the parser's cap needs about 17 MiB of stack under the
# address sanitizer (engine::STACK_SIZE): more than the main thread's 8.
ulimit -s 65536 2>/dev/null
corpus=fuzz/corpus/$target
seeds=fuzz/seeds/$target
mkdir -p "$corpus" "$seeds"
# Beside the corpus, whose files are linked into it.
work=$(mktemp -d fuzz/work.XXXXXX)
trap 'rm -rf "$work"' EXIT
# An input is a failure past 30 s (-timeout): the slowest a green run's
# targets took under the address sanitizer was 12 s.
limits=(-max_len=4096 -timeout=30)
say() {
  echo "$target: $*"
  [ -z "${GITHUB_STEP_SUMMARY:-}" ] || echo "- \`$target\`: $*" >> "$GITHUB_STEP_SUMMARY"
}
# What failed, into the corpus.
keep() {
  local input
  for input in "fuzz/artifacts/$target"/{crash,leak,oom,timeout}-*; do
    [ ! -f "$input" ] || cp "$input" "$corpus/failed-${input##*/}"
  done
}
# A process that failed may not do so on its input alone. Kept beside the
# input: the files it was given; their names in the order it was given
# them, in `list` as libFuzzer reads one, from its end; its log, which
# names the compiler; and the program, by which a stack's addresses are
# named later. To run it again:
#   <program> -seed=<the one its log says> -seed_inputs=@list ...
trail() { # <directory>...
  local at=fuzz/artifacts/$target built=fuzz/target/$TRIPLE/release/$target
  mkdir -p "$at"
  find "$@" -type f > "$at/order"
  tac "$at/order" | paste -sd, | tr -d '\n' > "$at/list"
  tar -czf "$at/inputs.tgz" --owner=0 --group=0 --numeric-owner --no-recursion -T "$at/order" || say "its inputs not kept"
  { rustc -vV; cat "$work/log"; } > "$at/log"
  [ ! -f "$built" ] || gzip -c "$built" > "$at/program.gz"
}
finish() {
  [ "$1" = true ] || keep
  [ -z "${GITHUB_OUTPUT:-}" ] || echo "ok=$1" >> "$GITHUB_OUTPUT"
  [ "$1" = true ] && exit 0
  echo "::error::fuzz target $target failed"
  exit 1
}
began=$SECONDS
# What this target alone is built with; nothing is built when it cannot be
# said, which an array of its output would not show.
flags=$(bash tools/ci/fuzz-flags.sh "$target") || {
  say "**its flags not known**"
  finish false
}
# The address sanitizer names a stack's functions if it finds this.
if [ -z "${ASAN_SYMBOLIZER_PATH:-}" ]; then
  symbolizer=$(command -v llvm-symbolizer || find /usr/bin -name 'llvm-symbolizer-*' 2>/dev/null | sort -V | tail -1)
  [ -z "$symbolizer" ] && echo "$target: no llvm-symbolizer, a stack has addresses alone" || export ASAN_SYMBOLIZER_PATH=$symbolizer
fi
build=($flags --target "$TRIPLE" ${FEATURE:+--features "$FEATURE"})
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
  [ $code = 0 ] || {
    trail "$@"
    finish false
  }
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
# Cuts the files of $work/chosen, of the corpus, to those that add coverage,
# in at most $1 seconds. What fails here leaves the corpus as it was. The
# processes are long, so their memory limit is not the target's.
cut_corpus() {
  mkdir "$work/cut"
  xargs -r -d '\n' cp -l -t "$work/cut" < "$work/chosen"
  timeout "$1" cargo fuzz cmin "${build[@]}" "$target" "$work/cut" -- -rss_limit_mb=$((rss * 4)) "${limits[@]}" > "$log.cmin" 2>&1 || {
    tail -5 "$log.cmin"
    return 1
  }
  xargs -r -d '\n' rm -f < "$work/chosen"
  find "$work/cut" -type f -exec cp -n -t "$corpus" {} +
}
count() { find "$corpus" -type f | wc -l; }
if [ -n "${SHRINK:-}" ]; then
  # Not what failed before, which a merge drops.
  find "$corpus" -type f ! -name 'failed-*' | sort > "$work/chosen"
  before=$(count)
  if ! cut_corpus $((LIMIT - SECONDS + began)); then
    say "**not shrunk**, its corpus of $before files as it was"
    finish false
  fi
  say "corpus $before to $(count) files in $((SECONDS - built)) s"
  # An input that fails is passed over by a merge, which says so.
  if grep -q 'caused a failure' "$log.cmin"; then
    say "**an input failed**, and is kept"
    finish false
  fi
  finish true
fi
{
  find "$seeds" -type f -size +0 | sort
  find "$corpus" -type f -size +0 -name 'failed-*' | sort
  find "$corpus" -type f -size +0 ! -name 'failed-*' | sort | shuf --random-source=<(yes "$draw")
} > "$work/files"
echo "$target: order $draw"
files=$(wc -l < "$work/files")
at=0
batch=500
processes=0
while [ $at -lt "$files" ] && [ -z "${AGAIN:-}" ]; do
  spent=$((SECONDS - built))
  [ $spent -lt $most ] || break
  # No more than there is time for, at the rate so far.
  if [ $at -gt 0 ] && [ $spent -gt 0 ]; then
    fits=$((at * (most - spent) / spent + 1))
    [ $batch -le $fits ] || batch=$fits
  fi
  sed -n "$((at + 1)),$((at + batch))p" "$work/files" | link batch
  process 0 "$work/batch"
  processes=$((processes + 1))
  at=$((at + batch))
  [ $at -le "$files" ] || at=$files
  if [ $((took * 100)) -lt $((rss * 35)) ]; then
    batch=$((batch * 2))
  elif [ $((took * 100)) -gt $((rss * 60)) ] && [ $batch -gt 50 ]; then
    batch=$((batch / 2))
  fi
done
replayed=$((SECONDS - built))
# What a round starts from: no more than a batch, nor than loads in its
# time, but one of each kind.
part=$((at * load / (replayed > 0 ? replayed : 1)))
[ $part -le $batch ] || part=$batch
[ $part -ge 2 ] || part=2
find "$seeds" -type f -size +0 | sort > "$work/seeds"
# $1 lines of the file $2, drawn by the run's number and the round.
# (shuf's --random-source of one short text over and over, as the replay's
# order has it, draws rounds near each other much the same.)
drawn() {
  # Kept under 2^31, which not every awk takes a seed past.
  awk -v n="$1" -v from=$(((draw * 31 + searched * 7919) % 2147483647)) '
    BEGIN { srand(from); for (i = 0; i < 20; i++) rand() }
    { line[NR] = $0 }
    END {
      for (i = 1; i <= n && i <= NR; i++) {
        at = i + int(rand() * (NR - i + 1))
        print line[at]
        line[at] = line[i]
      }
    }' "$2"
}
# The files of round $searched: half the part from the seeds and half from
# the rest, and what one of them has not, from the other.
start_from() {
  local seeded rested of_seeds of_rest
  { grep "^$corpus/" "$work/files"; find "$work/found" -type f | sort; } > "$work/rest"
  seeded=$(wc -l < "$work/seeds")
  rested=$(wc -l < "$work/rest")
  of_seeds=$(((part + 1) / 2))
  [ $of_seeds -le "$seeded" ] || of_seeds=$seeded
  of_rest=$((part - of_seeds))
  [ $of_rest -le "$rested" ] || of_rest=$rested
  of_seeds=$((part - of_rest))
  drawn "$of_seeds" "$work/seeds"
  drawn "$of_rest" "$work/rest"
}
new=0
searched=0
mkdir "$work/found"
if [ -n "${AGAIN:-}" ]; then
  if [ "$files" != "$COUNT" ]; then
    say "**other inputs**: $files, where that run had $COUNT"
    finish false
  fi
  part=$PART
  start_from | link start
  mkdir "$work/new"
  limits+=(-seed="$SEED")
  for ((time = 1; time <= AGAIN; time++)); do process 0 "$work/new" "$work/start"; done
  say "$PART inputs of order $draw read $AGAIN times with seed $SEED, nothing failed"
  finish true
fi
while [ $searched -lt "$SECONDS_PER_TARGET" ]; do
  seconds=$((SECONDS_PER_TARGET - searched))
  [ $seconds -le $round ] || seconds=$round
  start_from | link start
  mkdir "$work/new"
  process "$seconds" "$work/new" "$work/start"
  # The names are the contents' hashes.
  find "$work/new" -type f -exec mv -n -t "$work/found" {} +
  rm -rf "${work:?}/new"
  processes=$((processes + 1))
  new=$((new + all - replay))
  searched=$((searched + seconds))
done
find "$work/found" -type f -exec cp -n -t "$corpus" {} +
said="$files inputs"
if [ $at -lt "$files" ]; then
  echo "::warning::fuzz target $target replayed $at of its $files inputs in $replayed s"
  said="$at of $files inputs (**not all**)"
fi
said="$said replayed in $replayed s (order $draw), $new new in $searched s; $processes processes, the largest $peak MB"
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
  before=$(count)
  left=$((LIMIT - SECONDS + began))
  [ $left -gt 0 ] || left=1
  # As many as half that time would replay.
  cut=$((at * left / 2 / (replayed > 0 ? replayed : 1) + 1))
  find "$corpus" -type f | sort > "$work/all"
  shuf -n "$cut" --random-source=<(yes "$draw") "$work/all" > "$work/chosen"
  if cut_corpus "$left"; then
    said="$said; corpus $before to $(count) files, $(wc -l < "$work/chosen") of them looked at"
  else
    said="$said; its corpus of $before files not minimized"
  fi
fi
if [ -n "${FULL:-}" ] && [ $at -lt "$files" ]; then
  say "**its replay did not finish**: $said"
  finish false
fi
say "$said"
finish true
