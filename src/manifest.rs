//! Splits the `Cargo.toml` of the workspace into what counts for all packages and what only counts for
//! those that ask for it with `workspace = true`. That way, a new dependency of one package does not
//! run the tasks of all others again.

use std::collections::{BTreeMap, BTreeSet};

use toml::{Table, Value};

/// Tables that describe the package in the root of the workspace. Its own files include them.
const ROOT_PACKAGE: &[&str] = &[
    "package",
    "lib",
    "bin",
    "example",
    "test",
    "bench",
    "features",
    "dependencies",
    "dev-dependencies",
    "build-dependencies",
    "target",
    "badges",
    "lints",
];

/// Which packages there are. The ones that a task covers are part of its key.
const MEMBERS: &[&str] = &["members", "default-members", "exclude"];

/// If the source code of a package has one of these, it may read the manifest itself.
const READERS: &[&str] = &[
    "Cargo.toml",
    "cargo_metadata",
    "\"cargo\"",
    "\"CARGO\"",
    "escargot",
    "trybuild",
    "ui_test",
];

pub struct RootManifest {
    /// Everything that counts for all packages: profiles, patches, the resolver and anything unknown.
    pub common: String,
    /// What packages can inherit, such as `dependencies.serde`, `package.edition` or `lints`.
    inherited: BTreeMap<String, String>,
}

impl RootManifest {
    /// Returns nothing if this is not valid.
    pub fn parse(text: &str) -> Option<Self> {
        let mut root: Table = text.parse().ok()?;
        let mut inherited = BTreeMap::new();
        if root.contains_key("package") {
            for name in ROOT_PACKAGE {
                root.remove(*name);
            }
        }
        if let Some(Value::Table(workspace)) = root.get_mut("workspace") {
            for name in MEMBERS {
                workspace.remove(*name);
            }
            for name in ["package", "dependencies"] {
                match workspace.remove(name) {
                    Some(Value::Table(table)) => {
                        let entries = table.into_iter();
                        inherited.extend(
                            entries
                                .map(|(key, value)| (format!("{name}.{key}"), value.to_string())),
                        );
                    }
                    Some(_) => return None,
                    None => {}
                }
            }
            if let Some(lints) = workspace.remove("lints") {
                inherited.insert("lints".to_owned(), lints.to_string());
            }
        }
        Some(Self {
            common: root.to_string(),
            inherited,
        })
    }

    /// What a package with this manifest inherits. Returns nothing if the manifest is not valid.
    pub fn inherited_by(&self, manifest: &str) -> Option<BTreeMap<&str, &str>> {
        let used = uses(&manifest.parse().ok()?);
        let inherited = self.inherited.iter();
        Some(
            inherited
                .filter(|(name, _)| used.contains(*name))
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect(),
        )
    }
}

/// Whether source code may read the manifest of the workspace, or run a tool that does.
pub fn may_read_manifest(source: &str) -> bool {
    READERS.iter().any(|text| source.contains(text))
}

fn uses(manifest: &Table) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    let inherits = |value: &Value| value.get("workspace").and_then(Value::as_bool) == Some(true);
    if let Some(package) = manifest.get("package").and_then(Value::as_table) {
        let fields = package.iter().filter(|(_, value)| inherits(value));
        used.extend(fields.map(|(name, _)| format!("package.{name}")));
    }
    if manifest.get("lints").is_some_and(inherits) {
        used.insert("lints".to_owned());
    }
    let targets = manifest.get("target").and_then(Value::as_table);
    let targets = targets.into_iter().flat_map(|targets| targets.values());
    let places = targets.filter_map(Value::as_table).chain([manifest]);
    for place in places {
        for (kind, table) in place {
            // The names with an underscore are old, but Cargo still reads them.
            let is_list = matches!(
                kind.replace('_', "-").as_str(),
                "dependencies" | "dev-dependencies" | "build-dependencies"
            );
            let table = table.as_table().filter(|_| is_list);
            let entries = table.into_iter().flatten();
            used.extend(
                entries
                    .filter(|(_, value)| inherits(value))
                    .map(|(name, _)| format!("dependencies.{name}")),
            );
        }
    }
    used
}
