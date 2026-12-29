use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

pub struct Workspace {
    pub dir: TempDir,
    pub cache: TempDir,
}

pub struct Output {
    /// Shows the signal if the process was killed.
    pub status: std::process::ExitStatus,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    #[track_caller]
    pub fn assert_ok(&self, expected: &[&str]) {
        assert!(
            self.success,
            "must succeed, but {}:\n{}{}",
            self.status, self.stdout, self.stderr
        );
        self.assert_has(expected);
    }

    #[track_caller]
    pub fn assert_has(&self, expected: &[&str]) {
        for text in expected {
            assert!(
                self.stderr.contains(text),
                "missing {text:?} ({}) in:\n{}",
                self.status,
                self.stderr
            );
        }
    }
}

/// `app` (a binary) depends on `core`; `other` stands alone.
pub fn workspace() -> Workspace {
    let workspace = Workspace {
        dir: TempDir::new().unwrap(),
        cache: TempDir::new().unwrap(),
    };
    workspace.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"core\", \"app\", \"other\"]\nresolver = \"3\"\n",
    );
    for name in ["core", "app", "other"] {
        workspace.write(&format!("{name}/Cargo.toml"), &manifest(name, ""));
    }
    workspace.write(
        "app/Cargo.toml",
        &manifest(
            "app",
            "[dependencies]\ncore-lib = { path = \"../core\", package = \"core\" }\n",
        ),
    );
    workspace.write(
        "core/src/lib.rs",
        "pub fn one() -> i32 { 1 }\n#[test]\nfn works() { assert_eq!(one(), 1); }\n",
    );
    workspace.write("other/src/lib.rs", "#[test]\nfn works() {}\n");
    workspace.write("app/src/main.rs", "fn main() { println!(\"app {}\", core_lib::one()); }\n#[test]\nfn works() { assert!(core_lib::one() > 0); }\n");
    workspace
}

pub fn manifest(name: &str, rest: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{rest}")
}

impl Workspace {
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn write(&self, file: &str, text: &str) {
        let path = self.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn cachew(&self, args: &[&str]) -> Output {
        self.cachew_env(args, &[])
    }

    pub fn cachew_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-cachew"));
        for (name, _) in std::env::vars_os() {
            let name_text = name.to_string_lossy();
            // The latter are inputs, and some tests set them to see a change.
            if name_text.starts_with("CACHEW_") || name_text.starts_with("RUST_TEST_") {
                command.env_remove(name);
            }
        }
        let output = command
            .arg("cachew")
            .args(args)
            .current_dir(self.path())
            .env_remove("CARGO_TARGET_DIR")
            // Cargo turns it off if `CI` is set, but on Linux single tests need it.
            .env("CARGO_INCREMENTAL", "1")
            // In CI, these runs do not belong in the summary of the job.
            .env_remove("GITHUB_STEP_SUMMARY")
            .env("CARGO_NET_OFFLINE", "true")
            // Many of these tests run at the same time, so keep each of them small.
            .env("CARGO_BUILD_JOBS", "2")
            .env("NEXTEST_TEST_THREADS", "2")
            .env("CACHEW_CACHE_DIR", self.cache.path())
            .envs(env.iter().copied())
            .output()
            .unwrap();
        Output {
            status: output.status,
            success: output.status.success(),
            stdout: plain(&output.stdout),
            stderr: plain(&output.stderr),
        }
    }
}

/// `cli` only builds and passes because `app` enables a feature of `json`.
pub fn feature_workspace() -> Workspace {
    let workspace = Workspace {
        dir: TempDir::new().unwrap(),
        cache: TempDir::new().unwrap(),
    };
    let root = "[workspace]\nmembers = [\"json\", \"app\", \"cli\"]\nresolver = \"3\"\n";
    workspace.write("Cargo.toml", root);
    workspace.write(
        "json/Cargo.toml",
        &manifest("json", "[features]\npretty = []\n"),
    );
    workspace.write(
        "json/src/lib.rs",
        "#[cfg(feature = \"pretty\")]\npub fn pretty() {}\n",
    );
    let app = "[dependencies]\njson = { path = \"../json\", features = [\"pretty\"] }\n";
    workspace.write("app/Cargo.toml", &manifest("app", app));
    let cli = "[dependencies]\njson = { path = \"../json\" }\n";
    workspace.write("cli/Cargo.toml", &manifest("cli", cli));
    let test = "//! ```\n//! json::pretty();\n//! ```\n#[test]\nfn works() { json::pretty(); }\n";
    workspace.write("app/src/lib.rs", test);
    workspace.write("cli/src/lib.rs", test);
    workspace
}

/// nextest is not part of a Rust installation. CI sets this variable to not skip its tests.
pub fn has_nextest() -> bool {
    let found = Command::new("cargo")
        .args(["nextest", "--version"])
        .output()
        .is_ok_and(|output| output.status.success());
    assert!(
        found || std::env::var_os("REQUIRE_NEXTEST").is_none(),
        "nextest is missing"
    );
    found
}

/// Runs git without the personal configuration of the user.
#[track_caller]
pub fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
    if args.first() == Some(&"init") {
        // Git for Windows changes the ends of lines in the files that it checks out.
        git(dir, &["config", "core.autocrlf", "false"]);
    }
}

/// The text without colors, which CI turns on.
fn plain(output: &[u8]) -> String {
    let text = std::str::from_utf8(output).unwrap();
    let mut parts = text.split("\u{1b}[");
    let first = parts.next().unwrap_or_default().to_owned();
    parts.fold(first, |text, part| {
        let end = part.find(|char: char| char.is_ascii_alphabetic());
        text + end.map_or("", |end| &part[end + 1..])
    })
}
