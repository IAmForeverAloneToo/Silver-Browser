#!/bin/bash
# What a run of .github/workflows/fuzz-again.yml was asked for: a target
# there is, and numbers. Whatever else was typed ends it here, before any
# of it is used.
#   TARGET=... CORPUS=... ATTEMPT=... DRAW=... COUNT=... PART=... SEED=... AGAIN=... \
#     bash tools/ci/fuzz-again-asked.sh
set -u
no() {
  echo "::error::$1"
  exit 1
}
[[ "${TARGET:-}" =~ ^[a-z][a-z0-9_]{0,40}$ ]] && [ -f "fuzz/fuzz_targets/$TARGET.rs" ] || no "no such fuzz target"
for name in CORPUS ATTEMPT DRAW COUNT PART SEED AGAIN; do
  [[ "${!name:-}" =~ ^(0|[1-9][0-9]{0,14})$ ]] || no "$name is no number"
done
[ "$AGAIN" -ge 1 ] && [ "$AGAIN" -le 200 ] || no "1 to 200 times"
[ "$PART" -ge 2 ] && [ "$PART" -le "$COUNT" ] || no "a search starts from 2 inputs at least, and no more than there are"
echo "$TARGET: $PART of $COUNT inputs, order $DRAW, seed $SEED, $AGAIN times, the corpus of run $CORPUS ($ATTEMPT)"
