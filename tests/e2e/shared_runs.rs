use crate::support::{feature_workspace, manifest, workspace};

#[test]
fn tests_see_the_same_features_as_with_cargo_test_workspace() {
    let workspace = feature_workspace();
    workspace
        .cachew(&["run", "test"])
        .assert_ok(&["0 cached, 3 ran, 0 failed"]);
    workspace
        .cachew(&["run", "test"])
        .assert_ok(&["3 cached, 0 ran"]);
    // Alone, `cli` fails, as with `cargo test -p cli`. The success above must not hide that.
    for args in [
        &["run", "test", "-p", "cli"][..],
        &["run", "test", "--isolated"],
    ] {
        let output = workspace.cachew(args);
        assert!(!output.success, "{args:?} must not see the feature");
    }
    // Without the feature in `app`, `cli` must run again although none of its files changed.
    workspace.write(
        "app/Cargo.toml",
        &manifest("app", "[dependencies]\njson = { path = \"../json\" }\n"),
    );
    let output = workspace.cachew(&["run", "test"]);
    assert!(!output.success, "the feature is gone");
    output.assert_has(&["run test cli (changed: manifest:app)", "stopped early"]);
}

#[test]
fn cached_packages_are_skipped_inside_a_shared_run() {
    let workspace = feature_workspace();
    workspace.cachew(&["run", "test"]).assert_ok(&["3 ran"]);
    let test = "//! ```\n//! json::pretty();\n//! ```\n#[test]\nfn renamed() { json::pretty(); }\n";
    workspace.write("cli/src/lib.rs", test);
    let output = workspace.cachew(&["run", "test", "--no-replay"]);
    output.assert_ok(&[
        "cached test app",
        "run test cli",
        "2 cached, 1 ran",
        "Skipped (cached)",
    ]);
    assert!(
        output.stdout.contains("test renamed ... ok"),
        "{}",
        output.stdout
    );
    assert!(
        !output.stdout.contains("test works"),
        "app must be skipped: {}",
        output.stdout
    );
    let stdout = output.stdout.replace('\\', "/");
    assert_eq!(stdout.matches("cli/src/lib.rs - (line 1)").count(), 1);
    assert!(
        !stdout.contains("app/src/lib.rs - "),
        "app doctests must be skipped"
    );
}

#[test]
fn failing_doctests_and_crashes_belong_to_their_package() {
    let workspace = feature_workspace();
    workspace.write("app/src/lib.rs", "//! ```\n//! panic!();\n//! ```\n");
    workspace.write("json/src/lib.rs", "#[cfg(feature = \"pretty\")]\npub fn pretty() {}\n#[test]\nfn crash() { std::process::abort(); }\n");
    let output = workspace.cachew(&["run", "test"]);
    assert!(!output.success, "two packages fail");
    output.assert_has(&["2 failed", "failed: test app", "failed: test json"]);
    let again = workspace.cachew(&["run", "test"]);
    again.assert_has(&["cached test cli", "1 cached, 2 ran, 2 failed"]);
}

#[test]
fn build_errors_cache_nothing() {
    let workspace = workspace();
    workspace.write("other/src/lib.rs", "broken\n");
    for _ in 0..2 {
        let output = workspace.cachew(&["run", "test"]);
        assert!(!output.success, "the build is broken");
        output.assert_has(&["0 cached, 3 ran, 1 failed", "stopped early"]);
    }
}

#[test]
fn a_custom_runner_turns_shared_runs_off() {
    let workspace = workspace();
    let config = "[target.'cfg(unix)']\nrunner = [\"env\"]\n[target.'cfg(windows)']\nrunner = [\"cmd\", \"/c\"]\n";
    workspace.write(".cargo/config.toml", config);
    workspace
        .cachew(&["run", "test"])
        .assert_ok(&["one by one", "3 ran"]);
    workspace.cachew(&["run", "test"]).assert_ok(&["3 cached"]);
}

#[test]
fn tests_that_run_cargo_do_not_see_the_hooks() {
    let workspace = workspace();
    let test = "#[test]\nfn works() { assert!(std::env::var_os(\"RUSTDOC\").is_none()); }\n";
    workspace.write("other/src/lib.rs", test);
    workspace.cachew(&["run", "test"]).assert_ok(&["3 ran"]);
}
