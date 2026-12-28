use crate::included::sources;

#[test]
fn reads_the_sources_in_dep_info() {
    let text = "/t/a.d: src/lib.rs src/../../a\\ b.json\n\nsrc/lib.rs:\nsrc/../../a\\ b.json:\nC:\\x\\y.rs:\n\n# env-dep:X=a:\n";
    assert_eq!(
        sources(text),
        ["src/lib.rs", "src/../../a b.json", "C:\\x\\y.rs"]
    );
}
