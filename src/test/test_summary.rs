use std::time::Duration;

use crate::summary::{Reason, State, Summary};

fn changed(changes: &[&str]) -> Reason {
    Reason {
        text: "changed".to_owned(),
        changes: changes.iter().map(|&change| change.to_owned()).collect(),
    }
}

#[test]
fn step_summary() {
    let mut summary = Summary::default();
    summary.cached("test core", Duration::from_millis(1500));
    summary.start("test app", changed(&["core:src/lib.rs", "env:TZ (new)"]));
    summary.finish("test app", State::Passed, Duration::from_millis(250));
    summary.start("test cli", Reason::new("caching is off"));
    summary.finish("test cli", State::Failed, Duration::from_secs(2));
    summary.fail("test cli".to_owned());
    summary.start("test web", Reason::new("forced"));
    summary.start("test db", Reason::new("forced"));
    summary.finish("test db", State::Passed, Duration::from_secs(1));
    summary.not_cached("test db", "its inputs changed while it ran");
    insta::assert_snapshot!(summary.markdown());
}

#[test]
fn file_names_cannot_add_markup() {
    let mut summary = Summary::default();
    let name = "x:a|b\n</code><img src=x> `*_[l](http://e)@someone";
    summary.start("test x", changed(&[name]));
    let text = summary.markdown();
    let row = text.lines().find(|line| line.contains("test x")).unwrap();
    assert_eq!(row.matches('|').count(), 5, "{row}");
    for bad in ["<img", "`", "*", "_", "[", "@", "http:"] {
        assert!(!row.contains(bad), "{bad} in {row}");
    }
}

#[test]
fn long_lists_are_cut() {
    let many: Vec<_> = (0..500).map(|n| format!("x:{n}")).collect();
    let many: Vec<_> = many.iter().map(String::as_str).collect();
    let mut summary = Summary::default();
    for _ in 0..500 {
        summary.start("test x", changed(&many));
        summary.cached("test y", Duration::ZERO);
    }
    let text = summary.markdown();
    assert!(text.len() < 200_000, "{} bytes", text.len());
    assert_eq!(text.matches("400 more are not shown").count(), 2);
    assert!(text.contains("and 490 more"));
    assert_eq!(
        changed(&many).short(),
        "changed: x:0, x:1, x:2 and 497 more"
    );
}
