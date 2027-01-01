#!/bin/bash
# One target's run (tools/ci/fuzz-target.sh) tried with a cargo that only
# says what a run would, and notes what it was given: whether every input
# is replayed once, in batches the size its memory allows, or as many as
# there is time for; and the new inputs have their time; and what fails
# it. CI's fuzz plan runs it, from
# the repository's root.
set -u
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir -p "$dir/bin" "$dir/tools/ci" "$dir/fuzz"
cp tools/ci/fuzz-target.sh tools/ci/fuzz-flags.sh "$dir/tools/ci/"
cp fuzz/throughput.sh "$dir/fuzz/"
mkdir -p "$dir/fuzz/target/x/release"
echo "the program" > "$dir/fuzz/target/x/release/t"
echo 't 10 100' > "$dir/fuzz/throughput-floors.txt"
cat > "$dir/bin/cargo" <<'FAKE'
#!/bin/bash
echo "$*" >> "$CALLS"
# The places below are those of a target with no flags of its own.
[ "$3" != -O ] || set -- "$1" "$2" "${@:4}"
if [ "$2" = cmin ]; then
  [ "$CMIN" != crash ] || { mkdir -p fuzz/artifacts/t; echo bad > fuzz/artifacts/t/crash-1; echo "'x' caused a failure at the previous merge step"; }
  [ "$CMIN" != no ] || { echo "no merge"; exit 1; }
  find "$8" -type f | sort | tail -n +2 | xargs -r rm; exit 0
fi
if [ "$2" = build ]; then
  [ "$RUN" != unbuilt ] || { echo "error: no"; exit 101; }
  sleep "${BUILD:-0}"; exit 0
fi
dirs=()
for arg in "${@:8}"; do [ "$arg" = -- ] && break; dirs+=("$arg"); done
given=$(find "${dirs[@]}" -type f | wc -l)
printf '#%s\tINITED cov: 1\n' "$((given + 1))"
kind=search
[[ "$*" == *-runs=0* ]] && kind=replay
[ $kind = search ] || find "${dirs[@]}" -type f -printf '%f\n' >> "$CALLS.replayed"
echo "$given" >> "$CALLS.$kind"
[ $kind = replay ] || find "${dirs[@]}" -type f -printf '%f\n' | sort > "$CALLS.start$(wc -l < "$CALLS.search")"
[ $kind = search ] || sleep "${SLOW:-0}"
[ "$RUN" != "stuck-$kind" ] || exec sleep 30
[ "$RUN" != "crash-$kind" ] || {
  mkdir -p fuzz/artifacts/t; echo bad > fuzz/artifacts/t/crash-1; echo slow > fuzz/artifacts/t/slow-unit-1
  echo "SUMMARY: a crash"; exit 77; }
new=0
if [ $kind = search ]; then
  stop=$(grep -oE 'stop_file=[^ ]+' <<< "$*")
  from=$SECONDS
  until [ -s "${stop#*=}" ]; do sleep 0.1; done
  # Without its time it would have tried nothing.
  [ $((SECONDS - from)) -lt 1 ] || new=$NEW
  echo x > "${dirs[0]}/found$$"
