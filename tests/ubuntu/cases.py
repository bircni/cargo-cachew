#!/usr/bin/env python3
"""Random edits with `test-cases = true`, with plain nextest as the judge.

cases.py <cargo-cachew binary> [seconds] [seed]

Each test reaches the edited code in another way. After each edit, the same tests have to fail as
without cachew, which would not happen if one was skipped by mistake. Works on macOS as well.
"""

import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

binary = Path(sys.argv[1]).resolve()
seconds = int(sys.argv[2]) if len(sys.argv) > 2 else 60
seed = int(sys.argv[3]) if len(sys.argv) > 3 else random.randrange(10**6)
rng = random.Random(seed)
work = Path(tempfile.mkdtemp())

# Placeholders in the library and what they can be. The tests expect the first one.
CHOICES = {
    "CONST": ["1", "2"],
    "WIDE": ["0x1234_5678_9abc", "0x1234_5678_9abd"],
    "FLOAT": ["1.5", "2.5"],
    "TABLE": ["[1, 2, 3]", "[1, 2, 4]"],
    "TEXT": ['"some text"', '"same size"', '"longer than that"'],
    "SIDES": ["4", "5"],
    "ADD": ["1", "3"],
    "HIDDEN": ["one", "two"],
    "ARM": ["70", "71"],
    "PAD": ["std::panic::catch_unwind(work).is_err()", "{ work(); false }"],
    "DROP": ["1", "2"],
    "LOCAL": ["5", "6"],
    "START": ["8", "9"],
    "ZERO": ["[u8; 64]", "[u8; 65]"],
    "INLINE": ["11", "12"],
    "UNUSED": ["1", "2", "3"],
    "COMMENT": ["", "// comment", "// other comment"],
    "EXTRA": ["", "pub fn extra(x: u64) -> f64 { println!(\"{x}\"); x as f64 * 7.25 }"],
}
LIBRARY = """
use std::{cell::Cell, sync::atomic::{AtomicU32, Ordering::Relaxed}};
$COMMENT
pub const CONST: u32 = $CONST;
pub fn wide() -> u64 { std::hint::black_box($WIDE) }
pub fn float() -> f64 { std::hint::black_box(1.0) * $FLOAT }
pub static TABLE: [u8; 3] = $TABLE;
static TEXT: &str = $TEXT;
pub fn text() -> &'static str { TEXT }
pub trait Shape { fn sides(&self) -> u8; fn name(&self) -> &'static str { "shape" } }
struct Square;
impl Shape for Square { fn sides(&self) -> u8 { $SIDES } }
pub fn boxed() -> Box<dyn Shape> { Box::new(Square) }
pub fn generic<T: Into<u32>>(value: T) -> u32 { value.into() + $ADD }
fn one() -> u8 { 1 }
fn two() -> u8 { 2 }
pub fn pointer() -> fn() -> u8 { if std::hint::black_box(false) { two } else { $HIDDEN } }
pub fn arms(x: u8) -> u32 { match x { 0 => 9, 1 => 31, 2 => 5, 3 => $ARM, 4 => 1, 5 => 77, _ => 0 } }
fn work() { let _text = String::from("dropped"); if std::hint::black_box(true) { panic!("pad") } }
pub fn pad() -> bool { $PAD }
pub static DROPS: AtomicU32 = AtomicU32::new(0);
pub struct Guard;
impl Drop for Guard { fn drop(&mut self) { DROPS.fetch_add($DROP, Relaxed); } }
thread_local! { pub static LOCAL: Cell<u32> = const { Cell::new($LOCAL) }; }
pub static START: AtomicU32 = AtomicU32::new($START);
pub static ZERO: $ZERO = [0; _];
#[inline(always)] pub fn inline() -> u8 { std::hint::black_box($INLINE) }
pub fn unused() -> u8 { $UNUSED }
$EXTRA
""".replace("[0; _]", "[0; size_of::<$ZERO>()]")
TESTS = {
    "constant": "assert_eq!(lib::CONST, 1);",
    "wide": "assert_eq!(lib::wide(), 0x1234_5678_9abc);",
    "float": "assert_eq!(lib::float(), 1.5);",
    "table": "assert_eq!(lib::TABLE[std::hint::black_box(2)], 3);",
    "text": 'assert_eq!(lib::text(), "some text");',
    "dynamic": "assert_eq!(lib::boxed().sides(), 4);",
    "name": 'assert_eq!(lib::boxed().name(), "shape");',
    "generic": "assert_eq!(lib::generic(1_u8), 2);",
    "pointer": "assert_eq!(lib::pointer()(), 1);",
    "arms": "assert_eq!(lib::arms(std::hint::black_box(3)), 70);",
    "pad": "assert!(lib::pad());",
    "drops": "drop(lib::Guard); assert_eq!(lib::DROPS.load(std::sync::atomic::Ordering::Relaxed), 1);",
    "local": "assert_eq!(lib::LOCAL.get(), 5);",
    "start": "assert_eq!(lib::START.load(std::sync::atomic::Ordering::Relaxed), 8);",
    "zero": "assert_eq!(std::hint::black_box(&lib::ZERO).iter().count(), 64);",
    "inline": "assert_eq!(lib::inline(), 11);",
    "alone": "assert_eq!(std::hint::black_box(5), 5);",
}
# Changes of the compiler's work that must not mix up results. With optimization, the functions of
# the tests are merged into others, and then all tests run.
ENVIRONMENTS = [
    {},
    {},
    {},
    {"RUSTFLAGS": "--cfg same_code"},
    {"RUSTFLAGS": "--cfg same_code"},
    {"RUSTFLAGS": "-Cforce-frame-pointers=yes"},
    {"CARGO_PROFILE_DEV_OPT_LEVEL": "1"},
]


