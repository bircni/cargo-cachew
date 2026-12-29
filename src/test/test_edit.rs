use crate::edit::with_inputs;

fn add(text: &str, patterns: &[&str]) -> (String, usize) {
    let patterns: Vec<_> = patterns.iter().map(|&text| text.to_owned()).collect();
    with_inputs(text, "core", "test", &patterns).unwrap()
}

#[test]
fn adds_inputs_to_an_empty_file() {
    let (text, added) = add("", &["../a \"b\".txt", "../c/*"]);
    assert_eq!(added, 2);
    insta::assert_snapshot!(text, @r#"
    [packages.core.tasks.test]
    inputs = [
        '../a "b".txt',
        "../c/*",
    ]
    "#);
}

#[test]
fn keeps_the_rest_of_the_file() {
    let old = "# all\nenv = [\"TZ\"] # zone\n\n[packages.core]\nno-cache = [\"build\"]\n\n[packages.core.tasks.test]\n# why\ninputs = [\"../a\"]\nenv = [\"X\"]\n";
    let (text, added) = add(old, &["../a", "../b"]);
    assert_eq!(added, 1);
    let expected = old.replace("[\"../a\"]", "[\"../a\",\n    \"../b\",\n]");
    assert_eq!(text, expected);
    assert_eq!(add(&text, &["../a", "../b"]), (text.clone(), 0));
}

#[test]
fn does_not_touch_what_it_does_not_understand() {
    let add = |text| with_inputs(text, "core", "test", &["a".to_owned()]);
    assert!(add("packages = 1\n").is_err(), "not a table");
    assert!(
        add("[packages.core.tasks.test]\ninputs = 1\n").is_err(),
        "not a list"
    );
    let inline = "[packages]\ncore = { tasks = { test = { env = [\"X\"] } } }\n";
    let (text, _) = add(inline).unwrap();
    let config: crate::config::Config = toml::from_str(&text).unwrap();
    assert_eq!(config.packages["core"].tasks["test"].inputs, ["a"]);
    assert_eq!(config.packages["core"].tasks["test"].env, ["X"]);
}
