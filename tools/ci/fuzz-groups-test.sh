#!/bin/bash
# The groups' check (tools/ci/fuzz-groups.sh) tried on a copy with each
# fault it is there to catch, a made-up target in no group first; and
# that both matrices hold every target once. CI's fuzz plan and the local
# gate run it, from the repository's root.
set -u
root=$PWD
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
failed=0
fresh() {
  rm -rf "$dir/fuzz" "$dir/tools"
  mkdir -p "$dir/fuzz" "$dir/tools/ci"
  cp -r "$root/fuzz/fuzz_targets" "$root/fuzz/Cargo.toml" "$root/fuzz/groups.txt" \
    "$root/fuzz/throughput-floors.txt" "$dir/fuzz/"
  cp "$root/tools/ci/fuzz-groups.sh" "$dir/tools/ci/"
}
check() { (cd "$dir" && bash tools/ci/fuzz-groups.sh "$@" 2>&1); }
refused() { # <what the check must say> <the fault>
  local said
  if said=$(check); then
    echo "NOT REFUSED: $2"; failed=1
  elif ! grep -qF "$1" <<< "$said"; then
    echo "REFUSED FOR ANOTHER REASON: $2: $said"; failed=1
  else
    echo "refused, as it should be: $2"
  fi
}
made_up() {
  fresh
  echo '// made up' > "$dir/fuzz/fuzz_targets/made_up.rs"
  printf '\n[[bin]]\nname = "made_up"\npath = "fuzz_targets/made_up.rs"\n' >> "$dir/fuzz/Cargo.toml"
  echo 'made_up 1.0 10.0' >> "$dir/fuzz/throughput-floors.txt"
}
fresh
check > /dev/null || { echo "the tree's own groups are refused:"; check; exit 1; }
made_up
refused "made_up is in no group" "a target in no group"
fresh
echo '// made up' > "$dir/fuzz/fuzz_targets/made_up.rs"
refused "differ: made_up" "a file that is no [[bin]]"
made_up
sed -i '$ s/$/ made_up/' "$dir/fuzz/groups.txt"
sed -i '/^made_up /d' "$dir/fuzz/throughput-floors.txt"
refused "made_up has no floor" "a target with no floor"
fresh
sed -i '$ s/$/ html_parse/' "$dir/fuzz/groups.txt"
refused "html_parse is in fuzz/groups.txt twice" "a target in two groups"
fresh
sed -i '$ s/$/ gone/' "$dir/fuzz/groups.txt"
refused "gone, in fuzz/groups.txt, is no target" "a name that is no target"
fresh
sed -i '$ s/$/ a b c d e f g h i/' "$dir/fuzz/groups.txt"
refused "more than 9 targets with" "more targets than ci.yml has steps"
fresh
echo html_parse >> "$dir/fuzz/groups.txt"
refused "more than 8 groups" "a ninth group"
fresh
slots=$(grep -cE '^          target: \$\{\{ matrix\.targets\[' "$root/.github/workflows/ci.yml")
[ "$slots" = 9 ] || { echo "ci.yml has steps for $slots targets, not 9"; failed=1; }
want=$(tr -d '\r' < fuzz/Cargo.toml | grep -c '^\[\[bin\]\]')
for how in groups single; do
  got=$(cd "$dir" && bash tools/ci/fuzz-groups.sh $how 2>/dev/null |
    grep -oE '"targets":\[[^]]*\]' | sed 's/^"targets"://' | grep -oE '"[a-z0-9_]+"' | sort -u | wc -l)
  [ "$got" = "$want" ] || { echo "$how: $got targets of $want"; failed=1; }
done
some=$(cd "$dir" && bash tools/ci/fuzz-groups.sh single webgl_ops mutation 2>/dev/null)
[ "$(grep -oE '"targets":[^}]*' <<< "$some" | sort | tr '\n' ' ')" = '"targets":["mutation"] "targets":["webgl_ops"] ' ] &&
  grep -q '"feature":"gpu","targets":\["webgl_ops"\]' <<< "$some" || { echo "two asked for: $some"; failed=1; }
if (cd "$dir" && bash tools/ci/fuzz-groups.sh single mutation gone > /dev/null 2>&1); then
  echo "NOT REFUSED: one asked for that is no target"; failed=1
fi
[ $failed = 0 ] && echo "fuzz-groups-test: ok"
exit $failed
