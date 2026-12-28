use std::fs;

use crate::{
    remote::{object_store, results},
    support::{Workspace, git, workspace},
};

const KEYS: &str = "[s3]\naccess-key-id = \"id\"\nsecret-access-key = \"hunter2\"\n";

#[test]
fn tasks_have_default_arguments() {
    let workspace = workspace();
    let test = "#[test]\nfn works() {}\n#[test]\n#[ignore]\nfn slow() {}\n";
    workspace.write("other/src/lib.rs", test);
    workspace.write(
        ".cachew.toml",
        "[tasks.test]\nargs = [\"--lib\", \"--\", \"--ignored\"]\n",
    );
    let output = workspace.cachew(&["run", "test", "-p", "other"]);
    output.assert_ok(&["1 ran"]);
    assert!(output.stdout.contains("slow ... ok"), "{}", output.stdout);
    assert!(!output.stdout.contains("works"), "{}", output.stdout);
    let output = workspace.cachew(&["run", "test", "-p", "other", "--", "--", "nothing"]);
    output.assert_ok(&["1 ran"]);
    assert!(!output.stdout.contains("slow"), "{}", output.stdout);
}

#[test]
fn mistakes_are_errors_and_do_not_show_values() {
    let workspace = workspace();
    for (config, message) in [
        ("input = []\n", ".cachew.toml line 1: unknown field `input`"),
        (
            "[packages.missing]\n",
            "settings for `missing`, which is not a local package",
        ),
        (
            "[packages.core.tasks.tset]\ninputs = [\"a\"]\n",
            "unknown task `tset` of `core`",
        ),
        ("[s3]\naccess-key-id = \"hunter2\"\n", "needs both"),
        (
            "[s3]\n\nsecret-access-key = \"hunter2\n",
            ".cachew.toml line 3: ",
        ),
        ("[s3]\nwrite = \"hunter2\"\n", ".cachew.toml line 2: "),
    ] {
        workspace.write(".cachew.toml", config);
        let output = workspace.cachew(&["run", "check"]);
        assert!(!output.success, "{config} must be rejected");
        output.assert_has(&[message]);
    }
    workspace.write(".cachew.toml", "");
    // The local file must not change what tasks do.
    workspace.write(".cachew.local.toml", "env = [\"X\"]\n");
    let output = workspace.cachew(&["run", "check"]);
    assert!(!output.success, "only cache and s3 are local settings");
    output.assert_has(&[".cachew.local.toml line 1: unknown field `env`"]);
}

#[test]
fn the_configuration_file_is_not_an_input() {
    // The files of a package in the workspace root include the configuration.
    let workspace = workspace();
    let root = "[package]\nname = \"root\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\nmembers = [\"core\"]\nexclude = [\"app\", \"other\"]\n";
    workspace.write("Cargo.toml", root);
    workspace.write("src/lib.rs", "");
    let cache = "[cache]\ndir = \".cache\"\n";
    workspace.write(".cachew.toml", cache);
    let run = ["run", "check", "-p", "root"];
    let env = [("CACHEW_CACHE_DIR", "")];
    workspace.cachew_env(&run, &env).assert_ok(&["1 ran"]);
    assert!(
        workspace.path().join(".cache/entries").is_dir(),
        "relative to the root"
    );
    workspace.write(".cachew.toml", &format!("{cache}max-size-mb = 100\n"));
    workspace.write(".cachew.local.toml", "");
    workspace.cachew_env(&run, &env).assert_ok(&["1 cached"]);
    let dir = workspace.cachew_env(&["dir"], &env);
    assert!(
        std::path::Path::new(dir.stdout.trim_end()).ends_with(".cache"),
        "{}",
        dir.stdout
    );
    // A configured limit applies after each run.
    workspace.write(".cachew.local.toml", "[cache]\nmax-size-mb = 0\n");
    workspace.cachew_env(&run, &env).assert_ok(&["1 cached"]);
    workspace.cachew_env(&run, &env).assert_ok(&["1 ran"]);
}

