#!/bin/bash
# One target's run (tools/ci/fuzz-target.sh) tried with a cargo that only
# says what a run would, and notes what it was given: whether every input
# is replayed once, in batches the size its memory allows, and the new
# inputs have their time; and what fails it. CI's fuzz plan runs it, from
# the repository's root.
set -u
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir -p "$dir/bin" "$dir/tools/ci" "$dir/fuzz"
cp tools/ci/fuzz-target.sh "$dir/tools/ci/"
cp fuzz/throughput.sh "$dir/fuzz/"
echo 't 10 100' > "$dir/fuzz/throughput-floors.txt"
cat > "$dir/bin/cargo" <<'FAKE'
#!/bin/bash
echo "$*" >> "$CALLS"
if [ "$2" = cmin ]; then
  [ "$CMIN" = ok ] || { echo "no merge"; exit 1; }
  rm fuzz/corpus/t/b; exit 0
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
[ "$RUN" != "stuck-$kind" ] || exec sleep 30
[ "$RUN" != "crash-$kind" ] || { echo "SUMMARY: a crash"; exit 77; }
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
# summary; the corpus has $FILES files beside a and b, the seeds two.
try() { # <what> <exit> <in the summary>
  rm -rf "$dir/fuzz/corpus" "$dir/fuzz/seeds" "$dir"/calls*
  mkdir -p "$dir/fuzz/corpus/t" "$dir/fuzz/seeds/t"
  (cd "$dir/fuzz" && for f in corpus/t/a corpus/t/b seeds/t/s1 seeds/t/s2; do echo x > $f; done
    [ "${FILES:-0}" = 0 ] || (cd corpus/t && printf 'x\n%.0s' $(seq "$FILES") | split -l 1 -a 4 - f))
  : > "$dir/out"; : > "$dir/summary"
  (cd "$dir" && PATH="$dir/bin:$PATH" CALLS="$dir/calls" RUN=${RUN:-ok} NEW=${NEW:-1000} \
    PEAK=${PEAK:-300} TOOK=${TOOK:-1} BUILD=${BUILD:-0} CMIN=${CMIN:-ok} FLOOR=${FLOOR:-} MINIMIZE=${MINIMIZE:-} ROUND=${ROUND:-300} \
    TRIPLE=x FEATURE=gpu SECONDS_PER_TARGET=${TIME:-2} LIMIT=${LIMIT:-60} \
    GITHUB_OUTPUT="$dir/out" GITHUB_STEP_SUMMARY="$dir/summary" \
    bash tools/ci/fuzz-target.sh t) > "$dir/said" 2>&1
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
  "fuzz/W/found fuzz/W/start -- -print_final_stats=1 -rss_limit_mb=2048 -max_len=4096 -timeout=30 -stop_file=fuzz/W/stop"; do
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
[ "$(sizes search)" = "33 " ] || wrong "its search starts from $(sizes search)"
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

RUN=unbuilt try "a target that does not build" 1 "**not built**"
[ ! -e "$dir/calls.replay" ] || wrong "run without a build"
BUILD=4 try "a build is no part of the replay" 0 "4 inputs replayed in"
grep -qE 'replayed in [0-3] s' "$dir/summary" || wrong "its time: $(cat "$dir/summary")"
NEW=0 try "nothing new tried" 1 "**nothing new tried**"
RUN=crash-replay try "a crash in the replay" 1 "**failed** (exit 77)"
[ ! -e "$dir/calls.search" ] || wrong "a search after a crash"
RUN=crash-search try "a crash in the search" 1 "**failed** (exit 77)"
RUN=late try "a failure after its last line" 1 "**failed** (exit 76)"
RUN=uncounted try "a run that says no count" 1 "**no count**"
RUN=stuck-replay LIMIT=4 try "a replay that is stuck" 1 "**stopped** at 4 s"
RUN=stuck-search LIMIT=6 try "a search that is stuck" 1 "**stopped** at 6 s"
NEW=1 FLOOR=yes try "a rate under its floor" 1 "**under its floor**"
# 1010 inputs in the 2 processes' 100 seconds: just over its 10; in 102, under.
TOOK=50 NEW=1000 FLOOR=yes try "a rate at its floor, over all its processes" 0 "1000 new"
TOOK=51 NEW=1000 FLOOR=yes try "and just under it" 1 "**under its floor**"
NEW=1 try "the same rate with no floor to keep" 0 "1 new in"
MINIMIZE=yes try "a corpus cut" 0 "corpus 3 to 2 files"
MINIMIZE=yes CMIN=no try "a corpus that could not be cut" 0 "3 files not minimized"
[ $failed = 0 ] && echo "fuzz-target-test: ok"
exit $failed
