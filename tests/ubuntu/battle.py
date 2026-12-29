#!/usr/bin/env python3
"""Random edits, with plain Cargo as the judge.

battle.py <cargo-cachew binary> <tests/workspace> [seconds] [seed]

Two checkouts share one cache. After each edit, cachew has to report the same failed packages as
Cargo, which uses its own target directory. A success has to be cached the second time, and the JUnit
report has to list the same tests as the one of nextest. Runs one command at a time on purpose.
"""

import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
from pathlib import Path

binary, template = (Path(arg).resolve() for arg in sys.argv[1:3])
seconds = int(sys.argv[3]) if len(sys.argv) > 3 else 60
seed = int(sys.argv[4]) if len(sys.argv) > 4 else random.randrange(10**6)
rng = random.Random(seed)
work = Path(tempfile.mkdtemp())
env = {k: v for k, v in os.environ.items() if not k.startswith("CACHEW_") and k != "CARGO_TARGET_DIR"}
env |= {
    "CACHEW_CACHE_DIR": str(work / "cache"),
    "CARGO_NET_OFFLINE": "true",
    "CARGO_BUILD_JOBS": "4",
    "CARGO_TERM_COLOR": "never",
}
CONFIG = """
[packages.runtime.tasks.test]
inputs = ["../../docs/*.md", "../../reference-data/**/*"]
[packages.runtime.tasks.nextest]
inputs = ["../../docs/*.md", "../../reference-data/**/*"]
"""
LEAF = "#[test] fn t() {}\n"
ROOT = (template / "Cargo.toml").read_text()


def leaf(name, extra=""):
    """A manifest that can inherit from the one of the workspace."""
    return f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2024"\n{extra}'


# What each file can be. `None` means that it does not exist.
FILES = {
    "Cargo.toml": [
        ROOT,
        "# comment\n" + ROOT,
        ROOT.replace('"one"', '"two"'),
        ROOT.replace('"allow"', '"deny"'),
        ROOT + "\n[profile.dev]\ndebug-assertions = false\n",
    ],
    "crates/leaf-one/Cargo.toml": [leaf("leaf-one"), leaf("leaf-one", "description.workspace = true\n")],
    "crates/leaf-two/Cargo.toml": [leaf("leaf-two"), leaf("leaf-two", "[lints]\nworkspace = true\n")],
    "shared/catalog.json": ['{"items":3}', '{"items":4}', "broken"],
    "shared/logo.bin": ["logo", "other logo", ""],
    "shared/template.txt": ["template", "changed"],
    "shared/extra.txt": ["one", "two", None],
    "docs/guide.md": [f"# Guide\n```\nassert_eq!(guide::two(), {n});\n```\n" for n in (2, 3)]
    + ["# Guide without code\n"],
    "docs/reference.md": ["generated text\n", ""],
    "docs/unrelated.md": ["a", "b", None],
    "reference-data/a.txt": [None, "good", "bad"],
    "crates/leaf-one/src/lib.rs": [LEAF, LEAF + "// comment\n", "#[test] fn t() { panic!(); }\n"]
    + ['#[test] fn t() { assert_ne!(env!("CARGO_PKG_DESCRIPTION"), "two"); }\n'],
    "crates/leaf-two/src/lib.rs": [
        LEAF,
        '#[test] fn t() { assert_eq!(include_str!("../../../shared/extra.txt"), "one"); }\n',
        LEAF + "fn unused() {}\n",
    ],
    "crates/leaf-three/src/lib.rs": [
        LEAF,
        "#[test] fn t() {}\n#[test] fn more() {}\n",
        "pub fn no_tests() {}\n",
        "#[test] fn t() { assert!(cfg!(debug_assertions)); }\n",
    ],
    "crates/leaf-three/src/ignored.gen": [None, "1", "2"],
}
PACKAGES = [path.name for path in sorted((template / "crates").iterdir())]


def die(message, *outputs):
    print(f"FAILED with seed {seed}: {message}\nworkspace: {work}")
    for output in outputs:
        print("-" * 60 + "\n" + output[-6000:])
    sys.exit(1)


def run(checkout, args, oracle):
    if oracle:
        line, extra = ["cargo", *args], {"CARGO_TARGET_DIR": str(work / f"oracle-{checkout.name}")}
    else:
        line, extra = [str(binary), "cachew", *args], {}
    done = subprocess.run(
        line, cwd=checkout, env=env | extra, text=True, errors="replace",
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=300,
    )
    return done.returncode == 0, done.stdout


