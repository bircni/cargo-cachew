use std::fs;

use tempfile::TempDir;

use crate::support::{feature_workspace, has_nextest, workspace};

#[test]
fn nextest_covers_all_packages_in_one_run() {
    if !has_nextest() {
        return;
    }
    let workspace = feature_workspace();
    workspace
        .cachew(&["run", "nextest"])
        .assert_ok(&["3 ran, 0 failed", "2 tests run: 2 passed"]);
    workspace
        .cachew(&["run", "nextest"])
        .assert_ok(&["3 cached, 0 ran", "PASS 1 tests of cli"]);
    workspace.write(
        "cli/src/lib.rs",
        "#[test]\nfn renamed() { json::pretty(); }\n#[test]\nfn more() {}\n",
    );
    let partial = workspace.cachew(&["run", "nextest"]);
    partial.assert_ok(&["2 cached, 1 ran", "2 tests run: 2 passed", "cli renamed"]);
}

#[test]
fn nextest_failures_belong_to_their_package() {
    if !has_nextest() {
        return;
    }
    let workspace = workspace();
    workspace.write(
        "other/src/lib.rs",
        "#[test]\nfn works() {}\n#[test]\nfn fails() { panic!(); }\n",
    );
    for ran in ["0 cached, 3 ran, 1 failed", "2 cached, 1 ran, 1 failed"] {
        let output = workspace.cachew_env(&["run", "nextest"], &[("CARGO_TERM_COLOR", "always")]);
        assert!(!output.success, "a failing test must fail the run");
        output.assert_has(&[ran, "failed: nextest other"]);
    }
    workspace.write("other/src/lib.rs", "broken\n");
    let output = workspace.cachew(&["run", "nextest"]);
    assert!(!output.success, "the build is broken");
    output.assert_has(&["stopped early"]);
}

#[test]
fn nextest_filters_are_narrowed_to_the_packages_that_run() {
    if !has_nextest() {
        return;
    }
    let workspace = workspace();
    let run = [
        "run",
        "nextest",
        "--",
        "-E",
        "test(works)",
        "--filterset=test(other_name)",
    ];
    workspace
        .cachew(&run)
        .assert_ok(&["3 ran", "3 tests run: 3 passed"]);
    workspace.write(
        "other/src/lib.rs",
        "#[test]\nfn works() {}\n#[test]\nfn unrelated() {}\n",
    );
    workspace
        .cachew(&run)
        .assert_ok(&["2 cached, 1 ran", "1 test run: 1 passed"]);
}

#[test]
fn nextest_does_not_cache_flaky_or_unfinished_tests() {
    if !has_nextest() {
        return;
    }
    let workspace = workspace();
    // Passes on every second attempt.
    let flaky = "#[test]\nfn works() {\n    let path = std::env::temp_dir().join(\"flag\");\n    if std::fs::remove_file(&path).is_err() { std::fs::write(path, \"\").unwrap(); panic!(); }\n}\n";
    workspace.write("other/src/lib.rs", flaky);
    let temp = TempDir::new().unwrap();
    let temp = temp.path().to_str().unwrap();
    let env = [("TMPDIR", temp), ("TMP", temp), ("TEMP", temp)];
    let run = ["run", "nextest", "--", "--retries", "1"];
    for ran in ["0 cached, 3 ran, 0 failed", "2 cached, 1 ran, 0 failed"] {
        workspace
            .cachew_env(&run, &env)
            .assert_ok(&[ran, "not caching nextest other"]);
    }

    let slow = "#[test]\nfn works() { std::thread::sleep(std::time::Duration::from_secs(30)); }\n";
    workspace.write("other/src/lib.rs", slow);
    let config = "[profile.default]\nslow-timeout = { period = \"2s\", terminate-after = 1 }\n";
    workspace.write(".config/nextest.toml", config);
    for ran in ["0 cached, 3 ran, 1 failed", "2 cached, 1 ran, 1 failed"] {
        let output = workspace.cachew(&["run", "nextest"]);
        assert!(!output.success, "a timeout is a failure");
        output.assert_has(&[ran, "failed: nextest other"]);
    }

    // The first test uses up the global timeout. The others never run, so nothing may be cached.
    workspace.write("other/src/lib.rs", "#[test]\nfn works() {}\n");
    workspace.write("app/src/main.rs", &format!("fn main() {{}}\n{slow}"));
    let config = "[profile.default]\nglobal-timeout = \"2s\"\n";
    workspace.write(".config/nextest.toml", config);
    for _ in 0..2 {
        let output = workspace.cachew(&["run", "nextest", "--", "-j1"]);
        assert!(!output.success, "a timeout is a failure");
        output.assert_has(&["0 cached, 3 ran, 1 failed"]);
    }
}

