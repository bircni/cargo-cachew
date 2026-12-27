use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::support::Workspace;

/// Unlike `fs::copy` on macOS, this sets a new modification time. Cargo needs that to notice that
/// the files differ from the ones it compiled last time.
fn copy_file(from: &Path, to: &Path) {
    fs::write(to, fs::read(from).unwrap()).unwrap();
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            copy_file(&entry.path(), &to);
        }
    }
}

/// Runs the tasks on a copy of this repository. Only the unit tests, because these tests here
/// would run themselves.
#[test]
fn works_on_its_own_repository() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = Workspace {
        dir: TempDir::new().unwrap(),
        cache: TempDir::new().unwrap(),
    };
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "README.md",
        "clippy.toml",
        ".cachew.example.toml",
    ] {
        copy_file(&repository.join(file), &workspace.path().join(file));
    }
    for dir in ["src", "tests"] {
        copy_dir(&repository.join(dir), &workspace.path().join(dir));
    }
    // Cargo would take this for the same package and replace its build in the shared directory.
    let manifest = fs::read_to_string(repository.join("Cargo.toml")).unwrap();
    let version = format!("version = \"{}\"", env!("CARGO_PKG_VERSION"));
    assert!(manifest.contains(&version), "{version} must be there");
    let manifest = manifest.replacen(&version, "version = \"0.0.0-copy\"", 1);
    workspace.write("Cargo.toml", &manifest);
    // Reuses the dependencies that were already compiled to run this test, but not the place for
    // binaries, because the other tests are using the one there.
    let temporary = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let build = temporary.parent().unwrap();
    let target = temporary.join("own-repository");
    let env = [
        ("CARGO_BUILD_TARGET_DIR", target.to_str().unwrap()),
        ("CARGO_BUILD_BUILD_DIR", build.to_str().unwrap()),
        ("CARGO_NET_OFFLINE", "false"),
    ];
    let test = ["run", "test", "--", "--bins"];
    let check = ["run", "check", "clippy"];
    workspace
        .cachew_env(&test, &env)
        .assert_ok(&["0 cached, 1 ran, 0 failed"]);
    workspace
        .cachew_env(&check, &env)
        .assert_ok(&["0 cached, 2 ran, 0 failed"]);
    let cached = workspace.cachew_env(&test, &env);
    cached.assert_ok(&["1 cached, 0 ran"]);
    assert!(
        cached.stdout.contains("test_entry::round_trips ... ok"),
        "{}",
        cached.stdout
    );
    workspace
        .cachew_env(&check, &env)
        .assert_ok(&["2 cached, 0 ran"]);

    let task = fs::read_to_string(repository.join("src/task.rs")).unwrap();
    let broken = task
        .replace("command.push(\"--no-fail-fast\".to_owned());", "")
        .replace(
            "bail!(\"`{arg}` cannot be passed through to a cached task\");",
            "",
        );
    assert_ne!(task, broken, "the test must break something");
    workspace.write("src/task.rs", &broken);
    let output = workspace.cachew_env(&test, &env);
    assert!(!output.success, "a unit test must notice");
    output.assert_has(&[
        "changed: cargo-cachew:src/task.rs",
        "failed: test cargo-cachew",
    ]);
    workspace.write("src/task.rs", &task);
    workspace
        .cachew_env(&test, &env)
        .assert_ok(&["1 cached, 0 ran"]);
}
