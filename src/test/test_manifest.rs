use crate::manifest::{RootManifest, may_read_manifest};

const ROOT: &str = r#"
[workspace]
members = ["a"]
resolver = "3"
[workspace.package]
edition = "2024"
version = "1.0.0"
[workspace.dependencies]
serde = { version = "1", features = ["derive"] }
rand = "0.9"
libc = "0.2"
[workspace.lints.rust]
unsafe_code = "deny"
[profile.dev]
opt-level = 1
"#;

fn common(text: &str) -> String {
    RootManifest::parse(text).unwrap().common
}

fn inherited(manifest: &str) -> Vec<String> {
    let root = RootManifest::parse(ROOT).unwrap();
    let inherited = root.inherited_by(manifest).unwrap();
    inherited.keys().map(|&name| name.to_owned()).collect()
}

#[test]
fn only_what_all_packages_share_is_common() {
    let old = common(ROOT);
    for (from, to) in [
        ("members = [\"a\"]", "members = [\"a\", \"b\"] # new"),
        ("rand = \"0.9\"", "rand = \"0.10\""),
        ("\"1.0.0\"", "\"1.0.1\""),
        ("\"deny\"", "\"warn\""),
    ] {
        assert_eq!(common(&ROOT.replace(from, to)), old, "{to}");
    }
    for (from, to) in [
        ("opt-level = 1", "opt-level = 2"),
        ("resolver = \"3\"", "resolver = \"2\""),
        (
            "[profile.dev]",
            "[patch.crates-io]\nx = { path = \"x\" }\n[profile.dev]",
        ),
        ("[profile.dev]", "[unknown]\nx = 1\n[profile.dev]"),
        (
            "[profile.dev]",
            "[workspace.metadata.x]\ny = 1\n[profile.dev]",
        ),
    ] {
        assert_ne!(common(&ROOT.replace(from, to)), old, "{to}");
    }
}

#[test]
fn a_package_in_the_root_only_counts_for_itself() {
    let package = "[package]\nname = \"a\"\n[dependencies]\nx = \"1\"\n";
    assert_eq!(common(&format!("{package}{ROOT}")), common(ROOT));
    // This is not valid without a package, so nothing is known about it.
    assert_ne!(common(&format!("[features]\nx = []\n{ROOT}")), common(ROOT));
}

#[test]
fn finds_what_a_package_inherits() {
    assert_eq!(
        inherited("[package]\nname = \"a\"\nedition = \"2021\"\n"),
        [""; 0]
    );
    let all = "[package]\nedition.workspace = true\n[lints]\nworkspace = true\n[dependencies]\nserde = { workspace = true, optional = true }\nother = \"1\"\n[target.'cfg(unix)'.dev-dependencies]\nlibc.workspace = true\n[build_dependencies.rand]\nworkspace = true\n";
    assert_eq!(
        inherited(all),
        [
            "dependencies.libc",
            "dependencies.rand",
            "dependencies.serde",
            "lints",
            "package.edition"
        ]
    );
}

#[test]
fn invalid_manifests_are_not_split() {
    assert!(RootManifest::parse("[workspace").is_none());
    assert!(RootManifest::parse("[workspace]\ndependencies = 1\n").is_none());
}

#[test]
fn finds_code_that_reads_the_manifest() {
    assert!(may_read_manifest("fs::read(root.join(\"Cargo.toml\"))"));
    assert!(may_read_manifest("Command::new(\"cargo\")"));
    assert!(!may_read_manifest("env!(\"CARGO_PKG_NAME\")"));
}
