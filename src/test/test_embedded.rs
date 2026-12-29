use std::path::Path;

use crate::embedded::has_path;

#[test]
fn finds_absolute_paths_in_dep_info() {
    let root = Path::new(if cfg!(windows) { r"C:\work" } else { "/work" });
    let found = |line: &str| has_path(&format!("out: src/lib.rs\n\n{line}\n"), &[root], true);
    let path = root.join("core").to_string_lossy().replace('\\', "\\\\");
    assert!(found(&format!("# env-dep:CARGO_MANIFEST_DIR={path}")));
    assert!(found(&format!("# env-dep:FLAGS=--data={path}")));
    assert!(!found(&format!("# env-dep:OUT_DIR={path}")));
    assert!(!found("# env-dep:CARGO_PKG_VERSION=0.1.0"));
    assert!(!found("# env-dep:UNSET"));
    assert!(!found(&format!("{path}/src/lib.rs:")));
}

#[test]
fn other_packages_only_embed_folders_of_the_project() {
    let root = Path::new(if cfg!(windows) { r"C:\work" } else { "/work" });
    let home = if cfg!(windows) { r"C:\\home" } else { "/home" };
    let found = |line: &str, is_local| has_path(&format!("{line}\n"), &[root], is_local);
    let registry = format!("# env-dep:CARGO_MANIFEST_DIR={home}/.cargo/registry/src/a-1.0.0");
    assert!(!found(&registry, false));
    assert!(found(&registry, true));
    let output = root.join("target").to_string_lossy().replace('\\', "\\\\");
    assert!(found(&format!("# env-dep:GENERATED={output}/a.rs"), false));
}
