//! Tasks without a package.

use std::fs;

use crate::support::{Workspace, git, workspace};

/// Copies the page, like a build of a web project would do.
const BUILD_PAGE: &str = if cfg!(windows) {
    r#"["cmd", "/c", "(if not exist dist mkdir dist) && copy page.txt dist && echo built"]"#
} else {
    r#"["sh", "-c", "mkdir -p dist && cp page.txt dist/ && echo built"]"#
};

/// `app` embeds a page that a task creates from `web/`.
fn page_workspace() -> Workspace {
    let workspace = workspace();
    git(workspace.path(), &["init", "-q"]);
    workspace.write(".gitignore", "target\nweb/dist\nweb/node_modules\n");
    workspace.write("web/page.txt", "one");
    workspace.write("web/node_modules/x", "1");
    let app = "fn main() { print!(\"{}\", include_str!(\"../../web/dist/page.txt\")); }\n";
    workspace.write("app/src/main.rs", app);
    workspace.write(
        ".cachew.toml",
        &format!("[tasks.web]\nonce = true\ncommand = {BUILD_PAGE}\ndir = \"web\"\noutputs = [\"web/dist\"]\n\n[packages.app.tasks.build]\ndepends-on = [\"web\"]\n"),
    );
    workspace
}

fn page(workspace: &Workspace) -> String {
    let output = std::process::Command::new(workspace.path().join("target/debug/app"))
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn outputs_are_created_first_and_restored() {
    let workspace = page_workspace();
    let run = ["run", "build", "-p", "app"];
    let output = workspace.cachew(&run);
    output.assert_ok(&["run web", "2 ran, 0 failed"]);
    assert!(output.stdout.contains("built"), "{}", output.stdout);
    assert_eq!(page(&workspace), "one");
    // Nothing runs, although the output is gone.
    fs::remove_dir_all(workspace.path().join("web/dist")).unwrap();
    workspace
        .cachew(&run)
        .assert_ok(&["cached web", "2 cached"]);

    workspace.write("web/page.txt", "two");
    let output = workspace.cachew(&run);
    output.assert_ok(&[
        "run web (changed: input file:web/page.txt)",
        "0 cached, 2 ran",
    ]);
    assert_eq!(page(&workspace), "two");
    // Files that git ignores are not inputs, and files of other runs do not stay.
    workspace.write("web/node_modules/x", "2");
    workspace.write("web/dist/old.txt", "");
    workspace.write("web/page.txt", "one");
    workspace.cachew(&run).assert_ok(&["2 cached"]);
    assert_eq!(page(&workspace), "one");
    assert!(!workspace.path().join("web/dist/old.txt").exists());
    // Packages that do not need it do not run it.
    let output = workspace.cachew(&["run", "build", "-p", "other"]);
    output.assert_ok(&["1 ran"]);
    assert!(!output.stderr.contains("web"), "{}", output.stderr);
}

#[test]
fn the_same_outputs_do_not_run_dependents_again() {
    let workspace = page_workspace();
    let run = ["run", "build", "-p", "app"];
    workspace.cachew(&run).assert_ok(&["2 ran"]);
    workspace.write("web/notes.txt", "");
    workspace
        .cachew(&run)
        .assert_ok(&["run web", "cached build app"]);
    let output = workspace.cachew(&["why", "web"]);
    assert_eq!(output.stdout, "web: cached\n");
}

#[test]
fn dry_runs_know_what_would_be_restored() {
    let workspace = page_workspace();
    let run = ["run", "build", "-p", "app"];
    let dry = ["run", "build", "-p", "app", "--dry-run"];
    // The page is included in two ways: by a path in the source code, and by one that only the
    // compiler knows.
    let app = "fn main() { print!(\"{}{}\", include_str!(\"../../web/dist/page.txt\"), include_str!(concat!(env!(\"CARGO_PKG_NAME\"), \"/../../../web/dist/page.txt\"))); }\n";
    workspace.write("app/src/main.rs", app);
    workspace.write("app/src/app/x", "");
    workspace.cachew(&run).assert_ok(&["2 ran"]);
    let output = workspace.path().join("web/dist");
    fs::remove_dir_all(&output).unwrap();
    workspace.cachew(&dry).assert_ok(&["2 cached, 0 to run"]);
    let why = workspace.cachew(&["why", "build", "app", "-p", "app"]);
    assert_eq!(why.stdout, "build app: cached\n");
    assert!(!output.exists(), "nothing may be written");
    // The old output does not count if the task has to run.
    workspace.cachew(&run).assert_ok(&["2 cached"]);
    workspace.write("web/page.txt", "two");
    workspace.cachew(&dry).assert_ok(&["0 cached, 2 to run"]);
}

#[test]
fn failures_stop_dependents() {
    let workspace = page_workspace();
    fs::remove_file(workspace.path().join("web/page.txt")).unwrap();
    let output = workspace.cachew(&["run", "build"]);
    assert!(!output.success, "the page is missing");
    output.assert_has(&[
        "failed: web",
        "failed: build (did not run, because it needs web)",
    ]);
}

#[test]
fn outputs_must_not_replace_other_files() {
    let workspace = page_workspace();
    git(workspace.path(), &["add", "-f", "web/node_modules"]);
    for output in ["web/node_modules", "..", "."] {
        let config = format!(
            "[tasks.web]\nonce = true\ncommand = [\"true\"]\ndir = \"web\"\noutputs = [\"{output}\"]\n"
        );
        workspace.write(".cachew.toml", &config);
        let result = workspace.cachew(&["run", "web"]);
        assert!(!result.success, "{output} must be rejected");
        result.assert_has(&[&format!("the output `{output}`")]);
    }
}

#[test]
fn changes_of_a_needed_task_affect_its_users() {
    let workspace = page_workspace();
    git(workspace.path(), &["add", "."]);
    git(workspace.path(), &["commit", "-q", "-m", "one"]);
    let affected = ["affected", "--base", "HEAD"];
    workspace.cachew(&["run", "build"]).assert_ok(&[]);
    let output = workspace.cachew(&affected);
    output.assert_ok(&[]);
    assert_eq!(output.stdout, "", "{}", output.stderr);
    workspace.write("web/page.txt", "two");
    assert_eq!(workspace.cachew(&affected).stdout, "app\n");
}

/// Tools such as `npm` are scripts there.
#[cfg(windows)]
#[test]
fn commands_can_be_scripts_on_windows() {
    let workspace = workspace();
    workspace.write("tools/web-tool.cmd", "@echo off\r\necho got %1\r\n");
    workspace.write(
        ".cachew.toml",
        "[tasks.web]\nonce = true\ncommand = [\"web-tool\", \"build\"]\ndir = \"tools\"\n",
    );
    let old = std::env::var_os("PATH").unwrap_or_default();
    let tools = [workspace.path().join("tools")];
    let path = std::env::join_paths(tools.into_iter().chain(std::env::split_paths(&old))).unwrap();
    let output = workspace.cachew_env(&["run", "web"], &[("PATH", path.to_str().unwrap())]);
    output.assert_ok(&["1 ran"]);
    assert!(output.stdout.contains("got build"), "{}", output.stdout);
}
