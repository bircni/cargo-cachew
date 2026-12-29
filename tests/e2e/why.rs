use crate::support::workspace;

#[test]
fn shows_what_changed_and_all_inputs() {
    let workspace = workspace();
    let why = ["why", "test", "app"];
    let output = workspace.cachew(&why);
    output.assert_ok(&[]);
    assert_eq!(
        output.stdout,
        "test app: has to run (no earlier success to compare with)\n"
    );
    workspace.cachew(&["run", "test"]).assert_ok(&["3 ran"]);
    assert_eq!(workspace.cachew(&why).stdout, "test app: cached\n");
    for number in 0..5 {
        workspace.write(&format!("core/{number}.txt"), "");
    }
    let output = workspace.cachew(&why);
    for number in 0..5 {
        let line = format!("  core:{number}.txt (new)\n");
        assert!(output.stdout.contains(&line), "{}", output.stdout);
    }
    let output = workspace.cachew(&["why", "test", "app", "--inputs"]);
    for label in ["  app:src/main.rs\n", "  core:0.txt\n", "\nkey "] {
        assert!(output.stdout.contains(label), "{}", output.stdout);
    }
    assert!(!output.stdout.contains("other:src"), "{}", output.stdout);
}

#[test]
fn finds_builds_and_rejects_unknown_packages() {
    let workspace = workspace();
    workspace.cachew(&["run", "build"]).assert_ok(&["3 ran"]);
    let output = workspace.cachew(&["why", "build", "app"]);
    assert_eq!(output.stdout, "build app: cached\n");
    for args in [&["why", "build"][..], &["why", "build", "missing"]] {
        assert!(!workspace.cachew(args).success, "{args:?} must fail");
    }
}
