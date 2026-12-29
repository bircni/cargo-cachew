<p align="center">
  <img src="https://raw.githubusercontent.com/bircni/cargo-cachew/main/assets/icon.svg" width="160" alt="A sneezing cashew">
</p>

# cargo-cachew

A task cache for Cargo workspaces, similar to what nx does for JavaScript. It skips the tests,
lints and builds of a package when nothing that goes into them has changed.

```console
$ cargo cachew run clippy test
cachew: cached clippy core
cachew: run clippy app (changed: app:src/main.rs)
...
cachew: 5 cached, 1 ran, 0 failed, saved 48.2s
```

Compiler caches such as sccache and kache make compiling cheaper. cargo-cachew works one level
above: on a hit, neither the compiler nor the tests start. On a miss it runs plain Cargo, so a
`RUSTC_WRAPPER` still applies and the two can be combined.

## Usage

```sh
cargo install cargo-cachew

cargo cachew run test                       # all workspace members
cargo cachew run clippy test -p core        # several tasks, one package
cargo cachew run test -- --release -- --ignored
cargo cachew run test --dry-run             # what would run, and why
cargo cachew run test --verify              # re-run cached tasks to find stale successes
cargo cachew run test --force               # run everything and refresh the cache
cargo cachew run test --sandbox             # find files that tests use but nobody declared
cargo cachew run test --affected --base main  # skip what did not change since a commit
cargo cachew affected --base main --json    # list what changed
cargo cachew why test core                  # which inputs changed since the last success
cargo cachew gc --max-size-mb 1000          # also: clean, dir
```

Built-in tasks are `test`, `nextest`, `clippy`, `check` and `build`.

`test` gives the same results as `cargo test --workspace`, or as `cargo test -p a -p b` if you
select packages. It starts Cargo once and skips the tests and doctests of cached packages inside
that run. `nextest` works the same way, like `cargo nextest run --workspace`. If all packages are
cached, neither starts a build. The other tasks run once per package, like
`cargo clippy -p <package>`.

With nextest, a package is not cached if one of its tests only passed on a retry. If you configure a
JUnit report, it also has the tests of cached packages, with the times of the run that they are from.

`test` and `nextest` with `--no-run` always run, because cachew does not store test binaries.

If something has to run, cachew says which inputs changed since the last success, also if that was
in another checkout of the same repository:

```text
cachew: run test app (changed: core:src/lib.rs, env:TZ (new))
```

`cargo cachew why test app` shows the complete list without running anything, and `--inputs` shows
everything that is in the key.

Only successes are cached, and their output is printed again on a
hit unless you pass `--no-replay`.

## What counts as an input

- all files of the package and of the local packages it depends on, except those ignored by git
- names, versions and sources of all other dependencies
- from the workspace `Cargo.toml`: profiles, patches and other settings for all packages, and what a
  package or its local dependencies inherit with `workspace = true`. The whole file counts for custom
  tasks, and for packages whose code mentions `Cargo.toml` or runs Cargo
- `.cargo/config.toml` files, and toolchain, clippy, rustfmt and
  nextest settings
- versions of rustc, Cargo and nextest
- files outside the package, or ignored by git, that `include_str!`, `include_bytes!` or `include!`
  add to it or to its local dependencies. Paths in quotes are read from the source code, and others,
  such as `concat!(...)`, from what the compiler reports after a build
- files, folders and variables that build scripts of the package or of its local dependencies name
  with `cargo::rerun-if-changed` and `cargo::rerun-if-env-changed`, except for files in `.git`
- the command, and variables such as `RUSTFLAGS`, `CARGO_PROFILE_*` and `CC`

**Anything else has to be declared**, or a cached success can be wrong. Typical cases are files
outside the package or ignored by git that tests read while they run, or that build scripts read
without telling Cargo, and variables read by tests or `env!`:

```toml
# .cachew.toml
inputs = ["testdata/**/*"]        # relative to the workspace root; for all packages
env = ["TZ"]

[packages.core]
inputs = ["../proto/**/*.proto"]  # relative to the package; dependents inherit these
env = ["DATABASE_URL", "MY_APP_*"]
no-cache = ["test"]               # or true; for tests that use the network or a database

[packages.core.tasks.test]        # only for this task, and not for dependents
inputs = ["../*/src/**/*.rs"]     # for files that only the tests of this package read
```

