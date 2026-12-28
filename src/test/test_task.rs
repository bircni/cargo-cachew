use crate::{
    config::Config,
    task::{Task, combine, flag_value, split_filters, words},
};

fn resolve(name: &str, extra: &[&str]) -> anyhow::Result<Task> {
    Task::resolve(name, &Config::default(), &words(extra))
}

#[test]
fn rejects_flags_the_key_cannot_track() {
    for flag in ["-p", "-pfoo", "--config=x.toml", "--target-dir", "--fix"] {
        assert!(resolve("test", &[flag]).is_err(), "{flag} must be rejected");
    }
}

#[test]
fn allows_test_binary_arguments() {
    let task = resolve("test", &["--release", "--", "-p", "--exclude"]).unwrap();
    assert!(
        task.command
            .ends_with(&words(&["--release", "--", "-p", "--exclude"])),
        "{task:?}"
    );
}

#[test]
fn separates_nextest_filters() {
    let flags = words(&["-E", "a", "--release", "--filterset=b", "-Ec", "name"]);
    let (filters, rest) = split_filters(&flags);
    assert_eq!(filters, ["a", "b", "c"]);
    assert_eq!(rest, ["--release", "name"]);
}

#[test]
fn unknown_task_is_an_error() {
    assert!(resolve("nope", &[]).is_err(), "unknown tasks must not run");
}

#[test]
fn combines_arguments_for_cargo_and_for_tests() {
    let combined = |first: &[&str], second: &[&str]| combine(&words(first), &words(second));
    assert_eq!(
        combined(&["-a", "--", "x"], &["-b", "--", "y"]),
        ["-a", "-b", "--", "x", "y"]
    );
    assert_eq!(combined(&["-a"], &["--", "y"]), ["-a", "--", "y"]);
    assert_eq!(combined(&["--", "x"], &["-b"]), ["-b", "--", "x"]);
    assert!(combined(&[], &[]).is_empty(), "nothing to combine");
}

#[test]
fn finds_the_value_of_a_flag() {
    let value =
        |args: &[&str]| flag_value(&words(args), "--profile", Some("-P")).map(str::to_owned);
    for args in [
        &["--profile", "ci"][..],
        &["--profile=ci"],
        &["-P", "ci"],
        &["-Pci"],
        &["--release", "-P=ci", "x"],
    ] {
        assert_eq!(value(args).as_deref(), Some("ci"), "{args:?}");
    }
    assert_eq!(value(&["--profiles=ci", "--", "-Pci"]), None);
}
