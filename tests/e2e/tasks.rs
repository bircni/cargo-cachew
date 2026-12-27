use std::fs;
use std::process::Command;

use tempfile::TempDir;

use crate::support::workspace;

#[test]
fn second_run_is_cached_and_replays_output() {
    let workspace = workspace();
    workspace
        .cachew(&["run", "test"])
        .assert_ok(&["0 cached, 3 ran, 0 failed"]);
    let cached = workspace.cachew(&["run", "test"]);
    cached.assert_ok(&["3 cached, 0 ran, 0 failed"]);
    assert!(
        cached.stdout.contains("test works ... ok"),
        "output is replayed: {}",
        cached.stdout
    );
    let quiet = workspace.cachew(&["run", "test", "--no-replay"]);
    assert!(
        quiet.stdout.is_empty(),
        "nothing is replayed: {}",
        quiet.stdout
    );
}

#[test]
fn failures_are_reported_and_never_cached() {
    let workspace = workspace();
    workspace.write("other/src/lib.rs", "#[test]\nfn works() { panic!(); }\n");
    for ran in [
        "0 cached, 3 ran, 1 failed",
        "2 cached, 1 ran, 1 failed",
        "2 cached, 1 ran, 1 failed",
    ] {
        let output = workspace.cachew(&["run", "test"]);
        assert!(!output.success, "a failing test must fail the run");
        output.assert_has(&[ran, "failed: test other"]);
    }
}

#[test]
fn no_cache_always_runs() {
    let workspace = workspace();
    let extra = "[packages.other]\nno-cache = [\"test\"]\n";
    workspace.write(".cachew.toml", extra);
    for ran in ["0 cached, 2 ran", "1 cached, 1 ran"] {
        workspace
            .cachew(&["run", "test", "check", "-p", "other"])
            .assert_ok(&[ran]);
    }
}

#[test]
fn build_restores_binaries() {
    let workspace = workspace();
    let binary = workspace
        .path()
        .join(format!("target/debug/app{}", std::env::consts::EXE_SUFFIX));
    workspace.cachew(&["run", "build"]).assert_ok(&["3 ran"]);
    fs::remove_dir_all(workspace.path().join("target")).unwrap();
    workspace
        .cachew(&["run", "build"])
        .assert_ok(&["3 cached, 0 ran"]);
    let output = Command::new(binary).output().unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "app 1\n");
}

#[test]
fn custom_tasks_run_per_package() {
    let workspace = workspace();
    let tasks = "[tasks]\ndocs = { command = [\"cargo\", \"doc\", \"--no-deps\", \"-p\", \"{package}\"] }\n";
    workspace.write(".cachew.toml", tasks);
    workspace
        .cachew(&["run", "docs", "--exclude", "app"])
        .assert_ok(&["2 ran"]);
    workspace
        .cachew(&["run", "docs", "--exclude", "app"])
        .assert_ok(&["2 cached"]);
}

#[cfg(unix)]
#[test]
fn misses_go_through_the_rustc_wrapper() {
    use std::os::unix::fs::PermissionsExt as _;

    let workspace = workspace();
    let tools = TempDir::new().unwrap();
    let wrapper = tools.path().join("wrapper");
    let log = tools.path().join("log");
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> '{}'\nexec \"$@\"\n",
        log.display()
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let run = ["run", "check", "-p", "other"];
    let env = [("RUSTC_WRAPPER", wrapper.to_str().unwrap())];
    workspace.cachew_env(&run, &env).assert_ok(&["1 ran"]);
    let calls = fs::read_to_string(log).unwrap();
    assert!(
        calls.contains("--crate-name other"),
        "the wrapper must compile: {calls}"
    );
    workspace.cachew(&run).assert_ok(&["1 cached"]);
}