If a build script embeds the git commit (as in `myapp --version`), declare it too. Otherwise a
new commit without file changes restores a binary with the old commit:

```toml
[packages.myapp]
inputs = [".git/HEAD", ".git/packed-refs", ".git/refs/heads/**/*"]
```

The build script needs matching `cargo:rerun-if-changed` lines, because Cargo decides whether to
run it again. Paths are relative to the package.

`--dry-run` warns about patterns in `inputs` that match no file. Other runs do not, because a file
may exist only on some machines.

The versions of other programs used by custom tasks are not tracked. Run `--verify` regularly,
for example in a nightly CI job, to find inputs that were not declared.

### Finding undeclared files

```console
$ cargo cachew run test --sandbox
...
cachew: the tests of core use files that are not part of the key. If results depend on them, declare them in .cachew.toml:

[packages.core.tasks.test]
inputs = [
    "../../docs/reference.md",
    "../../testdata/large.json", # does not exist
]
```

With `--sandbox --write`, cachew adds them to `.cachew.toml` itself. Check the result, because not
every file that a test opens matters.

With `--sandbox`, all tests run while cachew watches which files of the git repository they use, or
of the workspace if there is no repository. It fails if any of them are not part of the key, and does
not cache those packages. It is slower than a normal run, so use it after adding tests or in a
nightly CI job. It does not block access to anything.

- On Linux it needs `strace`, and also covers programs that the tests start and files that they
  looked for in vain, except in doctests.
- On macOS it works for `test`, but not for `nextest`. It only sees files that exist and were read. It
  sets their access times back, and other programs that read files at the same time, such as an
  editor, can lead to false reports. It does not notice files that a test only copies with
  `fs::copy`, because macOS does not read them for that. Use Linux where you can.
- A test that finds a folder with `read_dir` depends on its list of files, so the suggestion is
  `folder/*`. That adds the files in it and the names of its subfolders to the key.
- It does not see environment variables, files outside of the repository, or what build
  scripts read.

## Configuration

