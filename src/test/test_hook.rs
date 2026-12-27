use std::ffi::OsString;

use crate::hook::{RUNTOOL, without_runtool};

#[test]
fn removes_only_the_runtool() {
    let args = [
        "--test",
        RUNTOOL,
        "/x/runner",
        "--crate-name",
        "a",
        "--test-runtool=/x",
    ];
    let kept = without_runtool(args.iter().map(OsString::from).collect());
    assert_eq!(kept, ["--test", "--crate-name", "a"]);
}