def write(root, state):
    text = LIBRARY
    for name, value in state.items():
        text = text.replace(f"${name}", value)
    (root / "lib/src/lib.rs").write_text(text)


def run(root, line, extra):
    env = {k: v for k, v in os.environ.items() if not k.startswith("CACHEW_") and k != "CARGO_TARGET_DIR"}
    env |= {"CACHEW_CACHE_DIR": str(work / "cache"), "CARGO_NET_OFFLINE": "true", "CARGO_TERM_COLOR": "never"}
    env["CARGO_INCREMENTAL"] = "1"  # Cargo turns it off if `CI` is set.
    done = subprocess.run(
        line, cwd=root, env=env | {"CARGO_BUILD_JOBS": "3"} | extra, text=True, errors="replace",
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=300,
    )
    if "could not compile" in done.stdout:
        sys.exit(f"the test itself is broken:\n{done.stdout}")
    return set(re.findall(r"^\s+FAIL \[.*tests::(\w+)$", done.stdout, re.M)), done.stdout


roots = [work / "plain", work / "cachew"]
for root in roots:
    for name in ("lib", "app"):
        (root / name / "src").mkdir(parents=True)
        (root / name / "Cargo.toml").write_text(f'[package]\nname = "{name}"\nedition = "2024"\n')
    (root / "Cargo.toml").write_text('[workspace]\nmembers = ["lib", "app"]\nresolver = "3"\n')
    with (root / "app/Cargo.toml").open("a") as file:
        file.write('[dependencies]\nlib = { path = "../lib" }\n')
    tests = "".join(f"#[test] fn {name}() {{ {body} }}\n" for name, body in TESTS.items())
    (root / "app/src/lib.rs").write_text(f"#[cfg(test)]\nmod tests {{\n{tests}}}\n")
    (root / ".cachew.toml").write_text("[packages.app]\ntest-cases = true\n")
    subprocess.run(["git", "init", "-q", "."], cwd=root, check=True)

state = {name: values[0] for name, values in CHOICES.items()}
steps = skipped = total = failures = 0
end = time.monotonic() + seconds
while time.monotonic() < end:
    steps += 1
    for name in rng.sample(list(CHOICES), rng.choice((1, 1, 2, 3))):
        state[name] = rng.choice(CHOICES[name])
    environment = rng.choice(ENVIRONMENTS)
    for root in roots:
        write(root, state)
    line = ["nextest", "run", "--no-fail-fast", "-p", "app"]
    expected, wanted = run(roots[0], ["cargo", *line], environment)
    actual, output = run(roots[1], [str(binary), "cachew", "run", "nextest", "-p", "app"], environment)
    if "cached nextest app" in output:
        actual = set()
    if expected != actual:
        sys.exit(f"FAILED with seed {seed}, step {steps}: wrongly skipped {expected - actual}, wrongly failed "
                 f"{actual - expected}\n{state}\n{environment}\nworkspace: {work}\n{wanted[-2000:]}\n{output[-4000:]}")
    failures += len(expected)
    if found := re.search(r"skipped (\d+) of (\d+) tests", output):
        skipped += int(found[1])
        total += int(found[2])
    elif "cached nextest app" not in output and "CARGO_PROFILE_DEV_OPT_LEVEL" not in environment:
        sys.exit(f"FAILED with seed {seed}, step {steps}: single tests are not cached\n{output[-4000:]}")

if steps > 10 and skipped == 0:
    sys.exit("FAILED: no test was ever skipped")
print(f"PASS cases, seed {seed}: {steps} steps, {failures} failed tests, skipped {skipped} of {total}")
shutil.rmtree(work)
