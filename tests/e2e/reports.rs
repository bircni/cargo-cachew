use std::fs;

use crate::{
    remote::object_store,
    support::{Workspace, git, workspace},
};

#[test]
fn ci_gets_a_step_summary() {
    let workspace = workspace();
    let file = workspace.cache.path().join("summary.md");
    let env = [("GITHUB_STEP_SUMMARY", file.to_str().unwrap())];
    let read = || fs::read_to_string(&file).unwrap_or_default();
    let run = ["run", "test"];

    workspace
        .cachew_env(&["run", "test", "--dry-run"], &env)
        .assert_ok(&["3 to run"]);
    assert_eq!(read(), "", "nothing ran");

    fs::write(&file, "from another step\n").unwrap();
    workspace.cachew_env(&run, &env).assert_ok(&["3 ran"]);
    let first = read();
    assert!(first.starts_with("from another step\n"), "{first}");
    assert!(first.contains("0 cached, 3 ran, 0 failed"), "{first}");
    assert!(first.contains("no earlier success"), "{first}");

    fs::remove_file(&file).unwrap();
    workspace.write(
        "app/src/main.rs",
        "fn main() {}\n#[test]\nfn broken() { panic!(); }\n",
    );
    assert!(!workspace.cachew_env(&run, &env).success);
    let second = read();
    assert!(second.contains("2 cached, 1 ran, 1 failed"), "{second}");
    assert!(
        second.contains("| <code>test app</code> | ❌ failed |"),
        "{second}"
    );
    assert!(
        second.contains("changed<br><code>app&#58;src/main.rs</code>"),
        "{second}"
    );
    assert!(second.contains("<summary>2 cached</summary>"), "{second}");

    // A problem with the report does not matter for the tasks.
    let missing = [("GITHUB_STEP_SUMMARY", "/missing/folder/file")];
    workspace
        .cachew_env(&["run", "check"], &missing)
        .assert_ok(&["could not write the step summary", "3 ran"]);
}

fn checkout(remote: &str) -> Workspace {
    let workspace = workspace();
    git(workspace.path(), &["init", "-q"]);
    git(workspace.path(), &["remote", "add", "origin", remote]);
    workspace
}

#[test]
fn misses_are_explained_across_checkouts() {
    let (url, _objects) = object_store();
    let run = ["run", "check", "-p", "app"];
    let env = [
        ("CACHEW_S3_BUCKET", "bucket"),
        ("CACHEW_S3_ENDPOINT", url.as_str()),
        ("CACHEW_S3_WRITE", "1"),
        ("AWS_ACCESS_KEY_ID", "id"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
    ];
    let first = checkout("https://example.com/me/tool.git");
    first
        .cachew_env(&run, &env)
        .assert_ok(&["no earlier success"]);

    // Like a new CI machine, this one shares nothing but the bucket.
    let second = checkout("git@example.com:me/tool.git");
    second.write("core/src/lib.rs", "pub fn one() -> i32 { 2 }\n");
    second.write("core/src/extra.rs", "");
    let changes = "(changed: core:src/extra.rs (new), core:src/lib.rs)";
    second.cachew_env(&run, &env).assert_ok(&["1 ran", changes]);

    // Without S3, the same works with a common local cache.
    let third = checkout("https://example.com/me/tool");
    third.write("app/src/main.rs", "fn main() {}\n");
    let shared = [("CACHEW_CACHE_DIR", first.cache.path().to_str().unwrap())];
    third
        .cachew_env(&run, &shared)
        .assert_ok(&["1 ran", "(changed: app:src/main.rs)"]);

    // Another project with the same package names has nothing to do with it.
    let other = checkout("https://example.com/me/other");
    other.write("app/src/main.rs", "fn main() { }\n");
    other
        .cachew_env(&run, &shared)
        .assert_ok(&["1 ran", "no earlier success"]);
}
