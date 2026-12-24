#!/bin/bash
# One target's run (tools/ci/fuzz-target.sh) tried with a cargo that only
# says what a run would: passing, a replay longer than its time, nothing
# new, crashing, under its floor, stuck, and its corpus cut or not. CI's fuzz plan runs it, from the repository's
# root.
set -u
root=$PWD
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir -p "$dir/bin" "$dir/tools/ci" "$dir/fuzz/corpus/t"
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
[ "$RUN" != stuck ] || exec sleep 30
sleep "$REPLAY"
printf '#40\tINITED cov: 1\n'
[ "$RUN" != crash ] || { echo "SUMMARY: a crash"; exit 77; }
stop=$(grep -oE 'stop_file=[^ ]+' <<< "$*")
from=$SECONDS
until [ -s "${stop#*=}" ]; do sleep 0.2; done
# Without its time it would have tried nothing.
[ $((SECONDS - from)) -ge 2 ] || RUN=40
[ "$RUN" != late ] || { echo "Done 1040 runs in 10 second(s)"; exit 76; }
echo "Done $RUN runs in 10 second(s)"
FAKE
chmod +x "$dir/bin/cargo"
failed=0
try() { # <what> <RUN> <CMIN> <FLOOR> <MINIMIZE> <exit> <ok> <in the summary> <files left>
  : > "$dir/out"; : > "$dir/summary"; : > "$dir/calls"
  touch "$dir/fuzz/corpus/t/a" "$dir/fuzz/corpus/t/b"
  (cd "$dir" && PATH="$dir/bin:$PATH" CALLS="$dir/calls" RUN=$2 CMIN=$3 FLOOR=$4 MINIMIZE=$5 \
    REPLAY=${REPLAY:-0} TRIPLE=x FEATURE=gpu SECONDS_PER_TARGET=3 LIMIT=12s \
    GITHUB_OUTPUT="$dir/out" GITHUB_STEP_SUMMARY="$dir/summary" \
    bash tools/ci/fuzz-target.sh t) > "$dir/said" 2>&1
  local code=$?
  if [ $code = "$6" ] && [ "$(cat "$dir/out")" = "ok=$7" ] && grep -qF -- "$8" "$dir/summary" &&
    [ "$(find "$dir/fuzz/corpus/t" -type f | wc -l)" = "$9" ]; then
    echo "as it should be: $1"
  else
    echo "WRONG: $1: exit $code, $(cat "$dir/out" "$dir/summary" "$dir/said")"; failed=1
  fi
}
try "a run that passes" 1040 ok yes "" 0 true "40 inputs replayed in" 2
grep -qE '1000 new in [3-5] s$' "$dir/summary" ||
  { echo "WRONG: what it says: $(cat "$dir/summary")"; failed=1; }
sed -E 's/-stop_file=[^ ]+/-stop_file=F/' "$dir/calls" |
  grep -qxF -- "fuzz run --target x --features gpu t fuzz/corpus/t fuzz/seeds/t -- -stop_file=F -max_len=4096 -rss_limit_mb=2048 -timeout=30" ||
  { echo "WRONG: how it was run: $(cat "$dir/calls")"; failed=1; }
REPLAY=4 try "a replay longer than its time" 1040 ok yes "" 0 true "1000 new in" 2
grep -qE 'replayed in [4-6] s' "$dir/summary" ||
  { echo "WRONG: how long it replayed: $(cat "$dir/summary")"; failed=1; }
try "nothing new tried" 40 ok "" "" 1 false "**nothing new tried**" 2
try "a crash" crash ok yes "" 1 false "**failed** (exit 77)" 2
try "a failure after its last line" late ok "" "" 1 false "**failed** (exit 76)" 2
try "a rate under its floor" 50 ok yes "" 1 false "**under its floor**" 2
try "the same rate with no floor to keep" 50 ok "" "" 0 true "10 new in" 2
try "a run that is stuck" stuck ok yes "" 1 false "**stopped** at 12s" 2
try "a corpus cut" 1040 ok "" yes 0 true "corpus 2 to 1 files" 1
try "a corpus that could not be cut" 1040 no "" yes 0 true "2 files not minimized" 2
[ $failed = 0 ] && echo "fuzz-target-test: ok"
exit $failed
