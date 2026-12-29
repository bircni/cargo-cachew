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

/// `core` includes a file from outside of it, and `app` uses that through `core`.
fn including_workspace() -> crate::support::Workspace {
    let workspace = workspace();
    workspace.write("shared/a b.txt", "ok");
    let core = "pub fn one() -> i32 { TEXT.len() as i32 }\npub const TEXT: &str = include_str!(\"../../shared/a b.txt\");\n#[test]\nfn works() { assert_eq!(TEXT, \"ok\"); }\n";
    workspace.write("core/src/lib.rs", core);
    workspace
}

#[test]
fn included_files_count_without_being_declared() {
    let workspace = including_workspace();
    let run = ["run", "test"];
    workspace.cachew(&run).assert_ok(&["3 ran"]);
    workspace.cachew(&run).assert_ok(&["3 cached"]);
    workspace.write("shared/a b.txt", "broken");
    let output = workspace.cachew(&run);
    assert!(!output.success, "the test must see the change");
    output.assert_has(&[
        "run test core (changed: included file:shared/a b.txt)",
        "run test app (changed: included file:shared/a b.txt)",
        "1 cached, 2 ran, 1 failed",
    ]);
    // The results for both states are kept.
    workspace.write("shared/a b.txt", "ok");
    workspace.cachew(&run).assert_ok(&["3 cached"]);
    fs::remove_file(workspace.path().join("shared/a b.txt")).unwrap();
    assert!(!workspace.cachew(&run).success, "the build is broken");
}

#[test]
fn files_that_only_the_compiler_knows_count_for_every_task() {
    let workspace = workspace();
    // The path is not a literal, so it is not visible in the source code.
    let core = "pub fn one() -> i32 { TEXT.len() as i32 }\npub const TEXT: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../shared/a b.txt\"));\n";
    workspace.write("core/src/lib.rs", core);
    let mut tasks = vec!["check", "clippy", "build"];
    if crate::support::has_nextest() {
        tasks.push("nextest");
    }
    for task in tasks {
        // Only the dependent, so that nothing else can find the file for it.
        let run = ["run", task, "-p", "app"];
        workspace.write("shared/a b.txt", "ok");
        workspace.cachew(&run).assert_ok(&["1 ran"]);
        workspace.cachew(&run).assert_ok(&["1 cached"]);
        workspace.write("shared/a b.txt", "changed");
        workspace
            .cachew(&run)
            .assert_ok(&["1 ran", "changed: compiled file:shared/a b.txt"]);
        // The results for both states are kept.
        workspace.write("shared/a b.txt", "ok");
        workspace.cachew(&run).assert_ok(&["1 cached"]);
    }
}

#[test]
fn included_files_belong_to_their_own_checkout() {
    // Both files are outside of the workspace, but in the same place relative to it.
    let cache = TempDir::new().unwrap();
    let checkout = |text: &str| {
        let outer = TempDir::new().unwrap();
        fs::write(outer.path().join("literal.txt"), "ok").unwrap();
        fs::write(outer.path().join("compiled.txt"), text).unwrap();
        let root = outer.path().join("ws");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            manifest("one", "").replace("edition", "publish = false\nedition"),
        )
        .unwrap();
        let test = "#[test]\nfn works() {\n    assert_eq!(include_str!(\"../../literal.txt\"), \"ok\");\n    assert_eq!(include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../compiled.txt\")), \"ok\");\n}\n";
        fs::write(root.join("src/lib.rs"), test).unwrap();
        (outer, root)
    };
    let run = |root: &std::path::Path| {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-cachew"))
            .args(["cachew", "run", "test"])
            .current_dir(root)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("GITHUB_STEP_SUMMARY")
            .env("CACHEW_CACHE_DIR", cache.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.success(), text)
    };
    let (_first, root) = checkout("ok");
    let (success, text) = run(&root);
    assert!(success, "{text}");
    let (_second, root) = checkout("ok");
    let (_, text) = run(&root);
    assert!(text.contains("1 cached"), "{text}");
    let (_third, root) = checkout("broken");
    let (success, text) = run(&root);
    assert!(!success, "{text}");
}