fn bucket(workspace: &Workspace, url: &str, more: &str) {
    let config = format!("[s3]\nbucket = \"bucket\"\nendpoint = \"{url}\"\nwrite = true\n{more}");
    workspace.write(".cachew.toml", &config);
}

#[test]
fn s3_keys_come_from_the_environment_or_a_file() {
    let (url, objects) = object_store();
    let run = ["run", "check", "-p", "other"];
    let stored = || results(&objects);

    // Without keys, the shared bucket setting must not get in the way.
    let workspace = workspace();
    bucket(&workspace, &url, "");
    let output = workspace.cachew(&run);
    output.assert_ok(&["1 ran", "no keys for the S3 bucket"]);
    assert_eq!(stored(), 0);

    workspace.write(".cachew.local.toml", KEYS);
    let output = workspace.cachew(&["run", "check", "-p", "other", "--force"]);
    output.assert_ok(&["1 ran"]);
    assert_eq!(stored(), 1);
    assert!(!output.stderr.contains("warning"), "{}", output.stderr);

    fs::remove_file(workspace.path().join(".cachew.local.toml")).unwrap();
    let keys = "access-key-id = \"id\"\nsecret-access-key = \"hunter2\"\n";
    bucket(&workspace, &url, keys);
    let output = workspace.cachew(&["run", "check", "-p", "core"]);
    output.assert_ok(&["1 ran", "warning: .cachew.toml contains S3 keys"]);
    assert_eq!(stored(), 2);

    bucket(&workspace, &url, "");
    let env = [
        ("AWS_ACCESS_KEY_ID", "id"),
        ("AWS_SECRET_ACCESS_KEY", "hunter2"),
    ];
    workspace
        .cachew_env(&["run", "check", "-p", "app"], &env)
        .assert_ok(&["1 ran"]);
    assert_eq!(stored(), 3);
    // The environment wins over the file.
    let env = [env[0], env[1], ("CACHEW_S3_WRITE", "0")];
    workspace
        .cachew_env(&["run", "clippy", "-p", "app"], &env)
        .assert_ok(&["1 ran"]);
    assert_eq!(stored(), 3);
}

#[test]
fn a_local_file_with_keys_must_not_be_tracked() {
    let workspace = workspace();
    git(workspace.path(), &["init", "-q"]);
    workspace.write(".cachew.local.toml", KEYS);
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["add it to .gitignore"]);
    git(workspace.path(), &["add", ".cachew.local.toml"]);
    let output = workspace.cachew(&run);
    assert!(!output.success, "the keys are about to be committed");
    output.assert_has(&["is tracked by git"]);
    git(
        workspace.path(),
        &["rm", "-q", "--cached", ".cachew.local.toml"],
    );
    workspace.write(".gitignore", ".cachew.local.toml\n");
    let output = workspace.cachew(&run);
    output.assert_ok(&[]);
    assert!(!output.stderr.contains(".gitignore"), "{}", output.stderr);
}

#[test]
fn old_results_are_not_used() {
    let workspace = workspace();
    workspace.write("shared.txt", "1");
    let include = "pub const A: &str = include_str!(\"../../shared.txt\");\n";
    workspace.write("other/src/lib.rs", include);
    let run = ["run", "check", "-p", "other"];
    workspace.cachew(&run).assert_ok(&["1 ran"]);
    workspace.write(".cachew.toml", "[cache]\nmax-age-days = 1\n");
    workspace.cachew(&run).assert_ok(&["1 cached"]);
    workspace.write(".cachew.toml", "[cache]\nmax-age-days = 0\n");
    workspace
        .cachew(&run)
        .assert_ok(&["1 ran", "or it is too old"]);
    workspace
        .cachew_env(&run, &[("CACHEW_MAX_AGE_DAYS", "1")])
        .assert_ok(&["1 cached"]);
}
