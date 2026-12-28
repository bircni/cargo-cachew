use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    env, fs, io,
    path::{Component, Path, PathBuf},
};

use anyhow::Context as _;
use cargo_metadata::{Package, PackageId};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};

use crate::{
    config::{FILE, LOCAL_FILE},
    included::normalize,
    store::Local,
    summary::Reason,
    workspace::{Workspace, cargo_config_files},
};

/// Bump when the meaning of a key or the entry format changes.
const SCHEMA: &str = "2";

/// The reason for a miss although nothing changed.
pub const SAME_INPUTS: &str = "same inputs, but no usable result is cached";

/// Starts the labels of files that only the compiler knew about. Package names have no spaces.
const INCLUDED: &str = "included file:";

/// Files outside a package that change how it is built, linted or tested.
const ROOT_FILES: &[&str] = &[
    "Cargo.toml",
    "rust-toolchain",
    "rust-toolchain.toml",
    "clippy.toml",
    ".clippy.toml",
    "rustfmt.toml",
    ".rustfmt.toml",
    ".config/nextest.toml",
];

/// Environment variables that commonly change results; a trailing `*` matches a prefix.
/// `RUSTC_WRAPPER` is left out on purpose: compiler caches must not change results.
const ENV: &[&str] = &[
    "RUSTFLAGS",
    "RUSTDOCFLAGS",
    "RUSTDOC",
    "RUSTC",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTC_BOOTSTRAP",
    "RUST_TEST_*",
    "RUST_MIN_STACK",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_ENCODED_RUSTDOCFLAGS",
    "CARGO_BUILD_*",
    "CARGO_PROFILE_*",
    "CARGO_TARGET_*",
    "CARGO_RESOLVER_*",
    "CARGO_UNSTABLE_*",
    "CLIPPY_CONF_DIR",
    "NEXTEST_*",
    "PROPTEST_*",
    "INSTA_*",
    "CC",
    "CC_*",
    "CXX",
    "CXX_*",
    "AR",
    "AR_*",
    "CFLAGS",
    "CFLAGS_*",
    "CXXFLAGS",
    "CXXFLAGS_*",
    "LDFLAGS",
    "PKG_CONFIG_*",
    "MACOSX_DEPLOYMENT_TARGET",
    "SDKROOT",
];

/// Matched by `ENV`, but only affects where or how fast things are built.
const ENV_EXCLUDED: &[&str] = &[
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_TARGET_DIR",
    "CARGO_BUILD_BUILD_DIR",
    "CARGO_BUILD_JOBS",
    "CARGO_BUILD_RUSTC_WRAPPER",
];

/// A cache key, with the hash of every input so that a miss can be explained.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    pub hash: String,
    inputs: BTreeMap<String, String>,
}

impl Key {
    pub fn new(inputs: BTreeMap<String, String>) -> Self {
        let mut hasher = blake3::Hasher::new();
        for (label, hash) in &inputs {
            for part in [label.as_str(), hash.as_str()] {
                hasher.update(&(part.len() as u64).to_le_bytes());
                hasher.update(part.as_bytes());
            }
        }
        Self {
            hash: hasher.finalize().to_hex().to_string(),
            inputs,
        }
    }

    /// Hashes everything except for the source files that end up in test binaries. Other Rust
    /// files, such as those in `tests/ui`, may be read by tests.
    pub fn without_compiled_sources(&self) -> String {
        let is_compiled = |label: &str| {
            let Some((_, path)) = label.split_once(':') else {
                return false;
            };
            let in_tests = path
                .strip_prefix("tests/")
                .is_some_and(|file| !file.contains('/'));
            Path::new(path)
                .extension()
                .is_some_and(|extension| extension == "rs")
                && !path.starts_with("input:")
                && (path.starts_with("src/") || in_tests)
        };
        let mut inputs = self.inputs.clone();
        inputs.retain(|label, _| !is_compiled(label));
        Self::new(inputs).hash
    }

    pub fn has(&self, label: &str) -> bool {
        self.inputs.contains_key(label)
    }

    /// The key as it is known before a build, without included files.
    pub fn base(&self) -> Self {
        let mut inputs = self.inputs.clone();
        inputs.retain(|label, _| !label.starts_with(INCLUDED));
        Self::new(inputs)
    }

    pub fn included(&self) -> BTreeSet<String> {
        self.inputs
            .keys()
            .filter_map(|label| label.strip_prefix(INCLUDED))
            .map(str::to_owned)
            .collect()
    }

    /// Adds the current content of included files, relative to the workspace root.
    pub fn with_included(&self, root: &Path, files: &BTreeSet<String>) -> anyhow::Result<Self> {
        let mut inputs = self.inputs.clone();
        for file in files {
            let label = format!("{INCLUDED}{file}");
            add_file(&mut inputs, label.clone(), &root.join(file))?;
            inputs.entry(label).or_insert_with(|| "missing".to_owned());
        }
        Ok(Self::new(inputs))
    }

