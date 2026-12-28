#!/usr/bin/env bash
# scenarios.sh <cargo-cachew binary> <tests/workspace> [scenario...]: each scenario gets its own copy
# of the workspace. Also works without Docker. Set PARALLEL to change how many run at once.
set -u
BIN=$(realpath "$1"); TEMPLATE=$(realpath "$2"); shift 2
unset CARGO_TARGET_DIR GITHUB_STEP_SUMMARY
export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 NEXTEST_TEST_THREADS=2 CARGO_TERM_COLOR=never
WORK=$(mktemp -d); trap 'rm -rf "$WORK"' EXIT
N=11
cachew(){ "$BIN" cachew "$@" >out 2>&1; echo $? >code; }
ok(){ local t; [ "$(cat code)" = 0 ] || die "expected success"; for t in "$@"; do grep -qF -- "$t" out || die "missing: $t"; done; }
bad(){ local t; [ "$(cat code)" != 0 ] || die "expected failure"; for t in "$@"; do grep -qF -- "$t" out || die "missing: $t"; done; }
ok_text(){ grep -qF -- "$1" out || die "missing: $1"; }
no(){ ! grep -qF -- "$1" out || die "unexpected: $1"; }
die(){ echo "FAIL $NAME: $1"; tail -40 out; exit 1; }
I="changed: included file:"

s_included(){ cachew run test; ok "0 cached, $N ran, 0 failed"; cachew run test; ok "$N cached, 0 ran"
  echo broken > shared/catalog.json; cachew run test
  bad "run test catalog (${I}shared/catalog.json)" "run test api (${I}" "run test cli (${I}" "$((N-3)) cached, 3 ran"
  ! cargo test -q -p catalog >/dev/null 2>&1 || die "plain cargo must agree"
  echo '{"items":3}' > shared/catalog.json; cachew run test; ok "$N cached"
  echo x > shared/template.txt; cachew run test; bad "run test codegen (${I}shared/template.txt)" "$((N-1)) cached"
  echo template > shared/template.txt
  sed -i.bak 's/, 2)/, 3)/' docs/guide.md; rm docs/guide.md.bak; cachew run test; bad "run test guide (${I}docs/guide.md)"; }
s_dependent_only(){ for t in check clippy build nextest; do echo logo > shared/logo.bin
    cachew run $t -p cli; ok "1 ran"; cachew run $t -p cli; ok "1 cached"
    echo "$t" > shared/logo.bin; cachew run $t -p cli; ok "1 ran" "changed: compiled file:shared/logo.bin"; done; }
s_profiles(){ T=$(rustc -vV | sed -n 's/^host: //p')
  cachew run test -p api -- --release --target "$T"; ok "1 ran"; cachew run test -p api -- --release --target "$T"; ok "1 cached"
  echo '{}' > shared/catalog.json; cachew run test -p api -- --release --target "$T"; ok "1 ran" "${I}shared/catalog.json"; }
s_no_run(){ for t in test nextest; do for i in 1 2; do rm -rf target; cachew run $t -p catalog -- --no-run; ok "0 cached, 1 ran, 0 failed" "--no-run is not cached"
    find target -type f -name 'catalog-*' -perm -u+x | grep -q . || die "no test binary"; done; done; }
s_junit(){ cachew run nextest -- --profile ci; ok "$N ran"; no "JUnit"; grep -q is_valid target/nextest/ci/junit.xml || die "no report"
  cachew run nextest -- --profile ci; ok "$N cached"; [ "$(grep -c '<testcase ' target/nextest/ci/junit.xml)" = 13 ] || die "the report must stay complete"
  rm target/nextest/ci/junit.xml; echo '// x' >> crates/cli/src/main.rs; cachew run nextest -- --profile ci; ok "$((N-1)) cached, 1 ran"
  [ "$(grep -c '<testcase ' target/nextest/ci/junit.xml)" = 13 ] || die "the report must have cached packages"
  cachew run nextest --force -- --profile ci; ok "$N ran"; no "JUnit"; }
s_patterns(){ printf 'inputs = ["shraed/*.json"]\n' > .cachew.toml; cachew run test --dry-run; ok "\`shraed/*.json\` in inputs matches no file"; cachew run check -p leaf-one; ok "1 ran"; no "matches no file"; }
s_runtime(){ cachew run test -p runtime; ok "1 ran"; : > docs/reference.md; cachew run test -p runtime; ok "1 cached"   # still a documented limit
  cachew run test -p runtime --verify; bad "cached success is stale"
  printf 'generated text\n' > docs/reference.md; printf '[packages.runtime]\ninputs = ["../../docs/*.md", "../../reference-data/**/*"]\n' > .cachew.toml
  cachew run test -p runtime; ok "1 ran"; mkdir reference-data; echo bad > reference-data/a.txt; cachew run test -p runtime; bad "reference-data/a.txt (new)"; }
s_sandbox(){ cachew run test --sandbox; bad "../../docs/reference.md" "failed: test runtime (undeclared inputs" "$N ran, 1 failed"
  [ "$(uname)" = Darwin ] || ok_text "../../reference-data/a.txt"
  sed -n '/^\[packages/,/^]/p' out > .cachew.toml; cachew run test --sandbox; ok "$N ran, 0 failed"; cachew run test; ok "$N cached"
  : > docs/reference.md; cachew run test; bad "run test runtime (changed: runtime:input:../../docs/reference.md)" "$((N-1)) cached"; }
s_checkouts(){ cp -R . ../second; cachew run test; ok "$N ran"; cd ../second; cachew run test; ok "$N cached, 0 ran"
  echo broken > shared/catalog.json; cachew run test; bad "$((N-3)) cached, 3 ran"; }
s_old_layout(){ rustup run 1.90.0 cargo -V >/dev/null 2>&1 || { echo "SKIP $NAME: no Rust 1.90"; exit 0; }
  export RUSTUP_TOOLCHAIN=1.90.0; unset CARGO RUSTC; cachew run test check; ok "$((2*N)) ran"; [ -n "$(ls target/debug/deps/catalog-*.d)" ] || die "not the old layout"
  cachew run test check; ok "$((2*N)) cached"; echo '{"b":1}' > shared/catalog.json; echo t2 > shared/logo.bin; cachew run test check; ok "6 ran" "${I}shared/catalog.json"
  echo x > shared/template.txt; cachew run test; bad "run test codegen (${I}shared/template.txt)"; }

one(){ NAME=$1; mkdir -p "$WORK/$1"; cp -R "$TEMPLATE" "$WORK/$1/ws"; cd "$WORK/$1/ws" || exit 1; rm -rf target
  git init -q .; export CACHEW_CACHE_DIR="$WORK/$1/cache"; local began=$SECONDS; "s_$1"; echo "PASS $1 ($((SECONDS-began))s)"; }
[ $# -gt 0 ] || set -- included dependent_only profiles no_run junit patterns runtime sandbox checkouts old_layout
pids=(); fail=0
for s in "$@"; do while [ "$(jobs -rp | wc -l)" -ge "${PARALLEL:-3}" ]; do sleep 0.2; done; ( one "$s" ) & pids+=($!); done
for p in "${pids[@]}"; do wait "$p" || fail=1; done
[ $fail = 0 ] && echo "ALL PASSED" || echo "FAILURES"; exit $fail