`.cachew.toml` in the workspace root is optional and meant to be committed.
[`.cachew.example.toml`](https://github.com/bircni/cargo-cachew/blob/main/.cachew.example.toml)
explains every setting. Besides the inputs above, these are the main ones:

```toml
[tasks.test]                      # arguments that are always added
args = ["--all-features"]

[tasks.docs]                      # a custom task, run once per package
command = ["cargo", "doc", "--no-deps", "-p", "{package}"]

[packages.core]
test-cases = true                 # see below

[cache]
dir = "/var/cache/cachew"
max-size-mb = 5000
max-age-days = 30                 # default: no limit

[s3]
bucket = "my-cache"
endpoint = "https://minio.example.com"
```

`.cachew.local.toml` is for your machine and belongs in `.gitignore`. It can only have `[cache]`
and `[s3]`, and overrides the shared file. Environment variables override both.

## Tasks that others depend on

A task with `once = true` runs for the whole workspace instead of for each package. Others can depend
on it, for example a Tauri app on its web page:

```toml
[tasks.web]
command = ["bun", "run", "build"]
once = true
dir = "../web"                    # relative to the workspace root, like the other paths
outputs = ["../web/dist"]         # cached and restored

[packages.app.tasks.build]
depends-on = ["web"]
```

`cargo cachew run build` then builds the page first if anything in `../web` has changed that git does
not ignore, and the app only if the page is different. `inputs` replaces `dir` as the list of
inputs, and `env` adds variables. `depends-on` can also be set for a task in general, such as in
`[tasks.build]`. Packages that depend on `app` do not inherit it.

**On a hit, the folders in `outputs` are replaced**: files that are not part of the result are
deleted. cachew refuses outputs that contain files tracked by git.

## Only what changed

`cargo cachew affected --base main` lists the packages that changed since the current branch left
`main`, and those that depend on them. It compares the same inputs as the cache, including changes
that are not committed, but needs no earlier results. In CI, fetch enough history for it, and use
`--json` for a job matrix. The default for `--base` is `origin/HEAD`.

`run <task> --affected` skips the other packages, and assumes that they pass on the base. As `test`
and `nextest` build all packages together, a changed `Cargo.toml` of a package or a new
dependency version affects all of them there.
Inputs that git does not know cannot be compared, such as generated files that it ignores.

## Caching single tests

By default, a change in a package runs all of its tests again. With `test-cases = true` and the
`nextest` task, cachew also remembers each test, together with the compiled code and data that the
test can reach. If those stayed the same, the test is skipped. This helps with slow tests; the
package still has to be compiled.

- On macOS it needs debug info, and on Linux incremental compilation. Cargo turns both on by default
  for tests, except for incremental compilation if `CI` is set; `CARGO_INCREMENTAL=1` turns it on
  there. Elsewhere, and with optimization, all tests of the package run.
- Tests that can start other programs always run.
- Any other change, for example to a fixture, `Cargo.toml` or a variable, runs all tests again.
- **Do not use it for tests that read the source code of their own package**, because cachew does
  not notice that.
- These results stay in the local cache and are not uploaded to S3.

## Sharing results

Results are stored in the user's cache directory, or in `CACHEW_CACHE_DIR`. After each run the
least recently used ones are deleted above `CACHEW_MAX_SIZE_MB` (default 5000). Both can also be
set in the configuration.

With `max-age-days` or `CACHEW_MAX_AGE_DAYS`, tasks run again after that time even if nothing has
changed. This limits how long a success can be wrong because of an input that nobody declared. It
also applies to results from S3 and to single tests.

### GitHub Actions

```yaml
- uses: bircni/cargo-cachew@main
- run: cargo cachew run clippy test
```

Each run adds a report to the summary page of the job: what ran and why, how long it took, and how
much time the cache saved. This needs no setup and works with S3 as well.

### S3

| Variable | In `[s3]` | |
|---|---|---|
| `CACHEW_S3_BUCKET` | `bucket` | turns the remote on |
| `CACHEW_S3_ENDPOINT` | `endpoint` | for MinIO, R2 and others; default AWS |
| `CACHEW_S3_REGION` | `region` | default `AWS_REGION`, then `us-east-1` |
| `CACHEW_S3_PREFIX` | `prefix` | default `cachew` |
| `CACHEW_S3_WRITE` | `write` | `1` or `true` to upload; default read-only |
| `AWS_ACCESS_KEY_ID` | `access-key-id` | |
| `AWS_SECRET_ACCESS_KEY` | `secret-access-key` | |
| `AWS_SESSION_TOKEN` | `session-token` | optional |

Keep keys in the environment or in `.cachew.local.toml`. cachew refuses to run if git tracks a local
file with keys, and warns about keys in the shared file. Without keys, it only uses the local cache.

Whoever can write to the bucket can fake a passing test or replace a binary, so only give write
access to trusted CI jobs. Uploads include the output of tasks. cachew never deletes from the
bucket; use a lifecycle rule for that.

If the bucket is unreachable, the run continues with the local cache.

## Limitations

- If one package has to be tested, `test` and `nextest` build the tests of all selected packages, because
  Cargo decides on dependency features for all of them together. For the same reason, changing a
  `Cargo.toml` or a dependency version re-runs all of them, and `-p a` does not reuse results of
  a run for the whole workspace. A compiler cache helps where `target` starts out empty.
- `--isolated` tests packages one by one and builds only what changed. A package can then
  fail although `cargo test --workspace` passes, if it relies on a dependency feature that only
  another member enables. The same goes for the other tasks.
- If you configure a target `runner` or `build.rustdoc`, tests always run like with `--isolated`.
- Any change in a package re-runs it and everything that depends on it, even for a comment, unless
  you cache single tests.
- A package at the workspace root contains the files of all members below it, so it re-runs when
  any of them changes.
- `build` restores binaries, examples and C libraries, but not Rust libraries or separate debug
  info. Cargo compiles those again when it needs them.
- What the compiler reports is only found in the target directory of the workspace. If a custom task
  builds somewhere else, declare files that are included with `concat!(...)` or by other macros.
- Results are shared between folders. Only binaries that embed the path of their folder, for example
  with `env!("CARGO_MANIFEST_DIR")`, are built again in each folder. cachew does not notice paths
  that a build script writes into generated code, that a macro reads by itself, or that come from
  `env!("OUT_DIR")`; use `no-cache = ["build"]` then. Debug info keeps the original path.
- Results are shared only between machines with the same platform, toolchain and Cargo
  configuration, including `~/.cargo/config.toml`.