    /// All files in the key, given the folders of the local packages in it by label.
    pub fn files(&self, root: &Path, folders: &BTreeMap<String, &Path>) -> BTreeSet<PathBuf> {
        self.inputs
            .keys()
            .filter_map(|label| {
                if let Some(file) = label.strip_prefix(INCLUDED) {
                    return Some(root.join(file));
                }
                let (owner, file) = label.split_once(':')?;
                let dir = match owner {
                    "workspace" => root,
                    _ => folders.get(owner)?,
                };
                Some(dir.join(file.strip_prefix("input:").unwrap_or(file)))
            })
            .map(|file| normalize(&file))
            .collect()
    }

    /// Whether this has all inputs of another key, with the same content.
    pub fn extends(&self, other: &Self) -> bool {
        other
            .inputs
            .iter()
            .all(|(label, hash)| self.inputs.get(label) == Some(hash))
    }

    /// The hash for results that are only valid in one folder.
    pub fn in_folder(&self, folder: &Path) -> String {
        let mut inputs = self.inputs.clone();
        inputs.insert("folder".to_owned(), hash(&folder.to_string_lossy()));
        Self::new(inputs).hash
    }

    /// Describes what changed since the last success.
    pub fn explain(&self, previous: Option<&Self>) -> Reason {
        let Some(previous) = previous else {
            return Reason::new("no earlier success to compare with");
        };
        let labels: BTreeSet<_> = self.inputs.keys().chain(previous.inputs.keys()).collect();
        let changes: Vec<_> = labels
            .into_iter()
            .filter_map(
                |label| match (previous.inputs.get(label), self.inputs.get(label)) {
                    (None, _) => Some(format!("{label} (new)")),
                    // Which files are included is only known after a build.
                    (_, None) if label.starts_with(INCLUDED) => None,
                    (_, None) => Some(format!("{label} (removed)")),
                    (old, new) => (old != new).then(|| label.clone()),
                },
            )
            // The previous key can come from a remote, so keep it from controlling the terminal.
            .map(|label| label.replace(char::is_control, "?"))
            .collect();
        if changes.is_empty() {
            return Reason::new(SAME_INPUTS);
        }
        Reason {
            text: "changed".to_owned(),
            changes,
        }
    }
}

/// Computes keys from the file system as it is now. File hashes are memoized per package, so use
/// a new instance to notice later changes.
pub struct KeyBuilder<'a> {
    workspace: &'a Workspace,
    common: BTreeMap<String, String>,
    packages: RefCell<HashMap<PackageId, BTreeMap<String, String>>>,
}

impl<'a> KeyBuilder<'a> {
    pub fn new(workspace: &'a Workspace) -> anyhow::Result<Self> {
        let mut common = BTreeMap::from([("cachew".to_owned(), hash(SCHEMA))]);
        for (tool, version) in &workspace.toolchain {
            common.insert((*tool).to_owned(), hash(version));
        }
        let root = workspace.root();
        for file in ROOT_FILES {
            add_file(&mut common, format!("workspace:{file}"), &root.join(file))?;
        }
        let mut unified = env::var_os("CARGO_RESOLVER_FEATURE_UNIFICATION").is_some();
        for (label, path) in cargo_config_files(root) {
            add_file(&mut common, label, &path)?;
            unified |= fs::read_to_string(&path)
                .is_ok_and(|config| config.contains("feature-unification"));
        }
        // With unified features, any member's manifest can change how the others are built.
        if unified {
            for package in workspace.metadata.workspace_packages() {
                let label = format!("manifest:{}", package.name);
                add_file(&mut common, label, package.manifest_path.as_std_path())?;
            }
        }
        add_env(&mut common, ENV.iter().copied(), ENV_EXCLUDED);
        add_env(
            &mut common,
            workspace.config.env.iter().map(String::as_str),
            &[],
        );
        add_globs(&mut common, root, "workspace", &workspace.config.inputs)?;
        Ok(Self {
            workspace,
            common,
            packages: RefCell::default(),
        })
    }

    /// The key of a task for a package. `command` is what the task runs.
    pub fn key(&self, package: &Package, task: &str, command: &[String]) -> anyhow::Result<Key> {
        let mut inputs = self.common.clone();
        inputs.insert("package".to_owned(), hash(package.name.as_str()));
        inputs.insert("command".to_owned(), hash(&command.join("\0")));
        for dependency in self.workspace.closure(package)? {
            if dependency.source.is_some() {
                inputs.insert(external(dependency), String::new());
            } else {
                inputs.extend(self.local_package(dependency)?);
            }
        }
        let config = self.workspace.package_config(package);
        if let Some(extra) = config.and_then(|config| config.tasks.get(task)) {
            let dir = package.manifest_path.as_std_path().parent();
            let dir = dir.context("manifest has no parent directory")?;
            let name = self.workspace.label(package);
            add_env(&mut inputs, extra.env.iter().map(String::as_str), &[]);
            add_globs(&mut inputs, dir, &name, &extra.inputs)?;
        }
        Ok(Key::new(inputs))
    }