#[test]
fn files_that_only_rustdoc_includes_count() {
    let workspace = workspace();
    let example = |value: u8| format!("```\nassert_eq!(1, {value});\n```\n");
    workspace.write("README.md", &example(1));
    let lib = "#[cfg(doctest)]\n#[doc = include_str!(\"../../README.md\")]\nstruct Readme;\n";
    workspace.write("other/src/lib.rs", lib);
    let run = ["run", "test", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace.write("README.md", &example(2));
    let output = workspace.cachew(&run);
    assert!(!output.success, "the example is broken");
    output.assert_has(&["changed: included file:README.md"]);
}

#[test]
fn included_files_in_the_target_directory_count() {
    let workspace = workspace();
    workspace.write("target/prog.bin", "ok");
    workspace.write("target/other.bin", "ok");
    let test = "#[test]\nfn works() {\n    assert_eq!(include_str!(\"../../target/prog.bin\"), \"ok\");\n    assert_eq!(include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../target/other.bin\")), \"ok\");\n}\n";
    workspace.write("other/src/lib.rs", test);
    let run = ["run", "test", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    for file in ["target/prog.bin", "target/other.bin"] {
        workspace.write(file, "broken");
        assert!(!workspace.cachew(&run).success, "{file} has changed");
        workspace.write(file, "ok");
        workspace.cachew(&run).assert_ok(&["1 cached"]);
    }
}

#[test]
fn dep_info_is_found_in_nested_target_directories() {
    let workspace = workspace();
    workspace.write("shared.txt", "1");
    let include = "pub const A: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../shared.txt\"));\n";
    workspace.write("other/src/lib.rs", include);
    let config = "[tasks.nested]\ncommand = [\"cargo\", \"check\", \"--target-dir\", \"target/miri/platform\", \"-p\", \"{package}\"]\n";
    workspace.write(".cachew.toml", config);
    let run = ["run", "nested", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace.write("shared.txt", "2");
    workspace.cachew(&run).assert_ok(&["1 ran"]);
}

#[test]
fn ignored_files_from_build_scripts_are_no_inputs() {
    let workspace = workspace();
    git(workspace.path(), &["init", "-q"]);
    workspace.write(".gitignore", "target\ngen.rs\n");
    let build = "fn main() { println!(\"cargo::rerun-if-changed=build.rs\"); std::fs::write(\"gen.rs\", \"pub const A: u8 = 1;\").unwrap(); }\n";
    workspace.write("other/build.rs", build);
    workspace.write("other/src/lib.rs", "include!(\"../gen.rs\");\n");
    let run = ["run", "check", "-p", "other"];
    let output = workspace.cachew(&run);
    output.assert_ok(&["1 ran"]);
    assert!(!output.stderr.contains("not caching"), "{}", output.stderr);
    // Like a new checkout.
    fs::remove_file(workspace.path().join("other/gen.rs")).unwrap();
    fs::remove_dir_all(workspace.path().join("target")).unwrap();
    workspace.cachew(&run).assert_ok(&["1 cached"]);
}

#[test]
fn patterns_see_new_folders() {
    let workspace = workspace();
    workspace.write("data/one/a.txt", "1");
    let config = "[packages.other]\ninputs = [\"../data/*\"]\n";
    workspace.write(".cachew.toml", config);
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.write("data/one/a.txt", "2");
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace.write("data/two/a.txt", "1");
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "other:input:../data/two/ (new)"]);
}

#[test]
fn included_files_that_are_ignored_by_git_count() {
    let workspace = workspace();
    git(workspace.path(), &["init", "-q"]);
    workspace.write(".gitignore", "target\n*.gen\n");
    workspace.write("other/src/a.gen", "1");
    workspace.write(
        "other/src/lib.rs",
        "pub const A: &str = include_str!(\"a.gen\");\n",
    );
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace.write("other/src/a.gen", "2");
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "included file:other/src/a.gen"]);
}

#[test]
fn a_dry_run_points_out_patterns_without_files() {
    let workspace = workspace();
    workspace.write("data/a.txt", "1");
    let config =
        "inputs = [\"data/*.txt\", \"dta/*.txt\"]\n[packages.core]\ninputs = [\"../data\"]\n";
    workspace.write(".cachew.toml", config);
    let output = workspace.cachew(&["run", "check", "--dry-run"]);
    output.assert_ok(&[
        "warning: `dta/*.txt` in inputs matches no file",
        "warning: `../data` in packages.core.inputs matches no file",
    ]);
    assert!(!output.stderr.contains("`data/*.txt`"), "{}", output.stderr);
    // Files can be missing on purpose, so normal runs stay quiet.
    let output = workspace.cachew(&["run", "check"]);
    output.assert_ok(&["3 ran"]);
    assert!(!output.stderr.contains("matches no"), "{}", output.stderr);
}

#[test]
fn inputs_of_one_task_are_not_inherited() {
    let workspace = workspace();
    workspace.write("data/a.txt", "1");
    let config = "[packages.core.tasks.test]\ninputs = [\"../data/*\"]\nenv = [\"MY_VAR\"]\n";
    workspace.write(".cachew.toml", config);
    let test = ["run", "test"];
    let check = ["run", "check"];
    workspace.cachew(&test).assert_ok(&["3 ran"]);
    workspace.cachew(&check).assert_ok(&["3 ran"]);
    workspace.write("data/a.txt", "2");
    workspace.cachew(&check).assert_ok(&["3 cached"]);
    workspace.cachew(&test).assert_ok(&[
        "2 cached, 1 ran",
        "run test core (changed: core:input:../data/a.txt)",
    ]);
    workspace
        .cachew_env(&test, &[("MY_VAR", "1")])
        .assert_ok(&["2 cached, 1 ran", "run test core (changed: env:MY_VAR"]);
}