def report(checkout):
    """Reads the report and removes it. nextest does not put it in the target directory of Cargo."""
    path = checkout / "target/nextest/ci/junit.xml"
    if not path.exists():
        return []
    root = ET.parse(path).getroot()
    path.unlink()
    cases = sorted(
        (suite.get("name"), case.get("name"), case.find("failure") is not None)
        for suite in root for case in suite
    )
    if int(root.get("tests")) != len(cases):
        die(f"the report counts {root.get('tests')} tests, but has {len(cases)}")
    if int(root.get("failures")) != sum(case[2] for case in cases):
        die("the report has a wrong number of failures")
    return cases


def edit(checkout, state):
    file = rng.choice(list(FILES))
    text = rng.choice([text for text in FILES[file] if text != state.get(file)])
    path = checkout / file
    state[file] = text
    if text is None:
        path.unlink(missing_ok=True)
    else:
        path.parent.mkdir(exist_ok=True)
        path.write_text(text)


checkouts = {}
for name in ("a", "b"):
    checkout = work / name
    shutil.copytree(template, checkout, ignore=shutil.ignore_patterns("target"))
    subprocess.run(["git", "init", "-q", "."], cwd=checkout, check=True)
    (checkout / ".cachew.toml").write_text(CONFIG)
    checkouts[name] = (checkout, {})

counts = dict.fromkeys(("steps", "successes", "failures", "build errors", "cached", "ran"), 0)
end = time.monotonic() + seconds
while time.monotonic() < end:
    counts["steps"] += 1
    checkout, state = checkouts[rng.choice("ab")]
    for _ in range(rng.choice((0, 1, 1, 1, 2, 4))):
        edit(checkout, state)
    if rng.random() < 0.05:
        shutil.rmtree(checkout / "target", ignore_errors=True)
    selected = rng.sample(PACKAGES, rng.randint(1, 4)) if rng.random() < 0.3 else []
    select = [arg for name in selected for arg in ("-p", name)]
    task = rng.choice(("test", "test", "nextest", "nextest", "check"))
    flags = rng.choices(([], ["--isolated"], ["--force"], ["--verify"]), (12, 2, 1, 2))[0]
    if task == "test":
        judge, extra = ["test", "--no-fail-fast", *(select or ["--workspace"])], []
    elif task == "nextest":
        extra = ["--", "--profile", "ci"]
        judge = ["nextest", "run", "--no-fail-fast", "--no-tests=pass", "--profile", "ci"]
        judge += select or ["--workspace"]
    else:
        judge, extra = ["check", *(select or ["--workspace"])], []
    command = ["run", task, *select, *flags, *extra]
    expected, wanted = run(checkout, judge, True)
    cases = report(checkout)
    actual, output = run(checkout, command, False)
    own = report(checkout)
    what = f"step {counts['steps']} in {checkout.name}: {' '.join(command)}\nstate: {state}"
    if expected != actual:
        die(f"Cargo says {expected}, cachew says {actual}\n{what}", wanted, output)
    if "stale" in output:
        die(f"a cached success was wrong\n{what}", output)
    if task != "check" and ("could not compile" in wanted or "couldn't read" in wanted):
        counts["build errors"] += 1
        continue
    if task == "test":
        failed = set(re.findall(r"^    `-p (\S+)", wanted, re.M))
    elif task == "nextest":
        if cases != own:
            die(f"the reports differ\n{what}\n{cases}\n{own}", output)
        failed = {suite.split("::")[0] for suite, _, bad in cases if bad}
    else:
        failed = None
    reported = set(re.findall(r"^  failed: \S+ (\S+)", output, re.M))
    if failed is not None and failed != reported:
        die(f"Cargo: {failed}, cachew: {reported}\n{what}", wanted, output)
    cached, ran = map(int, re.search(r"cachew: (\d+) cached, (\d+) ran", output).groups())
    counts["cached"] += cached
    counts["ran"] += ran
    counts["successes" if actual else "failures"] += 1
    # Whatever passed has to be cached now, and nothing else.
    _, again = run(checkout, ["run", task, *select, "--dry-run", *extra], False)
    if "--isolated" not in flags or select[2:] == [] and select:
        rerun = set(re.findall(r"^cachew: run \S+ (\S+)", again, re.M))
        if rerun != reported:
            die(f"would run {rerun}, but only {reported} failed\n{what}", output, again)

print(f"PASS battle, seed {seed}: " + ", ".join(f"{count} {name}" for name, count in counts.items()))
shutil.rmtree(work)
