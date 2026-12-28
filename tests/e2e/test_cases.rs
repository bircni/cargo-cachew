use crate::support::{Output, Workspace, has_nextest, manifest, workspace};

/// A workspace with many tests in `app`, which caches them on their own.
fn case_workspace() -> Workspace {
    let workspace = workspace();
    let app = "[dependencies]\ncore-lib = { path = \"../core\", package = \"core\" }\n";
    workspace.write(".cachew.toml", "[packages.app]\ntest-cases = true\n");
    workspace.write("app/Cargo.toml", &manifest("app", app));
    workspace.write("core/src/lib.rs", CASE_CORE);
    workspace.write("app/src/main.rs", CASE_APP);
    workspace
}

const CASE_CORE: &str = "\
pub const LIMIT: u8 = 1;
pub static TABLE: [u8; 2] = [1, 2];
pub trait Shape { fn sides(&self) -> u8; }
pub struct Square;
impl Shape for Square { fn sides(&self) -> u8 { 4 } }
pub fn boxed() -> Box<dyn Shape> { Box::new(Square) }
pub fn generic<T: Into<u32>>(value: T) -> u32 { value.into() + 1 }
pub fn callback() -> fn() -> u8 { hidden }
fn hidden() -> u8 { 7 }
#[macro_export]
macro_rules! three { () => { 3 }; }
";

const CASE_APP: &str = "\
fn main() {}
#[cfg(test)]
mod tests {
#[test] fn constant() { assert_eq!(core_lib::LIMIT, 1); }
#[test] fn table() { assert_eq!(core_lib::TABLE[std::hint::black_box(1)], 2); }
#[test] fn dynamic() { assert_eq!(core_lib::boxed().sides(), 4); }
#[test] fn generic() { assert_eq!(core_lib::generic(1_u8), 2); }
#[test] fn pointer() { assert_eq!(core_lib::callback()(), 7); }
#[test] fn expanded() { assert_eq!(core_lib::three!(), 3); }
#[test] fn alone() { assert_eq!(std::hint::black_box(5), 5); }
#[test] #[should_panic(expected = \"boom\")] fn panics() { panic!(\"boom\"); }
#[test] fn spawns() { assert!(std::process::Command::new(\"true\").status().unwrap().success()); }
}
";

/// The names of the tests that failed.
fn failed_tests(output: &Output) -> Vec<&str> {
    let mut names: Vec<_> = output
        .stderr
        .lines()
        .filter(|line| line.trim_start().starts_with("FAIL ["))
        .filter_map(|line| line.rsplit("tests::").next())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

#[test]
fn single_tests_are_only_skipped_if_their_code_is_the_same() {
    if !has_nextest() {
        return;
    }
    let workspace = case_workspace();
    let run = ["run", "nextest", "-p", "app"];
    workspace
        .cachew(&run)
        .assert_ok(&["skipped 0 of 8 tests of app", "1 tests are not cached"]);

    // Each change breaks one test, through a different way to reach the code. The line numbers
    // stay the same, so only that test and the one that starts a program run.
    for (from, to, test) in [
        ("LIMIT: u8 = 1", "LIMIT: u8 = 9", "constant"),
        ("[1, 2]", "[1, 9]", "table"),
        ("{ 4 }", "{ 9 }", "dynamic"),
        ("+ 1", "+ 9", "generic"),
        ("{ 7 }", "{ 9 }", "pointer"),
        ("{ 3 }", "{ 9 }", "expanded"),
    ] {
        workspace.write("core/src/lib.rs", &CASE_CORE.replace(from, to));
        // Failures are never remembered, so the second run has the same result.
        for _ in 0..2 {
            let output = workspace.cachew(&run);
            assert!(!output.success, "{test} is broken");
            assert_eq!(failed_tests(&output), [test], "{}", output.stderr);
            output.assert_has(&["skipped 7 of 8 tests of app", "failed: nextest app"]);
        }
    }
    workspace.write("core/src/lib.rs", CASE_CORE);

    // The expected outcome is not part of the code of a test.
    let changed = CASE_APP.replace("expected = \"boom\"", "expected = \"bang\"");
    assert_ne!(changed, CASE_APP, "the test must change something");
    workspace.write("app/src/main.rs", &changed);
    let output = workspace.cachew(&run);
    assert_eq!(failed_tests(&output), ["panics"], "{}", output.stderr);
}

#[test]
fn other_inputs_and_flags_run_all_tests_again() {
    if !has_nextest() {
        return;
    }
    let workspace = case_workspace();
    let run = ["run", "nextest", "-p", "app"];
    workspace.cachew(&run).assert_ok(&["skipped 0 of 8 tests"]);
    // The crate has to run again because of a comment, but no code changed.
    workspace.write("app/src/main.rs", &format!("{CASE_APP}// comment\n"));
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "skipped 8 of 8 tests"]);
    // Single tests get too old as well.
    workspace
        .cachew_env(&run, &[("CACHEW_MAX_AGE_DAYS", "0")])
        .assert_ok(&["1 ran", "skipped 0 of 8 tests"]);

    workspace.write("app/fixture.txt", "1");
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "skipped 0 of 8 tests"]);
    workspace
        .cachew_env(&run, &[("RUST_TEST_THREADS", "3")])
        .assert_ok(&["skipped 0 of 8 tests"]);
    workspace
        .cachew(&["run", "nextest", "-p", "app", "--force"])
        .assert_ok(&["skipped 0 of 8"]);
    workspace
        .cachew(&["run", "nextest", "-p", "app", "--verify"])
        .assert_ok(&["skipped 0 of 8"]);
}

#[test]
fn tests_without_debug_info_are_not_cached_on_their_own() {
    if !has_nextest() {
        return;
    }
    let workspace = case_workspace();
    let env = [("CARGO_PROFILE_DEV_DEBUG", "0")];
    for file in ["// 1", "// 2"] {
        workspace.write("app/src/main.rs", &format!("{CASE_APP}{file}\n"));
        let output = workspace.cachew_env(&["run", "nextest", "-p", "app"], &env);
        output.assert_ok(&["1 ran", "9 tests are not cached on their own"]);
        assert!(
            !output.stderr.contains("cachew: skipped"),
            "{}",
            output.stderr
        );
    }
}