/// The names of the suites and the total number of tests in a report.
fn suites(report: &str) -> (Vec<&str>, &str) {
    let mut names: Vec<_> = report
        .split("<testsuite name=\"")
        .skip(1)
        .map(|suite| suite.split('"').next().unwrap())
        .collect();
    names.sort_unstable();
    let total = report.split(" tests=\"").nth(1).unwrap();
    (names, total.split('"').next().unwrap())
}

#[test]
fn the_junit_report_has_the_tests_of_cached_packages() {
    if !has_nextest() {
        return;
    }
    let workspace = workspace();
    let config = "[profile.ci.junit]\npath = \"junit.xml\"\nstore-success-output = true\n[profile.nightly]\ninherits = \"ci\"\n";
    workspace.write(".config/nextest.toml", config);
    // Output that looks like a report must not confuse it.
    let test = "#[test]\nfn works() { println!(\"</testsuite><testsuite name=\\\"x\\\">\"); }\n";
    workspace.write("other/src/lib.rs", test);
    let all = vec!["app::bin/app", "core", "other"];
    for profile in ["ci", "nightly"] {
        let path = workspace
            .path()
            .join(format!("target/nextest/{profile}/junit.xml"));
        let run = ["run", "nextest", "--", "--profile", profile];
        let check = |expected: &str| {
            workspace.cachew(&run).assert_ok(&[expected]);
            let report = fs::read_to_string(&path).unwrap();
            assert_eq!(suites(&report), (all.clone(), "3"), "{report}");
            assert_eq!(report.matches("<testcase ").count(), 3, "{report}");
            assert!(report.contains("&lt;/testsuite&gt;"), "{report}");
        };
        workspace.write("core/src/lib.rs", CORE);
        check("3 ran");
        fs::remove_file(&path).unwrap();
        check("3 cached");
        workspace.write("app/fixture.txt", profile);
        check("2 cached, 1 ran");
        // Each package has its own run of nextest here.
        workspace.write("app/fixture.txt", "isolated");
        let isolated = ["run", "nextest", "--isolated", "--", "--profile", profile];
        workspace.cachew(&isolated).assert_ok(&["3 ran"]);
        let report = fs::read_to_string(&path).unwrap();
        assert_eq!(suites(&report), (all.clone(), "3"), "{report}");

        // Failures are in the report too, but it is not replaced after a build error.
        workspace.write("core/src/lib.rs", &CORE.replace("(one(), 1)", "(one(), 2)"));
        assert!(!workspace.cachew(&run).success, "a test fails");
        let report = fs::read_to_string(&path).unwrap();
        assert!(report.contains(" failures=\"1\""), "{report}");
        assert_eq!(suites(&report), (all.clone(), "3"), "{report}");
        workspace.write("core/src/lib.rs", "broken");
        assert!(!workspace.cachew(&run).success, "the build is broken");
        assert_eq!(fs::read_to_string(&path).unwrap(), report);
    }
}

#[test]
fn the_junit_report_does_not_move_with_the_target_directory() {
    if !has_nextest() {
        return;
    }
    let workspace = workspace();
    let config = "[profile.default.junit]\npath = \"junit.xml\"\n";
    workspace.write(".config/nextest.toml", config);
    let target = TempDir::new().unwrap();
    let env = [("CARGO_BUILD_TARGET_DIR", target.path().to_str().unwrap())];
    for change in ["1", "2"] {
        workspace.write("app/fixture.txt", change);
        workspace
            .cachew_env(&["run", "nextest"], &env)
            .assert_ok(&["0 failed"]);
        let path = workspace.path().join("target/nextest/default/junit.xml");
        let report = fs::read_to_string(path).unwrap();
        assert_eq!(suites(&report).1, "3", "{report}");
    }
    assert!(!target.path().join("nextest").exists(), "the wrong place");
}

const CORE: &str = "pub fn one() -> i32 { 1 }\n#[test]\nfn works() { assert_eq!(one(), 1); }\n";