    /// Like `key`, for a package that is built together with all of `selection`. Cargo then
    /// enables the dependency features that any of them asks for, so their manifests and
    /// dependencies count as well.
    pub fn group_key(
        &self,
        package: &Package,
        task: &str,
        command: &[String],
        selection: &[&Package],
    ) -> anyhow::Result<Key> {
        let mut inputs = self.key(package, task, command)?.inputs;
        for selected in selection {
            inputs.insert(format!("selected:{}", selected.name), String::new());
            for dependency in self.workspace.closure(selected)? {
                if dependency.source.is_some() {
                    inputs.insert(external(dependency), String::new());
                } else {
                    let label = format!("manifest:{}", self.workspace.label(dependency));
                    add_file(&mut inputs, label, dependency.manifest_path.as_std_path())?;
                }
            }
        }
        Ok(Key::new(inputs))
    }

    fn local_package(&self, package: &Package) -> anyhow::Result<BTreeMap<String, String>> {
        if let Some(inputs) = self.packages.borrow().get(&package.id) {
            return Ok(inputs.clone());
        }
        let name = self.workspace.label(package);
        let name = name.as_str();
        let manifest = package.manifest_path.as_std_path();
        let dir = manifest
            .parent()
            .context("manifest has no parent directory")?;
        let mut inputs = self.package_files(name, dir, true)?;
        // A package that is itself ignored would otherwise look empty.
        if !inputs.contains_key(&format!("{name}:Cargo.toml")) {
            inputs = self.package_files(name, dir, false)?;
        }
        for file in self
            .workspace
            .tracked_ignored
            .iter()
            .filter(|file| file.starts_with(dir))
        {
            add_file(&mut inputs, format!("{name}:{}", relative(file, dir)), file)?;
        }
        if !dir.starts_with(self.workspace.root()) {
            // It may inherit settings from another workspace.
            for (depth, parent) in dir.ancestors().enumerate().skip(1) {
                let label = format!("{name}:parent-manifest:{depth}");
                add_file(&mut inputs, label, &parent.join("Cargo.toml"))?;
            }
        }
        if let Some(config) = self.workspace.package_config(package) {
            add_env(&mut inputs, config.env.iter().map(String::as_str), &[]);
            add_globs(&mut inputs, dir, name, &config.inputs)?;
        }
        self.packages
            .borrow_mut()
            .insert(package.id.clone(), inputs.clone());
        Ok(inputs)
    }

    fn package_files(
        &self,
        name: &str,
        dir: &Path,
        git_ignore: bool,
    ) -> anyhow::Result<BTreeMap<String, String>> {
        let target = self.workspace.target_dir().to_owned();
        let cache = Local::path(&self.workspace.config, self.workspace.root())?;
        // Only the repository's own ignore rules count: personal ones would make machines disagree.
        let walk = WalkBuilder::new(dir)
            .standard_filters(false)
            .git_ignore(git_ignore)
            .parents(git_ignore)
            .follow_links(true)
            .filter_entry(move |entry| {
                // What the configuration changes is part of the key in other ways.
                let is_config = entry.file_name() == FILE || entry.file_name() == LOCAL_FILE;
                entry.path() != target
                    && entry.path() != cache
                    && !is_config
                    && entry.file_name() != ".git"
                    && entry.file_name() != ".DS_Store"
            })
            .build();
        let mut inputs = BTreeMap::new();
        for entry in walk {
            let entry = entry.with_context(|| format!("failed to list the files of {name}"))?;
            if entry.file_type().is_some_and(|kind| kind.is_file()) {
                let label = format!("{name}:{}", relative(entry.path(), dir));
                add_file(&mut inputs, label, entry.path())?;
            }
        }
        Ok(inputs)
    }
}

/// Identifies a dependency from a registry or git; the source includes the git revision.
fn external(package: &Package) -> String {
    let source = package
        .source
        .as_ref()
        .map_or("", |source| source.repr.as_str());
    format!("dependency:{}@{} ({source})", package.name, package.version)
}

fn hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

