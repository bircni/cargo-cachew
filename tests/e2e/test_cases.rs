#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::support::Output;
use crate::support::{Workspace, has_nextest, manifest, workspace};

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
#[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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
fn without_object_files_no_test_is_cached_on_its_own() {
    if !has_nextest() {
        return;
    }
    let workspace = case_workspace();
    let env = if cfg!(target_os = "macos") {
        [("CARGO_PROFILE_DEV_DEBUG", "0")]
    } else {
        [("CARGO_INCREMENTAL", "0")]
    };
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

#[cfg(target_os = "linux")]
#[test]
fn linux_needs_no_debug_info_and_copes_with_other_flags() {
    if !has_nextest() {
        return;
    }
    let workspace = case_workspace();
    let run = ["run", "nextest", "-p", "app"];
    let flags = [
        ("CARGO_PROFILE_DEV_DEBUG", "0"),
        ("RUSTFLAGS", "-Cforce-frame-pointers=yes"),
    ];
    for env in [&flags[..1], &flags[1..]] {
        workspace
            .cachew_env(&run, env)
            .assert_ok(&["skipped 0 of 8 tests"]);
        let changed = CASE_CORE.replace("{ 7 }", "{ 9 }");
        workspace.write("core/src/lib.rs", &changed);
        let output = workspace.cachew_env(&run, env);
        assert_eq!(failed_tests(&output), ["pointer"], "{}", output.stderr);
        output.assert_has(&["skipped 7 of 8 tests of app"]);
        workspace.write("core/src/lib.rs", CASE_CORE);
    }
}

/// Cargo keeps a library for each set of flags, and their objects have the same names.
#[cfg(target_os = "linux")]
#[test]
fn versions_of_a_library_are_not_mixed_up() {
    if !has_nextest() {
        return;
    }
    let workspace = case_workspace();
    let run = ["run", "nextest", "-p", "app"];
    // Does not change the code.
    let flags = [("RUSTFLAGS", "-Clink-arg=-Wl,-O1")];
    let broken = CASE_CORE.replace("{ 7 }", "{ 9 }");
    let steps: [(&str, &[(&str, &str)]); 4] = [
        (&broken, &flags),
        (CASE_CORE, &[]),
        (CASE_CORE, &flags),
        // Both versions exist as in the second step, but the other way round.
        (&broken, &[]),
    ];
    for (core, env) in steps {
        workspace.write("core/src/lib.rs", core);
        let output = workspace.cachew_env(&run, env);
        let expected: &[&str] = if core == CASE_CORE { &[] } else { &["pointer"] };
        assert_eq!(failed_tests(&output), expected, "{}", output.stderr);
        output.assert_has(&["of 8 tests of app"]);
    }
}

/// Two C functions in one section: neither their bytes nor the section say which one is called.
#[cfg(target_os = "linux")]
#[test]
fn c_code_counts_for_single_tests() {
    const BUILD: &str = r#"fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let object = format!("{out}/both.o");
    let run = |program: &str, args: &[&str]| {
        assert!(std::process::Command::new(program).args(args).status().unwrap().success());
    };
    run("cc", &["-c", "-fPIC", "both.c", "-o", &object]);
    run("ar", &["crs", &format!("{out}/libboth.a"), &object]);
    println!("cargo::rustc-link-search=native={out}");
    println!("cargo::rustc-link-lib=static=both");
    println!("cargo::rerun-if-changed=both.c");
}"#;
    const C: &str = "int one(void) { return 1; }\nint two(void) { return 2; }\n";
    const LIB: &str = "\
unsafe extern \"C\" { safe fn one() -> i32; safe fn two() -> i32; }
pub fn first() -> i32 { one() }
pub fn second() -> i32 { two() }
";
    if !has_nextest() {
        return;
    }
    let workspace = case_workspace();
    workspace.write("core/build.rs", BUILD);
    workspace.write("core/both.c", C);
    workspace.write("core/src/lib.rs", LIB);
    workspace.write(
        "app/src/main.rs",
        "\
fn main() {}
#[cfg(test)]
mod tests {
#[test] fn first() { assert_eq!(core_lib::first(), 1); }
#[test] fn second() { assert_eq!(core_lib::second(), 2); }
#[test] fn alone() { assert_eq!(std::hint::black_box(5), 5); }
}
",
    );
    let run = ["run", "nextest", "-p", "app"];
    workspace.cachew(&run).assert_ok(&["skipped 0 of 3 tests"]);

    workspace.write("core/src/lib.rs", &LIB.replace("{ one() }", "{ two() }"));
    let output = workspace.cachew(&run);
    assert_eq!(failed_tests(&output), ["first"], "{}", output.stderr);
    output.assert_has(&["skipped 2 of 3 tests of app"]);

    // C files are inputs of the package, so all tests run again.
    workspace.write("core/src/lib.rs", LIB);
    workspace.write("core/both.c", &C.replace("return 2", "return 3"));
    let output = workspace.cachew(&run);
    assert_eq!(failed_tests(&output), ["second"], "{}", output.stderr);
    output.assert_has(&["skipped 0 of 3 tests of app"]);
}
