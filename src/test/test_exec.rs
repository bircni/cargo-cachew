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