/// Adds a file if it exists.
fn add_file(
    inputs: &mut BTreeMap<String, String>,
    label: String,
    path: &Path,
) -> anyhow::Result<()> {
    let mut hasher = blake3::Hasher::new();
    match fs::File::open(path).and_then(|file| hasher.update_reader(file).map(|_| ())) {
        Ok(()) => {
            inputs.insert(label, hasher.finalize().to_hex().to_string());
            Ok(())
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn add_env<'p>(
    inputs: &mut BTreeMap<String, String>,
    patterns: impl Iterator<Item = &'p str>,
    excluded: &[&str],
) {
    let patterns: Vec<_> = patterns.collect();
    for (name, value) in env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        let matches = |pattern: &&str| {
            pattern
                .strip_suffix('*')
                .map_or(*pattern == name, |prefix| name.starts_with(prefix))
        };
        if patterns.iter().any(matches) && !excluded.contains(&name) {
            let digest = blake3::hash(value.as_encoded_bytes()).to_hex().to_string();
            inputs.insert(format!("env:{name}"), digest);
        }
    }
}

fn add_globs(
    inputs: &mut BTreeMap<String, String>,
    base: &Path,
    owner: &str,
    patterns: &[String],
) -> anyhow::Result<()> {
    for pattern in patterns {
        for path in input_files(base, owner, pattern)? {
            add_file(
                inputs,
                format!("{owner}:input:{}", relative(&path, base)),
                &path,
            )?;
        }
    }
    Ok(())
}

fn input_files(base: &Path, owner: &str, pattern: &str) -> anyhow::Result<Vec<PathBuf>> {
    let escaped = glob::Pattern::escape(&base.to_string_lossy());
    let mut files = Vec::new();
    for path in glob::glob(&format!("{escaped}/{pattern}"))
        .with_context(|| format!("invalid input pattern `{pattern}` of {owner}"))?
    {
        let path = path?;
        if path.is_file() {
            files.push(path);
        }
    }
    Ok(files)
}

/// One list of `inputs` in the configuration.
struct InputList<'a> {
    place: String,
    /// The package and the task that it is for, or all of them.
    package: Option<&'a Package>,
    task: Option<&'a str>,
    dir: &'a Path,
    patterns: &'a [String],
}

fn configured_inputs(workspace: &Workspace) -> anyhow::Result<Vec<InputList<'_>>> {
    let mut lists = vec![InputList {
        place: "inputs".to_owned(),
        package: None,
        task: None,
        dir: workspace.root(),
        patterns: &workspace.config.inputs,
    }];
    for package in &workspace.metadata.packages {
        let Some(config) = workspace.package_config(package) else {
            continue;
        };
        let dir = package.manifest_path.as_std_path().parent();
        let dir = dir.context("manifest has no parent directory")?;
        lists.push(InputList {
            place: format!("packages.{}.inputs", package.name),
            package: Some(package),
            task: None,
            dir,
            patterns: &config.inputs,
        });
        for (task, extra) in &config.tasks {
            lists.push(InputList {
                place: format!("packages.{}.tasks.{task}.inputs", package.name),
                package: Some(package),
                task: Some(task),
                dir,
                patterns: &extra.inputs,
            });
        }
    }
    Ok(lists)
}

/// The `inputs` patterns that match no file, with the place where they are configured. That can
/// be a typo, or a file that only exists on some machines.
pub fn unmatched_inputs(workspace: &Workspace) -> anyhow::Result<Vec<(String, String)>> {
    let mut unmatched = Vec::new();
    for list in configured_inputs(workspace)? {
        for pattern in list.patterns {
            if input_files(list.dir, &list.place, pattern)?.is_empty() {
                unmatched.push((list.place.clone(), pattern.clone()));
            }
        }
    }
    Ok(unmatched)
}

/// The patterns that count for a task of a package, as absolute paths. Unlike a key, they also say
/// something about files that do not exist.
pub fn declared_inputs(
    workspace: &Workspace,
    package: &Package,
    task: &str,
) -> anyhow::Result<Vec<glob::Pattern>> {
    let closure: BTreeSet<_> = workspace
        .closure(package)?
        .into_iter()
        .map(|package| &package.id)
        .collect();
    let mut patterns = Vec::new();
    for list in configured_inputs(workspace)? {
        let applies = match (list.package, list.task) {
            (None, _) => true,
            (Some(owner), None) => closure.contains(&owner.id),
            (Some(owner), Some(name)) => owner.id == package.id && name == task,
        };
        if applies {
            let dir = glob::Pattern::escape(&list.dir.to_string_lossy());
            for pattern in list.patterns {
                let path = normalize(&Path::new(&dir).join(pattern));
                patterns.push(glob::Pattern::new(&path.to_string_lossy())?);
            }
        }
    }
    Ok(patterns)
}

/// A path relative to `base` with `/` separators, so that keys match across machines.
pub fn relative(path: &Path, base: &Path) -> String {
    let path = path.strip_prefix(base).unwrap_or(path);
    let parts: Vec<_> = path
        .components()
        .filter(|part| !matches!(part, Component::RootDir))
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    parts.join("/")
}
