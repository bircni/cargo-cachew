use crate::{
    entry::{Artifact, Entry},
    exec::{Log, Stream},
};

fn entry(path: &str) -> Entry {
    Entry {
        key: "k".to_owned(),
        duration_ms: 5,
        created: 7,
        log: Log(vec![
            (Stream::Stdout, b"out".to_vec()),
            (Stream::Stderr, b"err".to_vec()),
        ]),
        files: vec![Artifact {
            path: path.to_owned(),
            executable: true,
            data: vec![0, 1],
        }],
        included: ["shared/a.json".to_owned()].into(),
        junit: Some("<testsuite>".to_owned()),
    }
}

#[test]
fn round_trips() {
    let entry = entry("debug/app");
    let bytes = entry.encode().unwrap();
    assert_eq!(Entry::decode(&bytes, "k").unwrap(), entry);
    assert!(
        Entry::decode(&bytes, "other").is_err(),
        "the key must match"
    );
    assert!(
        Entry::decode(&bytes[..bytes.len() / 2], "k").is_err(),
        "truncation must fail"
    );
}

#[test]
fn rejects_paths_outside_the_target_directory() {
    for path in ["../evil", "/etc/evil", "a/../../evil", ""] {
        let bytes = entry(path).encode().unwrap();
        assert!(
            Entry::decode(&bytes, "k").is_err(),
            "{path:?} must be rejected"
        );
    }
}
