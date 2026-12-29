use crate::{key::Key, workspace::repository};

fn key(inputs: &[(&str, &str)]) -> Key {
    Key::new(
        inputs
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
    )
}

#[test]
fn hash_separates_labels_from_values() {
    assert_ne!(
        key(&[("ab", "c")]).hash,
        key(&[("a", "bc")]).hash,
        "boundaries must count"
    );
}

#[test]
fn only_compiled_sources_are_left_out() {
    let hash = |label| key(&[("a", "1"), (label, "1")]).without_compiled_sources();
    let without = key(&[("a", "1")]).without_compiled_sources();
    for label in ["x:src/lib.rs", "x:src/a/b.rs", "x:tests/it.rs"] {
        assert_eq!(hash(label), without, "{label}");
    }
    for label in [
        "x:tests/ui/a.rs",
        "x:input:src/a.rs",
        "x:src/a.txt",
        "x:build.rs",
    ] {
        assert_ne!(hash(label), without, "{label}");
    }
}

#[test]
fn explains_added_changed_and_removed_inputs() {
    let old = key(&[("a", "1"), ("b", "1"), ("c", "1")]);
    let new = key(&[("a", "1"), ("b", "2"), ("d", "1")]);
    assert_eq!(
        new.explain(Some(&old)).short(),
        "changed: b, c (removed), d (new)"
    );
    assert_eq!(
        new.explain(Some(&new)).short(),
        "same inputs, but no usable result is cached"
    );
    assert_eq!(
        new.explain(None).short(),
        "no earlier success to compare with"
    );
}

#[test]
fn https_and_ssh_remotes_are_the_same_project() {
    for url in [
        "https://github.com/me/tool.git\n",
        "https://github.com/me/tool/",
        "git@github.com:me/tool.git",
        "ssh://git@github.com/me/tool",
    ] {
        assert_eq!(repository(url).as_deref(), Some("me/tool"), "{url}");
    }
    assert_eq!(repository(""), None);
}

#[test]
fn finds_the_setting_for_warnings() {
    use crate::key::sets_warnings;
    assert!(sets_warnings("[build]\nwarnings = \"deny\"\n"));
    assert!(sets_warnings("build.warnings = \"deny\"\n"));
    assert!(!sets_warnings(
        "[alias]\nlint = [\"clippy\", \"--config\", \"build.warnings='deny'\"]\n"
    ));
    assert!(sets_warnings("warnings but not valid"));
}
