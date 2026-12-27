use std::fs;
use std::process::Command;

use tempfile::TempDir;

use crate::support::{git, manifest, workspace};

#[test]
fn a_change_reruns_only_dependents() {
    let workspace = workspace();
    workspace.cachew(&["run", "test"]).assert_ok(&[]);
    workspace.write("core/src/lib.rs", "pub fn one() -> i32 { 2 }\n");
    let dry = workspace.cachew(&["run", "test", "--dry-run"]);
    dry.assert_ok(&[
        "run test core (changed: core:src/lib.rs)",
        "run test app (changed: core:src/lib.rs)",
        "cached test other",
        "1 cached, 2 to run",
    ]);
    workspace
        .cachew(&["run", "test"])
        .assert_ok(&["1 cached, 2 ran"]);
    // Going back finds the old entries again.
    workspace.write(
        "core/src/lib.rs",
        "pub fn one() -> i32 { 1 }\n#[test]\nfn works() { assert_eq!(one(), 1); }\n",
    );
    workspace
        .cachew(&["run", "test"])
        .assert_ok(&["3 cached, 0 ran"]);
}

#[test]
fn a_dependency_can_share_name_and_version_with_a_member() {
    let workspace = workspace();
    let remote = TempDir::new().unwrap();
    fs::create_dir_all(remote.path().join("src")).unwrap();
    fs::write(remote.path().join("Cargo.toml"), manifest("core", "")).unwrap();
    fs::write(remote.path().join("src/lib.rs"), "").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &["commit", "-q", "-m", "one"],
    ] {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(remote.path())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }
    let path = remote.path().to_string_lossy().replace('\\', "/");
    let url = format!("file:///{}", path.trim_start_matches('/'));
    let dependency =
        format!("[dependencies]\nremote = {{ git = \"{url}\", package = \"core\" }}\n");
    workspace.write("other/Cargo.toml", &manifest("other", &dependency));
    let env = [("CARGO_NET_OFFLINE", "false")];
    for ran in ["6 ran, 0 failed", "6 cached, 0 ran"] {
        workspace
            .cachew_env(&["run", "test", "check"], &env)
            .assert_ok(&[ran]);
    }
}

#[test]
fn local_packages_with_the_same_name_are_told_apart() {
    let workspace = workspace();
    let outside = TempDir::new().unwrap();
    fs::create_dir_all(outside.path().join("src")).unwrap();
    let two = manifest("core", "").replace("0.1.0", "0.2.0");
    fs::write(outside.path().join("Cargo.toml"), two).unwrap();
    fs::write(outside.path().join("src/lib.rs"), "").unwrap();
    let path = outside.path().to_string_lossy().replace('\\', "/");
    let dependencies = format!(
        "[dependencies]\ncore-lib = {{ path = \"../core\", package = \"core\" }}\ntwo = {{ path = \"{path}\", package = \"core\" }}\n"
    );
    workspace.write("app/Cargo.toml", &manifest("app", &dependencies));
    let run = ["run", "check", "-p", "app"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    fs::write(outside.path().join("src/lib.rs"), "// changed").unwrap();
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "changed: core@0.2.0:src/lib.rs"]);
    workspace.write("core/src/lib.rs", "pub fn one() -> i32 { 3 }\n");
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "changed: core@0.1.0:src/lib.rs"]);
}

#[test]
fn arguments_flags_and_toolchain_settings_are_inputs() {
    let workspace = workspace();
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace
        .cachew(&["run", "check", "-p", "other", "--", "--tests"])
        .assert_ok(&["1 ran"]);
    workspace
        .cachew_env(&run, &[("RUSTFLAGS", "--cfg x")])
        .assert_ok(&["1 ran", "env:RUSTFLAGS"]);
    workspace.write(
        ".cargo/config.toml",
        "[build]\nrustflags = [\"--cfg\", \"y\"]\n",
    );
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "cargo-config:0"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
}

#[test]
fn dependents_inherit_declared_inputs() {
    let workspace = workspace();
    workspace.write("proto/a.txt", "1");
    let extra = "[packages.core]\ninputs = [\"../proto/*.txt\"]\nenv = [\"MY_*\"]\n";
    workspace.write(".cachew.toml", extra);
    let run = ["run", "check", "-p", "app"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace.write("proto/a.txt", "2");
    workspace.cachew(&run).assert_ok(&["1 ran", "core:input:"]);
    workspace
        .cachew_env(&run, &[("MY_VAR", "1")])
        .assert_ok(&["1 ran", "env:MY_VAR"]);
}

#[test]
fn ignored_files_do_not_count_unless_tracked() {
    let workspace = workspace();
    let git = |args: &[&str]| git(workspace.path(), args);
    git(&["init", "-q"]);
    workspace.write(".gitignore", "target\n*.log\n");
    workspace.write("other/tracked.log", "1");
    git(&["add", "-f", "other/tracked.log"]);
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.write("other/ignored.log", "1");
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace.write("other/tracked.log", "2");
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "changed: other:tracked.log"]);
}

#[test]
fn results_are_dropped_when_inputs_change_during_the_run() {
    let workspace = workspace();
    let test = "#[test]\nfn works() { std::fs::write(\"out.txt\", std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos().to_string()).unwrap(); }\n";
    workspace.write("other/src/lib.rs", test);
    for _ in 0..2 {
        workspace
            .cachew(&["run", "test", "-p", "other"])
            .assert_ok(&["1 ran", "inputs changed"]);
    }
}

#[test]
fn verify_finds_undeclared_inputs() {
    let workspace = workspace();
    workspace.write("secret.txt", "ok");
    let test = "#[test]\nfn works() { assert_eq!(std::fs::read_to_string(\"../secret.txt\").unwrap(), \"ok\"); }\n";
    workspace.write("other/src/lib.rs", test);
    let run = ["run", "test", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace
        .cachew(&["run", "test", "-p", "other", "--verify"])
        .assert_ok(&["1 ran"]);
    workspace.write("secret.txt", "broken");
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    let verified = workspace.cachew(&["run", "test", "-p", "other", "--verify"]);
    assert!(!verified.success, "the stale entry must be reported");
    verified.assert_has(&["its cached success is stale"]);
    assert!(
        !workspace.cachew(&run).success,
        "the stale entry must be gone"
    );
}

#[test]
fn the_git_commit_can_be_declared_as_an_input() {
    let workspace = workspace();
    let git = |args: &[&str]| git(workspace.path(), args);
    workspace.write(".gitignore", "target\n");
    let inputs = "[packages.other]\ninputs = [\"../.git/HEAD\", \"../.git/refs/heads/**/*\"]\n";
    workspace.write(".cachew.toml", inputs);
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    git(&["commit", "-q", "--allow-empty", "-m", "two"]);
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", ".git/refs/heads/"]);
}

#[cfg(unix)]
#[test]
fn symlinks_are_followed_and_broken_ones_turn_caching_off() {
    use std::os::unix::fs::symlink;

    let workspace = workspace();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("data"), "1").unwrap();
    symlink(outside.path(), workspace.path().join("other/link")).unwrap();
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    fs::write(outside.path().join("data"), "2").unwrap();
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "changed: other:link/data"]);

    symlink("nowhere", workspace.path().join("other/broken")).unwrap();
    for _ in 0..2 {
        workspace
            .cachew(&run)
            .assert_ok(&["1 ran", "caching is off"]);
    }
}