fi
[ "$RUN" = uncounted ] || echo "Done $((given + 1 + new)) runs in ${TOOK:-1} second(s)"
echo "stat::peak_rss_mb:              $PEAK"
[ "$RUN" != late ] || exit 76
FAKE
chmod +x "$dir/bin/cargo"
failed=0
wrong() { echo "WRONG: $*"; failed=1; }
# NAME=value... for the run, then what it is, its exit, and words of its
# summary; the corpus has $FILES files beside a and b, or none with BARE
# set, the seeds $SEEDS beside two. The target is $TARGET, t for none.
try() { # <what> <exit> <in the summary>
  local t=${TARGET:-t}
  rm -rf "$dir/fuzz/corpus" "$dir/fuzz/seeds" "$dir/fuzz/artifacts" "$dir"/calls*
  mkdir -p "$dir/fuzz/corpus/$t" "$dir/fuzz/seeds/$t"
  (cd "$dir/fuzz" && for f in corpus/$t/a corpus/$t/b ${FAILED:-} seeds/$t/s1 seeds/$t/s2; do echo x > $f; done
    [ "${FILES:-0}" = 0 ] || (cd "corpus/$t" && printf 'x\n%.0s' $(seq "$FILES") | split -l 1 -a 4 - f)
    [ "${SEEDS:-0}" = 0 ] || (cd "seeds/$t" && printf 'x\n%.0s' $(seq "$SEEDS") | split -l 1 -a 4 - s)
    [ -z "${BARE:-}" ] || rm corpus/$t/*)
  : > "$dir/out"; : > "$dir/summary"
  (cd "$dir" && PATH="$dir/bin:$PATH" CALLS="$dir/calls" RUN=${RUN:-ok} NEW=${NEW:-1000} \
    PEAK=${PEAK:-300} TOOK=${TOOK:-1} BUILD=${BUILD:-0} CMIN=${CMIN:-ok} FLOOR=${FLOOR:-} MINIMIZE=${MINIMIZE:-} ROUND=${ROUND:-300} \
    SLOW=${SLOW:-0} REPLAY=${REPLAY:-20} FULL=${FULL:-} SHRINK=${SHRINK:-} GITHUB_RUN_ID=${DRAW:-7} \
    TRIPLE=x FEATURE=gpu SECONDS_PER_TARGET=${TIME:-2} LIMIT=${LIMIT:-60} \
    GITHUB_OUTPUT="$dir/out" GITHUB_STEP_SUMMARY="$dir/summary" \
    bash tools/ci/fuzz-target.sh "$t") > "$dir/said" 2>&1
  local code=$? ok=true
  [ "$2" = 0 ] || ok=false
  if [ $code = "$2" ] && [ "$(cat "$dir/out")" = "ok=$ok" ] && grep -qF -- "$3" "$dir/summary"; then
    echo "as it should be: $1"
  else
    wrong "$1: exit $code, $(cat "$dir/out" "$dir/summary"; tail -20 "$dir/said")"
  fi
  [ -z "$(ls -d "$dir"/fuzz/work.* 2>/dev/null)" ] || wrong "$1: its work left behind"
}
sizes() { tr '\n' ' ' < "$dir/calls.$1"; }
FLOOR=yes try "a run that passes" 0 "4 inputs replayed in"
grep -qE ' 1000 new in 2 s; 2 processes, the largest 300 MB$' "$dir/summary" ||
  wrong "what it says: $(cat "$dir/summary")"
sed -E 's/work\.[A-Za-z0-9]+/W/g' "$dir/calls" > "$dir/calls.plain"
grep -qxF "fuzz build --target x --features gpu t" "$dir/calls.plain" || wrong "it was not built first"
for call in "fuzz/W/batch -- -print_final_stats=1 -rss_limit_mb=2048 -max_len=4096 -timeout=30 -runs=0" \
  "fuzz/W/new fuzz/W/start -- -print_final_stats=1 -rss_limit_mb=2048 -max_len=4096 -timeout=30 -stop_file=fuzz/W/stop"; do
  grep -qxF -- "fuzz run --target x --features gpu t $call" "$dir/calls.plain" ||
    wrong "how it was run: $(cat "$dir/calls.plain")"
done
[ "$(find "$dir/fuzz/corpus/t" -name 'found*' | wc -l)" = 1 ] || wrong "what it found is not kept"

FILES=2000 try "a small target's batches grow" 0 "2004 inputs replayed in"
[ "$(sizes replay)" = "500 1000 504 " ] || wrong "its batches: $(sizes replay)"
[ "$(sort "$dir/calls.replayed" | uniq | wc -l) $(wc -l < "$dir/calls.replayed")" = "2004 2004" ] ||
  wrong "not every input replayed once"
FILES=1000 PEAK=1300 try "a large target's shrink" 0 "the largest 1300 MB"
[ "$(sizes replay)" = "500 250 125 62 31 31 5 " ] || wrong "its batches: $(sizes replay)"
[ "$(sizes search)" = "31 " ] || wrong "its search starts from $(sizes search)"
FILES=600 PEAK=1000 try "one between them keep their size" 0 "604 inputs"
[ "$(sizes replay)" = "500 104 " ] || wrong "its batches: $(sizes replay)"
# 35 in a hundred, which twice as many inputs keep under the warning.
FILES=1500 PEAK=716 try "one under 35 hundredths grows" 0 "1504 inputs"
[ "$(sizes replay)" = "500 1000 4 " ] || wrong "its batches: $(sizes replay)"
FILES=1500 PEAK=717 try "one over them does not" 0 "1504 inputs"
[ "$(sizes replay)" = "500 500 500 4 " ] || wrong "its batches: $(sizes replay)"
PEAK=1535 try "a process below three quarters of the limit" 0 "the largest 1535 MB"
grep -q 'near its' "$dir/summary" && wrong "a warning too early"
PEAK=1536 try "one at three quarters" 0 "(**near its 2048**)"
grep -q '^::warning::' "$dir/said" || wrong "no warning"
TIME=5 ROUND=2 try "a long search goes in rounds" 0 "3000 new in 5 s; 4 processes"
[ "$(sizes search)" = "4 5 6 " ] || wrong "a round knows nothing of what those before it found: $(sizes search)"
[ "$(find "$dir/fuzz/corpus/t" -name 'found*' | wc -l)" = 3 ] || wrong "what its rounds found is not kept"
# What they find counts in what one starts from: frames' fourth round of a
# nightly (run 52744770173) had 916 inputs beside its 125, and too little
# memory.
FILES=1000 PEAK=1300 TIME=5 ROUND=2 try "a large target's rounds stay as small" 0 "3000 new in 5 s"
[ "$(sizes search)" = "31 31 31 " ] || wrong "its rounds start from $(sizes search)"
# Its part is half seeds, which are named s, and half the rest, and what
# one has not is the other's; drawn anew each round, and again for a run.
seeds_in() { grep -c '^s' "$dir/calls.start$1"; }
SEEDS=1000 FILES=1000 PEAK=1300 TIME=4 ROUND=2 REPLAY=90 LIMIT=180 try "a target of many seeds starts from no more" 0 "2000 new in 4 s"
[ "$(sizes search) $(seeds_in 1) $(seeds_in 2)" = "31 31  16 16" ] ||
  wrong "its rounds start from $(sizes search), $(seeds_in 1) and $(seeds_in 2) of them seeds"
[ "$(sort "$dir/calls.replayed" | uniq | wc -l) $(wc -l < "$dir/calls.replayed")" = "2004 2004" ] ||
  wrong "not every seed replayed once"
[ "$(comm -12 "$dir/calls.start1" "$dir/calls.start2" | wc -l)" -lt 10 ] || wrong "two rounds start from the same"
cp "$dir/calls.start1" "$dir/first"
SEEDS=1000 FILES=1000 PEAK=1300 try "the same run again" 0 "(order 7)"
cmp -s "$dir/calls.start1" "$dir/first" || wrong "it starts from others"
# A run's first search read again: its inputs, with its seed, and nothing
# where the corpus is another.
AGAIN=3 COUNT=2004 PART=31 SEED=5 SEEDS=1000 FILES=1000 try "a search's start read again" 0 "31 inputs of order 7 read 3 times with seed 5"
[ "$(sizes replay)" = "31 31 31 " ] || wrong "it read $(sizes replay)"
[ "$(sort -u "$dir/calls.replayed")" = "$(cat "$dir/first")" ] || wrong "it read others"
[ "$(grep -c -- ' -seed=5 ' "$dir/calls")" = 3 ] || wrong "not with its seed: $(cat "$dir/calls")"
[ ! -e "$dir/calls.search" ] || wrong "a search after it"
AGAIN=3 COUNT=2003 PART=31 SEED=5 SEEDS=1000 FILES=1000 try "that of another corpus" 1 "**other inputs**: 2004, where that run had 2003"
[ ! -e "$dir/calls.replay" ] || wrong "it read all the same"
RUN=crash-replay AGAIN=3 COUNT=2004 PART=31 SEED=5 SEEDS=1000 FILES=1000 try "one that crashes" 1 "**failed** (exit 77)"
[ "$(sizes replay)" = "31 " ] || wrong "it went on after a crash: $(sizes replay)"
DRAW=8 SEEDS=1000 FILES=1000 PEAK=1300 try "another run" 0 "(order 8)"
[ "$(comm -12 "$dir/calls.start1" "$dir/first" | wc -l)" -lt 10 ] || wrong "it starts from the same"
SEEDS=8 FILES=1000 PEAK=1300 try "fewer seeds than half" 0 "1012 inputs"
[ "$(sizes search) $(seeds_in 1)" = "31  10" ] || wrong "it starts from $(sizes search), $(seeds_in 1) of them seeds"
BARE=yes SEEDS=1000 PEAK=1300 try "no corpus at all" 0 "1002 inputs"
[ "$(sizes search) $(seeds_in 1)" = "31  31" ] || wrong "it starts from $(sizes search), $(seeds_in 1) of them seeds"

RUN=unbuilt try "a target that does not build" 1 "**not built**"
[ ! -e "$dir/calls.replay" ] || wrong "run without a build"
BUILD=4 try "a build is no part of the replay" 0 "4 inputs replayed in"
grep -qE 'replayed in [0-3] s' "$dir/summary" || wrong "its time: $(cat "$dir/summary")"
NEW=0 try "nothing new tried" 1 "**nothing new tried**"
RUN=crash-replay try "a crash in the replay" 1 "**failed** (exit 77)"
[ ! -e "$dir/calls.search" ] || wrong "a search after a crash"
[ "$(ls "$dir/fuzz/corpus/t" | tr '\n' ' ')" = "a b failed-crash-1 " ] || wrong "what failed is not kept: $(ls "$dir/fuzz/corpus/t")"
# What the process that failed was given goes with it, in its order.
kept="$dir/fuzz/artifacts/t"
[ "$(sed 's#.*/##' "$kept/order" | sort | tr '\n' ' ')" = "a b s1 s2 " ] || wrong "the order kept: $(cat "$kept/order")"
[ "$(tar -tzf "$kept/inputs.tgz")" = "$(cat "$kept/order")" ] || wrong "the inputs kept: $(tar -tzf "$kept/inputs.tgz")"
[ "$({ cat "$kept/list"; echo; } | tr , '\n' | tac)" = "$(cat "$kept/order")" ] || wrong "the list kept: $(cat "$kept/list")"
grep -q "SUMMARY: a crash" "$kept/log" || wrong "its log is not kept"
grep -q "^commit-hash: " "$kept/log" || wrong "the compiler is not named"
[ "$(gzip -dc "$kept/program.gz")" = "the program" ] || wrong "the program is not kept"
RUN=crash-search try "a crash in the search" 1 "**failed** (exit 77)"
[ "$(grep -c /start/ "$kept/order")" = 4 ] || wrong "the order kept of a search: $(cat "$kept/order")"
RUN=late try "a failure after its last line" 1 "**failed** (exit 76)"
RUN=uncounted try "a run that says no count" 1 "**no count**"
RUN=stuck-replay LIMIT=4 try "a replay that is stuck" 1 "**stopped** at 4 s"
RUN=stuck-search LIMIT=6 try "a search that is stuck" 1 "**stopped** at 6 s"
NEW=1 FLOOR=yes try "a rate under its floor" 1 "**under its floor**"
# 1010 inputs in the 2 processes' 100 seconds: just over its 10; in 102, under.
TOOK=50 NEW=1000 FLOOR=yes try "a rate at its floor, over all its processes" 0 "1000 new"
TOOK=51 NEW=1000 FLOOR=yes try "and just under it" 1 "**under its floor**"
NEW=1 try "the same rate with no floor to keep" 0 "1 new in"
MINIMIZE=yes try "a corpus cut" 0 "corpus 3 to 1 files, 3 of them looked at"
# Some 500 inputs in 2 s, so that a time of 3 s ends the replay in its
# second process or its third, and a cut has not the time for all.
FILES=4000 SLOW=2 REPLAY=3 try "a replay that has not the time for all" 0 "(**not all**) replayed in"
grep -q '^::warning::fuzz target t replayed [0-9]* of its 4004 inputs' "$dir/said" || wrong "no warning of it"
head -500 "$dir/calls.replayed" | grep -c '^s[12]$' | grep -qx 2 || wrong "the seeds did not go first"
[ -z "$(sort "$dir/calls.replayed" | uniq -d)" ] || wrong "an input replayed twice"
[ "$(sizes search | tr -d ' ')" -gt 0 ] || wrong "no search after it"
grep -qF "(order 7)" "$dir/summary" || wrong "its order is not said"
head -400 "$dir/calls.replayed" | sort > "$dir/first"
FAILED=corpus/t/failed-crash-9 FILES=4000 SLOW=2 REPLAY=3 try "the same draw again" 0 "(order 7)"
head -500 "$dir/calls.replayed" | grep -qx failed-crash-9 || wrong "what failed before did not go first"
[ "$(head -500 "$dir/calls.replayed" | sort | comm -12 - "$dir/first" | wc -l)" -ge 398 ] || wrong "another part of the corpus"
DRAW=8 FILES=4000 SLOW=2 REPLAY=3 try "another draw" 0 "(order 8)"
[ "$(head -500 "$dir/calls.replayed" | sort | comm -12 - "$dir/first" | wc -l)" -lt 200 ] || wrong "the same part of the corpus"
FULL=yes FILES=4000 SLOW=2 REPLAY=3 MINIMIZE=yes try "a nightly's, which must have been" 1 "**its replay did not finish**"
grep -qF "; corpus 4003 to " "$dir/summary" || wrong "its corpus not cut: $(cat "$dir/summary")"
FULL=yes try "a nightly's that was" 0 "4 inputs replayed in"
SHRINK=yes FAILED=corpus/t/failed-crash-9 FILES=700 try "a corpus only shrunk" 0 "corpus 703 to 2 files in"
[ "$(wc -l < "$dir/calls") $(ls "$dir/fuzz/corpus/t" | grep -c failed)" = "2 1" ] || wrong "how: $(cat "$dir/calls")"
SHRINK=yes CMIN=no try "one that could not be" 1 "**not shrunk**, its corpus of 2 files as it was"
SHRINK=yes CMIN=crash try "one with an input that fails" 1 "**an input failed**"
[ -e "$dir/fuzz/corpus/t/failed-crash-1" ] || wrong "it is not kept"
FILES=4000 SLOW=2 REPLAY=3 LIMIT=14 MINIMIZE=yes try "a corpus with no time to cut it all" 0 "corpus 4003 to "
cut=$(grep -oE '[0-9]+ of them' "$dir/summary" | grep -oE '^[0-9]+')
[ "${cut:-0}" -gt 1 ] && [ "$cut" -lt 4003 ] &&
  grep -qF "corpus 4003 to $((4003 - cut + 1)) files" "$dir/summary" || wrong "its cut: $(cat "$dir/summary")"
MINIMIZE=yes CMIN=no try "a corpus that could not be cut" 0 "3 files not minimized"
# The one target with flags of its own has them however it is built, and t,
# above, none; where they cannot be said nothing is built.
MINIMIZE=yes TARGET=fonts try "a target with flags of its own" 0 "4 inputs replayed in"
[ "$(grep -c '^fuzz \(build\|run\|cmin\) -O --target x --features gpu fonts' "$dir/calls") $(wc -l < "$dir/calls")" = "4 4" ] ||
  wrong "its flags: $(cat "$dir/calls")"
echo 'exit 3' > "$dir/tools/ci/fuzz-flags.sh"
try "flags that cannot be said" 1 "**its flags not known**"
[ ! -e "$dir/calls" ] || wrong "built all the same: $(cat "$dir/calls")"
# What fuzz-again.yml is asked for: a target there is, and numbers.
asked() {
  env TARGET=image_decode CORPUS=12 ATTEMPT=1 DRAW=34 COUNT=600 PART=300 SEED=0 AGAIN=20 "$@" \
    bash tools/ci/fuzz-again-asked.sh > "$dir/asked" 2>&1
}
asked || wrong "a right one refused: $(cat "$dir/asked")"
for one in TARGET= TARGET=nosuch TARGET=../fuzz_targets/image_decode 'TARGET=image_decode;id' CORPUS= CORPUS=08 \
  'CORPUS=1/../2' ATTEMPT=-1 'DRAW=$(id)' 'SEED=1 -x' SEED=0x1 $'SEED=1\n2' COUNT=299 PART=1 AGAIN=0 AGAIN=201; do
  asked "$one" && wrong "taken: $one"
done
[ $failed = 0 ] && echo "fuzz-target-test: ok"
exit $failed
