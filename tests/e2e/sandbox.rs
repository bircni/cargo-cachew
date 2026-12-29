use std::process::Command;

use crate::support::{Output, Workspace, has_nextest, workspace};

/// `other` reads a file from outside of it, and looks for one that does not exist.
fn reading_workspace() -> Workspace {
    let workspace = workspace();
    workspace.write("docs/a [1].md", "ok");
    let test = "#[test]\nfn works() {\n    assert_eq!(std::fs::read_to_string(\"../docs/a [1].md\").unwrap(), \"ok\");\n    let _ = std::fs::read(\"../optional/b.txt\");\n    let _ = std::fs::read(\"src/lib.rs\");\n    std::fs::write(\"../target/out\", \"\").unwrap();\n    let _ = std::fs::read(\"../target/out\");\n}\n";
    workspace.write("other/src/lib.rs", test);
    workspace
}

/// The tools are not available everywhere. CI sets a variable to not skip these tests.
fn is_supported() -> bool {
    if cfg!(target_os = "linux") {
        let found = Command::new("strace").arg("-V").output().is_ok();
        assert!(
            found || std::env::var_os("REQUIRE_STRACE").is_none(),
            "strace is missing"
        );
        return found;
    }
    cfg!(target_os = "macos")
}

/// The configuration that a run suggests.
fn suggestion(output: &Output) -> String {
    let lines = output.stderr.lines();
    let lines = lines.skip_while(|line| !line.starts_with("[packages."));
    let mut lines: Vec<_> = lines.take_while(|line| *line != "]").collect();
    lines.push("]");
    lines.join("\n")
}

#[test]
fn the_sandbox_finds_undeclared_files() {
    if !is_supported() {
        return;
    }
    let mut tasks = vec!["test"];
    // There, it cannot tell the tests apart.
    if cfg!(target_os = "linux") && has_nextest() {
        tasks.push("nextest");
    }
    for task in tasks {
        let workspace = reading_workspace();
        let run = ["run", task];
        let sandbox = ["run", task, "--sandbox"];
        workspace.cachew(&run).assert_ok(&["3 ran"]);
        // Cached results do not hide anything.
        let output = workspace.cachew(&sandbox);
        assert!(!output.success, "a file is not declared");
        output.assert_has(&[
            "0 cached, 3 ran, 1 failed",
            &format!("failed: {task} other (undeclared inputs, see above)"),
            &format!("[packages.other.tasks.{task}]"),
            "\"../docs/a [[]1[]].md\",",
        ]);
        let config = suggestion(&output);
        assert_eq!(
            config.contains("\"../optional/b.txt\", # does not exist"),
            cfg!(target_os = "linux"),
            "{config}"
        );
        assert_eq!(output.stderr.matches("[packages.").count(), 1);
        assert!(!config.contains("target"), "{config}");
        assert!(!config.contains("lib.rs"), "{config}");

        // The suggestion can be used as it is.
        workspace.write(".cachew.toml", &config);
        workspace
            .cachew(&sandbox)
            .assert_ok(&["0 cached, 3 ran, 0 failed"]);
        workspace.cachew(&run).assert_ok(&["3 cached"]);
        workspace.write("docs/a [1].md", "changed");
        let output = workspace.cachew(&run);
        assert!(!output.success, "the test must see the change");
        output.assert_has(&["2 cached, 1 ran, 1 failed"]);
    }
}

#[test]
fn the_sandbox_is_only_for_tests() {
    let workspace = workspace();
    let output = workspace.cachew(&["run", "check", "--sandbox"]);
    assert!(!output.success, "there is nothing to watch");
    output.assert_has(&["--sandbox only works with the tasks `test` and `nextest`"]);
}

/// Runs one test of `other` in the sandbox.
fn watch(workspace: &Workspace, body: &str) -> Output {
    let test = format!("#[test]\nfn works() {{ {body} }}\n");
    workspace.write("other/src/lib.rs", &test);
    workspace.cachew(&["run", "test", "-p", "other", "--sandbox"])
}

#[test]
fn the_sandbox_finds_listed_folders() {
    if !is_supported() {
        return;
    }
    let workspace = workspace();
    workspace.write("data/1.sql", "");
    let body = "assert_eq!(std::fs::read_dir(\"../data\").unwrap().count(), 1);";
    let output = watch(&workspace, body);
    assert!(!output.success, "the folder is not declared");
    output.assert_has(&["\"../data/*\", # lists this folder"]);
    workspace.write(".cachew.toml", &suggestion(&output));
    watch(&workspace, body).assert_ok(&["0 failed"]);
    workspace.write("data/2.sql", "");
    let output = workspace.cachew(&["run", "test", "-p", "other"]);
    assert!(!output.success, "there is a new file");
}

