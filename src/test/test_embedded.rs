use std::path::Path;

use crate::embedded::has_path;

#[test]
fn finds_absolute_paths_in_dep_info() {
    let root = Path::new(if cfg!(windows) { r"C:\work" } else { "/work" });
    let found = |line: &str| has_path(&format!("out: src/lib.rs\n\n{line}\n"), root);
    let path = root.join("core").to_string_lossy().replace('\\', "\\\\");
    assert!(found(&format!("# env-dep:CARGO_MANIFEST_DIR={path}")));
    assert!(found(&format!("# env-dep:FLAGS=--data={path}")));
    assert!(!found(&format!("# env-dep:OUT_DIR={path}")));
    assert!(!found("# env-dep:CARGO_PKG_VERSION=0.1.0"));
    assert!(!found("# env-dep:UNSET"));
    assert!(!found(&format!("{path}/src/lib.rs:")));
}
