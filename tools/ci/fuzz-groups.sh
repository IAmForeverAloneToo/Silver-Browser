#!/bin/bash
# The fuzz targets' groups (fuzz/groups.txt), checked and given to CI.
#   bash tools/ci/fuzz-groups.sh            checks them, as the gate does
#   bash tools/ci/fuzz-groups.sh groups     then prints a push's matrix
#   bash tools/ci/fuzz-groups.sh single     then prints one job a target
#   bash tools/ci/fuzz-groups.sh single <target>...   and of these alone
# A target in fuzz/fuzz_targets or fuzz/Cargo.toml that no group has, or
# two have, fails, as does a name in a group that is no target, and a
# target with no floor in fuzz/throughput-floors.txt.
# Run from the repository's root.
set -u
export LC_ALL=C
GROUPS_FILE=fuzz/groups.txt
MOST_GROUPS=8 # with the other jobs, under the 20 the account runs at once
MOST_TARGETS=9 # the steps ci.yml's fuzz job has for them
bad=0
wrong() { echo "fuzz-groups: $*" >&2; bad=1; }

files=$(for f in fuzz/fuzz_targets/*.rs; do basename "$f" .rs; done | sort)
# The names and paths of the [[bin]] tables.
bins=$(tr -d '\r' < fuzz/Cargo.toml | awk -F'"' '
  /^\[/ {on = ($0 == "[[bin]]")}
  on && /^name *=/ {print $2}' | sort)
[ -n "$bins" ] || wrong "no targets in fuzz/Cargo.toml"
[ "$files" = "$bins" ] ||
  wrong "fuzz/Cargo.toml and fuzz/fuzz_targets differ:" $(comm -3 <(echo "$files") <(echo "$bins"))
lines=$(tr -d '\r' < "$GROUPS_FILE" | grep -vE '^ *(#|$)')
grouped=$(echo "$lines" | sed 's/^[^:]*://' | tr -s ' ' '\n' | grep . | sort)
for t in $(comm -23 <(echo "$bins") <(echo "$grouped" | uniq)); do
  wrong "$t is in no group of $GROUPS_FILE"
done
for t in $(comm -13 <(echo "$bins") <(echo "$grouped" | uniq)); do
  wrong "$t, in $GROUPS_FILE, is no target"
done
for t in $(echo "$grouped" | uniq -d); do
  wrong "$t is in $GROUPS_FILE twice"
done
for t in $bins; do
  awk -v t="$t" '$1 == t && $2 > 0 {found = 1} END {exit !found}' fuzz/throughput-floors.txt ||
    wrong "$t has no floor in fuzz/throughput-floors.txt"
done
[ "$(echo "$lines" | wc -l)" -le $MOST_GROUPS ] || wrong "more than $MOST_GROUPS groups"

only=" ${*:2} "
for t in $only; do
  grep -qxF -- "$t" <<< "$bins" || wrong "$t, asked for, is no target"
done
jobs="" # the matrix's entries: a line each, or a target each
entry() { # <name> <feature> <target>...
  local name=$1 feature=$2; shift 2
  local list; list=$(printf '"%s",' "$@")
  jobs="$jobs{\"name\":\"$name\",\"feature\":\"$feature\",\"targets\":[${list%,}]},"
}
while IFS= read -r line; do
  feature=""
  case $line in *:*) feature=${line%%:*} line=${line#*:} ;; esac
  read -ra targets <<< "$line"
  n=${#targets[@]}
  [ "$n" -gt 0 ] || { wrong "a group of none"; continue; }
  [ "$n" -le $MOST_TARGETS ] || wrong "more than $MOST_TARGETS targets with ${targets[0]}"
  if [ "${1:-}" = single ]; then
    for t in "${targets[@]}"; do
      if [ $# -gt 1 ] && [[ "$only" != *" $t "* ]]; then continue; fi
      entry "$t" "$feature" "$t"
    done
  elif [ "$n" = 1 ]; then
    entry "${targets[0]}" "$feature" "${targets[0]}"
  else
    entry "${targets[0]} and $((n - 1)) more" "$feature" "${targets[@]}"
  fi
done <<< "$lines"
[ $bad = 0 ] || exit 1
echo "fuzz-groups: $(echo "$bins" | wc -l) targets in $(echo "$lines" | wc -l) groups" >&2
[ -z "${1:-}" ] || echo "{\"include\":[${jobs%,}]}"
