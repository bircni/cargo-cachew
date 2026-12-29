use std::path::Path;

use crate::included::{Watched, literal_includes, relative_path, sources};

#[test]
fn reads_the_sources_in_dep_info() {
    let text = "/t/a.d: src/lib.rs src/../../a\\ b.json\n\nsrc/lib.rs:\nsrc/../../a\\ b.json:\nC:\\x\\y.rs:\n\n# env-dep:X=a:\n";
    assert_eq!(
        sources(text),
        ["src/lib.rs", "src/../../a b.json", "C:\\x\\y.rs"]
    );
}

#[test]
fn finds_macros_with_literal_paths() {
    let source = r##"
        #![doc = include_str!("../README.md")]
        #[doc = include_str!(
            r"a b.md"
        )]
        const A: &[u8] = include_bytes![r#"c"#];
        include!("d\\e.rs");
        include!(concat!(env!("OUT_DIR"), "/gen.rs"));
        include_str!(name);
    "##;
    assert_eq!(
        literal_includes(source),
        ["../README.md", "a b.md", "c", r"d\e.rs"]
    );
}

#[test]
fn paths_are_relative_to_the_checkout() {
    let relative = |file, base| relative_path(Path::new(file), Path::new(base));
    assert_eq!(relative("/x/ws/a/b", "/x/ws"), "a/b");
    assert_eq!(relative("/x/shared.json", "/x/ws"), "../shared.json");
    assert_eq!(relative("/x/y/a", "/x/ws/deep"), "../../y/a");
}

#[test]
fn reads_what_build_scripts_watch() {
    let mut watched = Watched::default();
    watched.read("cargo::rerun-if-changed=../a b.txt\ncargo:rerun-if-changed=c\r\nnoise\ncargo::rerun-if-env-changed=X\ncargo::rustc-env=Y=rerun-if-changed=z\nrerun-if-changed=d\n");
    assert_eq!(Vec::from_iter(watched.paths), ["../a b.txt", "c"]);
    assert_eq!(Vec::from_iter(watched.variables), ["X"]);
}
