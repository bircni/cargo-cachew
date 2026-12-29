use crate::exec::{Log, Stream};

#[test]
fn plain_text_has_no_colors() {
    let log = Log(vec![
        (
            Stream::Stderr,
            b"\x1b[32;1mSummary\x1b[0m [1s] \x1b[1".to_vec(),
        ),
        (Stream::Stderr, b"m5\x1b[0m tests".to_vec()),
    ]);
    assert_eq!(log.plain_text(), "Summary [1s] 5 tests");
}

#[test]
fn finds_programs_by_their_name_without_the_ending() {
    let folders = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let [first, second] = folders.each_ref().map(tempfile::TempDir::path);
    let path = std::env::join_paths([first, second]).unwrap();
    // `npm` itself is a script for other systems.
    std::fs::write(first.join("npm"), "").unwrap();
    std::fs::write(first.join("npm.cmd"), "").unwrap();
    std::fs::write(second.join("npm.exe"), "").unwrap();
    std::fs::write(second.join("node.exe"), "").unwrap();
    let find = |name| crate::exec::find_program(name, &path);
    assert_eq!(find("npm"), Some(first.join("npm.cmd")));
    assert_eq!(find("node"), Some(second.join("node.exe")));
    for name in ["npm.cmd", "./npm", "other"] {
        assert_eq!(find(name), None, "{name}");
    }
}