#[test]
fn what_build_scripts_watch_counts() {
    let workspace = workspace();
    let script = "fn main() {\n    println!(\"cargo::rerun-if-changed=../version.txt\");\n    println!(\"cargo::rerun-if-changed=../assets\");\n    println!(\"cargo::rerun-if-changed=../.git/HEAD\");\n    println!(\"cargo::rerun-if-changed=src\");\n    println!(\"cargo::rerun-if-env-changed=MY_VERSION\");\n    let file = std::fs::read_to_string(\"../version.txt\").unwrap();\n    println!(\"cargo::rustc-env=SHOWN={}\", std::env::var(\"MY_VERSION\").unwrap_or(file));\n}\n";
    workspace.write("core/build.rs", script);
    workspace.write("version.txt", "1");
    workspace.write("assets/a.txt", "1");
    workspace.write(".git/HEAD", "1");
    // Only the dependent, so that it has to learn about the build script of another package.
    let run = ["run", "build", "-p", "app"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace
        .cachew_env(&run, &[("MY_VERSION", "2")])
        .assert_ok(&["1 ran", "changed: build script variable:MY_VERSION"]);
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace.write("version.txt", "2");
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "changed: compiled file:version.txt"]);
    workspace.write("assets/new.txt", "1");
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "changed: compiled file:assets/"]);
    // Otherwise, every commit would run everything again.
    workspace.write(".git/HEAD", "2");
    workspace.cachew(&run).assert_ok(&["1 cached"]);
}

#[test]
fn only_inherited_parts_of_the_workspace_manifest_count() {
    let workspace = workspace();
    let root = "[workspace]\nmembers = [\"core\", \"app\", \"other\"]\nresolver = \"3\"\n[workspace.package]\ndescription = \"one\"\n[workspace.dependencies]\ncore-lib = { path = \"core\", package = \"core\" }\n[workspace.lints.rust]\nunused = \"warn\"\n";
    workspace.write("Cargo.toml", root);
    let core = manifest("core", "description.workspace = true\n");
    workspace.write("core/Cargo.toml", &core);
    let app = manifest(
        "app",
        "[dependencies]\ncore-lib.workspace = true\n[lints]\nworkspace = true\n",
    );
    workspace.write("app/Cargo.toml", &app);
    workspace.write(
        "core/src/lib.rs",
        "pub fn one() -> i32 { 1 }\n#[test]\nfn works() { assert_eq!(env!(\"CARGO_PKG_DESCRIPTION\"), \"one\"); }\n",
    );
    let check = ["run", "check"];
    workspace.cachew(&check).assert_ok(&["3 ran"]);
    let expect = |from: &str, to: &str, expected: &[&str]| {
        assert!(root.contains(from), "{from}");
        workspace.write("Cargo.toml", &root.replace(from, to));
        workspace.cachew(&check).assert_ok(expected);
        workspace.write("Cargo.toml", root);
        workspace.cachew(&check).assert_ok(&["3 cached"]);
    };
    expect("resolver", "# comment\nresolver", &["3 cached"]);
    expect(
        "\"one\"",
        "\"two\"",
        &["1 cached, 2 ran", "changed: inherited:package.description"],
    );
    expect(
        "\"warn\"",
        "\"allow\"",
        &[
            "2 cached, 1 ran",
            "run check app (changed: inherited:lints)",
        ],
    );
    expect(
        "resolver = \"3\"",
        "resolver = \"2\"",
        &["3 ran", "changed: workspace settings"],
    );

    // Tests see such a change like with plain Cargo.
    workspace.cachew(&["run", "test"]).assert_ok(&["3 ran"]);
    workspace.write("Cargo.toml", &root.replace("\"one\"", "\"two\""));
    assert!(
        !workspace.cachew(&["run", "test"]).success,
        "the test sees the description"
    );
    workspace.write("Cargo.toml", root);

    // Code that reads the file itself depends on all of it.
    workspace.write(
        "other/src/lib.rs",
        "#[test]\nfn works() { std::fs::read(\"../Cargo.toml\").unwrap(); }\n",
    );
    workspace.cachew(&check).assert_ok(&["1 ran"]);
    workspace.write("Cargo.toml", &format!("{root}# comment\n"));
    workspace.cachew(&check).assert_ok(&[
        "2 cached, 1 ran",
        "run check other (changed: workspace:Cargo.toml)",
    ]);

    // Cargo has lints for this file, which can be errors.
    workspace.write(".cargo/config.toml", "[build]\nwarnings = \"deny\"\n");
    workspace.write(
        "Cargo.toml",
        &root.replace("[workspace.lints.rust]\nunused = \"warn\"\n", ""),
    );
    workspace.write(
        "app/Cargo.toml",
        &app.replace("[lints]\nworkspace = true\n", ""),
    );
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.write("Cargo.toml", root);
    workspace
        .cachew(&run)
        .assert_has(&["changed: workspace:Cargo.toml", "1 ran"]);
}
