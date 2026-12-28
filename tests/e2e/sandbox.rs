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
