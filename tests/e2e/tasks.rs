use std::fs;
use std::process::Command;

#[cfg(unix)]
use tempfile::TempDir;

use crate::support::{Workspace, workspace};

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

/// Sets `core` up to embed its own folder, which ends up in the binary of `app`.
fn embed_folder(workspace: &Workspace) {
    let core = "pub fn one() -> i32 { 1 }\npub const DIR: &str = env!(\"CARGO_MANIFEST_DIR\");\n";
    workspace.write("core/src/lib.rs", core);
    let app = "fn main() { println!(\"{}\", core_lib::DIR); }\n";
    workspace.write("app/src/main.rs", app);
}

#[test]
fn binaries_with_an_embedded_folder_stay_in_that_folder() {
    let (first, second) = (workspace(), workspace());
    let cache = [("CACHEW_CACHE_DIR", first.cache.path().to_str().unwrap())];
    embed_folder(&first);
    embed_folder(&second);
    let run = ["run", "build"];
    first
        .cachew_env(&run, &cache)
        .assert_ok(&["0 cached, 3 ran"]);
    first
        .cachew_env(&run, &cache)
        .assert_ok(&["3 cached, 0 ran"]);
    // The other packages have no such binary and are still shared.
    let output = second.cachew_env(&run, &cache);
    output.assert_ok(&["run build app", "2 cached, 1 ran"]);
    let binary = format!("target/debug/app{}", std::env::consts::EXE_SUFFIX);
    let output = Command::new(second.path().join(binary)).output().unwrap();
    let printed = String::from_utf8(output.stdout).unwrap();
    let folder = second.path().file_name().unwrap().to_str().unwrap();
    assert!(printed.contains(folder), "{printed} must be in {folder}");
    second
        .cachew_env(&run, &cache)
        .assert_ok(&["3 cached, 0 ran"]);
}

#[test]
fn folders_embedded_only_in_tests_do_not_matter() {
    let (first, second) = (workspace(), workspace());
    let cache = [("CACHEW_CACHE_DIR", first.cache.path().to_str().unwrap())];
    let app = "fn main() { println!(\"app {}\", core_lib::one()); }\n#[test]\nfn works() { assert!(!env!(\"CARGO_MANIFEST_DIR\").is_empty()); }\n";
    first.write("app/src/main.rs", app);
    second.write("app/src/main.rs", app);
    let run = ["run", "test", "build"];
    first
        .cachew_env(&run, &cache)
        .assert_ok(&["0 cached, 6 ran"]);
    second
        .cachew_env(&run, &cache)
        .assert_ok(&["6 cached, 0 ran"]);
}

#[test]
fn building_tests_without_running_them_is_not_cached() {
    let workspace = workspace();
    let mut tasks = vec!["test"];
    if crate::support::has_nextest() {
        tasks.push("nextest");
    }
    for task in tasks {
        for _ in 0..2 {
            let target = workspace.path().join("target");
            let _ = std::fs::remove_dir_all(&target);
            workspace
                .cachew(&["run", task, "-p", "other", "--", "--no-run"])
                .assert_ok(&["1 ran", "--no-run is not cached"]);
            assert!(target.is_dir(), "{task} must build the tests");
        }
    }
}
