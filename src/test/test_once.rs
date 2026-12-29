use crate::{
    config::Config,
    once::{check, dependencies},
};

fn config(text: &str) -> Config {
    toml::from_str(text).unwrap()
}

#[test]
fn orders_dependencies() {
    let config = config(
        "[tasks.a]\nonce = true\ncommand = [\"a\"]\ndir = \"a\"\ndepends-on = [\"c\"]\n[tasks.b]\nonce = true\ncommand = [\"b\"]\ndir = \"b\"\ndepends-on = [\"a\", \"c\"]\n[tasks.c]\nonce = true\ncommand = [\"c\"]\ninputs = [\"c\"]\n[tasks.build]\ndepends-on = [\"b\"]\n[packages.app.tasks.test]\ndepends-on = [\"c\"]\n",
    );
    check(&config).unwrap();
    assert_eq!(
        dependencies(&config, "build", None).unwrap(),
        ["c", "a", "b"]
    );
    assert_eq!(dependencies(&config, "test", Some("app")).unwrap(), ["c"]);
    assert_eq!(
        dependencies(&config, "test", Some("core")).unwrap(),
        [""; 0]
    );
}

#[test]
fn finds_mistakes() {
    let once = "once = true\ncommand = [\"x\"]\ndir = \".\"\n";
    for (text, message) in [
        (
            "[tasks.a]\nonce = true\ndir = \".\"\n".to_owned(),
            "no command",
        ),
        (
            "[tasks.a]\nonce = true\ncommand = [\"x\"]\n".to_owned(),
            "needs `dir` or `inputs`",
        ),
        (
            "[tasks.a]\ncommand = [\"x\"]\noutputs = [\"b\"]\n".to_owned(),
            "need `once = true`",
        ),
        (
            "[tasks.build]\ndepends-on = [\"check\"]\n".to_owned(),
            "not a task with `once = true`",
        ),
        (
            format!(
                "[tasks.a]\n{once}depends-on = [\"b\"]\n[tasks.b]\n{once}depends-on = [\"a\"]\n"
            ),
            "depend on each other: a -> b -> a",
        ),
    ] {
        let error = check(&config(&text)).unwrap_err().to_string();
        assert!(error.contains(message), "{error}");
    }
}
