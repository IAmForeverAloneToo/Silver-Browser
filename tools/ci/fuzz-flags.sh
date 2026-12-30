#!/bin/bash
# The flags of cargo-fuzz a target is built with beyond the others', one
# line, empty for all but one: whoever builds a target asks here.
#   bash tools/ci/fuzz-flags.sh <target>
# cargo-fuzz turns debug assertions on in every package, past what
# fuzz/Cargo.toml says of one, unless a target is built with -O. ttf-parser
# has an assertion for systems of 32 bits, which a broken font meets in
# many of its tables though the read after it is checked, so `fonts` could
# get no further. With -O the profile decides, which has every package's
# assertions and overflow checks on but where it names one and says why.
# For `fonts` alone: another target that stops at an assertion has found
# something to mend.
[ -n "${1:-}" ] || { echo "fuzz-flags.sh <target>" >&2; exit 2; }
[ "$1" != fonts ] || echo -O
