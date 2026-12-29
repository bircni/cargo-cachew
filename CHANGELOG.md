# Changelog - [cargo-cachew](https://github.com/bircni/cargo-cachew)

All notable changes to this project will be documented in this file. See [conventional commits](https://www.conventionalcommits.org/) for commit guidelines.

## [0.3.0](https://github.com/bircni/cargo-cachew/compare/0.2.0..0.3.0) - 2026-12-29

### Bug Fixes

- count what build scripts watch, and check the whole repository in the sandbox (#2) - ([9248d7b](https://github.com/bircni/cargo-cachew/commit/9248d7bc077c8884ded79d169e30d9bdf10d247b)) - bircni
- make affected and tools such as npm work on Windows, and check platforms before a release (#6) - ([4436679](https://github.com/bircni/cargo-cachew/commit/4436679388e80d782b54b46bc2724eebe97247d8)) - bircni

### Features

- add task dependencies, affected, why and --sandbox --write (#3) - ([29d256c](https://github.com/bircni/cargo-cachew/commit/29d256cdbaa26e1c5849f6e5dafe0add7a51ce3c)) - bircni
- only count the parts of the workspace Cargo.toml that a package uses (#4) - ([2108562](https://github.com/bircni/cargo-cachew/commit/2108562751ad807dd132d8fd22af58db684790fd)) - bircni

## [0.2.0](https://github.com/bircni/cargo-cachew/compare/0.1.0..0.2.0) - 2026-12-28

### Bug Fixes

- notice files compiled in from outside a package and stop caching --no-run - ([696fa51](https://github.com/bircni/cargo-cachew/commit/696fa518ee7a8669db381577035245eb2d9559a8)) - bircni
- close gaps that a review found in included files, JUnit reports and the sandbox - ([487eac3](https://github.com/bircni/cargo-cachew/commit/487eac38bced8ed466d3910b64e8a7decde720ba)) - bircni

### Features

- declare inputs for one task that dependents do not inherit - ([88f8493](https://github.com/bircni/cargo-cachew/commit/88f8493faf78719f8f26a69aee1d5469c0bee57b)) - bircni
- limit the age of results - ([23f681c](https://github.com/bircni/cargo-cachew/commit/23f681cef5346f61410cbed4c87363b0e7df6f43)) - bircni
- keep the JUnit report of nextest complete when packages are cached - ([fbb2674](https://github.com/bircni/cargo-cachew/commit/fbb267481bb5a12e82e64de7be413bfd40ab0a65)) - bircni
- find files that tests use but nobody declared with --sandbox - ([35589bc](https://github.com/bircni/cargo-cachew/commit/35589bcb86779c655ed861e532b0671c4a33f19b)) - bircni
- cache single tests on Linux - ([cd53fc5](https://github.com/bircni/cargo-cachew/commit/cd53fc5b9099c8814183ae1549ca4a9b05c145c6)) - bircni

### Tests

- run realistic scenarios and all tests on Ubuntu in Docker - ([a90a62c](https://github.com/bircni/cargo-cachew/commit/a90a62c5cfefc351ff37a3111baf77010a5461f1)) - bircni
- compare random edits with plain Cargo - ([c05c7f8](https://github.com/bircni/cargo-cachew/commit/c05c7f8e502655731cdedae6fcc9661765ece53d)) - bircni
- turn on incremental compilation for single tests in CI - ([b869832](https://github.com/bircni/cargo-cachew/commit/b869832c4ddd058c8dca603ae44853f7ae2d593b)) - bircni
- expect cached single tests only on macOS and Linux - ([fc027aa](https://github.com/bircni/cargo-cachew/commit/fc027aae2b426606a50c25338c089ca4087d8d8e)) - bircni

## [0.1.0] - 2026-12-27

### Continuous Integration

- publish to crates.io with trusted publishing and test on Linux only - ([048fbc0](https://github.com/bircni/cargo-cachew/commit/048fbc0652c8d67b17ab7fa7b725e40fe1085b67)) - bircni

### Features

- cache the results of Cargo tasks per package - ([35e2f8d](https://github.com/bircni/cargo-cachew/commit/35e2f8d97b10a9de15ef1bc2b1ef4a6ac5efbaf6)) - bircni
- report runs in the GitHub step summary and explain misses across checkouts - ([f570a10](https://github.com/bircni/cargo-cachew/commit/f570a109342813b3c6f44ecee6bf1105bda4f523)) - bircni

### Tests

- use the same line endings on all systems - ([27185b6](https://github.com/bircni/cargo-cachew/commit/27185b6e5cd15c86860ad96944f74a202e0f4fb9)) - bircni
