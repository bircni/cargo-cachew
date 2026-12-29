use crate::config::Config;

#[test]
fn the_example_is_valid_and_complete() {
    let example = include_str!("../../.cachew.example.toml");
    let config: Config = toml::from_str(example).unwrap();
    assert!(config.packages["app"].test_cases, "it must be read");
    assert!(config.packages["core"].no_cache.applies_to("test"));
    assert_eq!(config.packages["core"].tasks["test"].env, ["TEST_LOG"]);
    crate::once::check(&config).unwrap();
    assert_eq!(config.packages["app"].tasks["build"].depends_on, ["web"]);
    // The keys are only shown in a comment, which has to be right as well.
    let (_, keys) = example.split_once("# [s3]\n").unwrap();
    let keys: Vec<_> = keys
        .lines()
        .filter_map(|line| line.strip_prefix("# "))
        .collect();
    let keys = format!("[s3]\n{}", keys.join("\n"));
    assert!(keys.contains("secret-access-key"), "{keys}");
    toml::from_str::<Config>(&keys).unwrap();
}
