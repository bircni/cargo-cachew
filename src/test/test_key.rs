use crate::key::Key;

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
    assert_eq!(new.explain(Some(&old)), "changed: b, c, d");
    assert_eq!(new.explain(Some(&new)), "entry is no longer cached");
    assert_eq!(new.explain(None), "never succeeded here");
}
