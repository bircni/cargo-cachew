use crate::support::{Workspace, git, workspace};

/// A repository with one commit, which the branch `base` stays at.
fn repository() -> Workspace {
    let workspace = workspace();
    workspace.write(".gitignore", "target\nignored\n");
    git(workspace.path(), &["init", "-q"]);
    commit(&workspace);
    git(workspace.path(), &["branch", "base"]);
    workspace
}

fn commit(workspace: &Workspace) {
    git(workspace.path(), &["add", "."]);
    git(workspace.path(), &["commit", "-q", "-m", "change"]);
}

#[track_caller]
fn assert_affected(workspace: &Workspace, expected: &str) {
    let output = workspace.cachew(&["affected", "--base", "base", "--json"]);
    output.assert_ok(&[]);
    assert_eq!(output.stdout.trim(), expected, "{}", output.stderr);
}

#[test]
fn lists_changed_packages_and_their_dependents() {
    let workspace = repository();
    assert_affected(&workspace, "[]");
    // Git does not know this, so the base cannot have it either.
    workspace.write("core/ignored", "1");
    assert_affected(&workspace, "[]");
    // Changes count before and after they are committed.
    workspace.write("core/src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    assert_affected(&workspace, r#"["app","core"]"#);
    commit(&workspace);
    assert_affected(&workspace, r#"["app","core"]"#);
    let output = workspace.cachew(&["affected", "--base", "base"]);
    output.assert_ok(&["affected core (changed: core:src/lib.rs)"]);
    assert_eq!(output.stdout, "app\ncore\n");
    // What happens on the other branch later does not matter.
    git(workspace.path(), &["switch", "-q", "base"]);
    workspace.write("other/src/lib.rs", "// changed\n");
    commit(&workspace);
    git(workspace.path(), &["switch", "-q", "-"]);
    assert_affected(&workspace, r#"["app","core"]"#);
}

#[test]
fn deleted_and_shared_files_affect_packages() {
    let workspace = repository();
    workspace.write("other/data.txt", "1");
    commit(&workspace);
    git(workspace.path(), &["branch", "-f", "base"]);
    std::fs::remove_file(workspace.path().join("other/data.txt")).unwrap();
    assert_affected(&workspace, r#"["other"]"#);
    workspace.write("clippy.toml", "");
    assert_affected(&workspace, r#"["app","core","other"]"#);
}

#[test]
fn a_lock_file_that_is_not_committed_does_not_count() {
    let workspace = repository();
    workspace.write(".gitignore", "target\nignored\nCargo.lock\n");
    commit(&workspace);
    git(workspace.path(), &["branch", "-f", "base"]);
    workspace
        .cachew(&["affected", "--base", "base"])
        .assert_ok(&[]);
    // Cargo would choose another version for the base.
    let lock = workspace.path().join("Cargo.lock");
    let text = std::fs::read_to_string(&lock).unwrap();
    std::fs::write(&lock, format!("# local\n{text}")).unwrap();
    assert_affected(&workspace, "[]");
    let output = workspace.cachew(&["affected", "--base", "base"]);
    output.assert_ok(&["using the current Cargo.lock for the base"]);
}

#[test]
fn runs_only_affected_packages() {
    let workspace = repository();
    workspace.write("other/src/lib.rs", "#[test]\nfn renamed() {}\n");
    for task in ["test", "check"] {
        let run = ["run", task, "--affected", "--base", "base"];
        let output = workspace.cachew(&run);
        output.assert_ok(&[
            &format!("{task} is not affected in app, core"),
            "0 cached, 1 ran, 0 failed",
        ]);
        if task == "test" {
            assert!(
                output.stdout.contains("renamed ... ok"),
                "{}",
                output.stdout
            );
            assert!(!output.stdout.contains("works"), "{}", output.stdout);
        }
        // The results count for normal runs as well.
        workspace
            .cachew(&["run", task])
            .assert_ok(&["1 cached, 2 ran"]);
    }
}

#[test]
fn an_unknown_base_is_an_error() {
    let workspace = repository();
    for base in ["missing", "--output=x"] {
        let output = workspace.cachew(&["affected", &format!("--base={base}")]);
        assert!(!output.success, "{base} must be rejected");
        output.assert_has(&[base]);
    }
    // Nothing is left in the repository.
    let index = workspace.path().join(".git/worktrees");
    assert!(!index.exists(), "the base is checked out elsewhere");
}
