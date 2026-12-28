#!/usr/bin/env bash
# Runs in the container: build once, then the repository's own tests next to the scenarios.
set -u
. /etc/os-release; echo "$PRETTY_NAME $(uname -m), $(cargo -V), $(cargo nextest --version | head -1)"
mkdir /work && cp -R /src /work/cachew && cd /work/cachew && git init -q . && git add -A
export CARGO_BUILD_JOBS=4
set -o pipefail; failed=0
cargo test --no-run 2>&1 | tail -4 || exit 1
cargo clippy --all-targets -- -D warnings 2>&1 | grep -vE '^ +(Checking|Compiling)' || failed=1
( REQUIRE_NEXTEST=1 REQUIRE_STRACE=1 cargo test -- --test-threads=3 >/work/suite.log 2>&1; echo "suite exit $?" >>/work/suite.log ) &
PARALLEL=3 tests/ubuntu/scenarios.sh target/debug/cargo-cachew tests/workspace; code=$?
wait; grep -q 'suite exit 0' /work/suite.log || code=1
grep -E "^test .*FAILED|panicked|test result|suite exit|missing" -A3 /work/suite.log
# Alone, because they are long loops.
python3 tests/ubuntu/battle.py target/debug/cargo-cachew tests/workspace "${BATTLE_SECONDS:-60}" ${BATTLE_SEED:-} || code=1
python3 tests/ubuntu/cases.py target/debug/cargo-cachew "${BATTLE_SECONDS:-60}" ${BATTLE_SEED:-} || code=1
[ $code = 0 ] && [ $failed = 0 ] && echo 'EVERYTHING PASSED' || { echo 'SOMETHING FAILED (tests, scenarios or clippy)'; exit 1; }