#[test]
fn the_sandbox_finds_files_that_are_read_and_written() {
    if !is_supported() {
        return;
    }
    let workspace = workspace();
    workspace.write("data/db", "1");
    workspace.write("data/golden", "1");
    let output = watch(
        &workspace,
        "use std::{fs, io::Read}; let mut file = fs::File::options().read(true).write(true).create(true).open(\"../data/db\").unwrap(); file.read_to_string(&mut String::new()).unwrap(); let old = fs::read(\"../data/golden\").unwrap(); fs::write(\"../data/golden\", old).unwrap(); fs::write(\"../data/new\", \"\").unwrap(); fs::read(\"../data/new\").unwrap(); panic!();",
    );
    // It is one failure, also if the test fails for another reason.
    output.assert_has(&["\"../data/db\",", "\"../data/golden\",", "1 ran, 1 failed"]);
    assert!(!output.stderr.contains("data/new"), "{}", output.stderr);
}

#[test]
fn the_sandbox_knows_what_is_in_the_key() {
    if !is_supported() {
        return;
    }
    let workspace = workspace();
    workspace.write(".cargo/config.toml", "[net]\noffline = true\n");
    workspace.write("real.txt", "1");
    #[cfg(unix)]
    std::os::unix::fs::symlink("../real.txt", workspace.path().join("other/link.txt")).unwrap();
    let body = "for file in [\"link.txt\", \"../.cargo/config.toml\", \"../Cargo.toml\"] { std::fs::read(file).unwrap(); }";
    watch(&workspace, body).assert_ok(&["1 ran, 0 failed"]);
}

#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_finds_missing_files_that_git_ignores() {
    if !is_supported() {
        return;
    }
    let workspace = workspace();
    crate::support::git(workspace.path(), &["init", "-q"]);
    workspace.write(".gitignore", "target\n.env\n");
    let body = "assert!(std::fs::read(\".env\").is_err()); let _ = std::fs::read(\"not-ignored\");";
    let output = watch(&workspace, body);
    assert!(!output.success, "a new file would not be noticed");
    output.assert_has(&["\".env\", # does not exist"]);
    assert!(!output.stderr.contains("not-ignored"), "{}", output.stderr);
    workspace.write(".cachew.toml", &suggestion(&output));
    watch(&workspace, body).assert_ok(&["0 failed"]);
    workspace.write("other/.env", "");
    assert!(
        !workspace.cachew(&["run", "test", "-p", "other"]).success,
        "the file exists now"
    );
}

#[test]
fn the_sandbox_finds_files_next_to_the_workspace() {
    if !is_supported() {
        return;
    }
    let outer = tempfile::TempDir::new().unwrap();
    // The names of temporary folders can be links, but tests see the real ones.
    let repository = outer.path().canonicalize().unwrap();
    let root = repository.join("src-tauri");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(repository.join("other/target")).unwrap();
    std::fs::write(repository.join("data.txt"), "ok").unwrap();
    std::fs::write(repository.join("other/target/CACHEDIR.TAG"), "").unwrap();
    std::fs::write(repository.join("other/target/out"), "").unwrap();
    std::fs::write(root.join("Cargo.toml"), crate::support::manifest("one", "")).unwrap();
    let test = "#[test]\nfn works() { std::fs::read(\"../data.txt\").unwrap(); std::fs::read(\"../other/target/out\").unwrap(); }\n";
    std::fs::write(root.join("src/lib.rs"), test).unwrap();
    crate::support::git(&repository, &["init", "-q"]);
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-cachew"))
        .args(["cachew", "run", "test", "--sandbox"])
        .current_dir(&root)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("GITHUB_STEP_SUMMARY")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CACHEW_CACHE_DIR", outer.path().join("cache"))
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{shown}");
    assert!(shown.contains("\"../data.txt\","), "{shown}");
    assert!(!shown.contains("other/target"), "{shown}");
}

#[test]
fn the_sandbox_can_declare_what_it_finds() {
    if !is_supported() {
        return;
    }
    let workspace = reading_workspace();
    workspace.write(".cachew.toml", "# kept\nenv = [\"TZ\"]\n");
    workspace
        .cachew(&["run", "test", "--sandbox", "--write"])
        .assert_ok(&["inputs of the tests of other to .cachew.toml", "0 failed"]);
    let config = std::fs::read_to_string(workspace.path().join(".cachew.toml")).unwrap();
    assert!(config.starts_with("# kept\nenv = [\"TZ\"]\n"), "{config}");
    assert!(config.contains("\"../docs/a [[]1[]].md\","), "{config}");
    workspace
        .cachew(&["run", "test", "--sandbox"])
        .assert_ok(&["0 failed"]);
}
