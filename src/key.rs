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
    entry::Artifact,
    included::{literal_includes, normalize, relative_path},
    manifest::{RootManifest, may_read_manifest},
    once,
    store::Local,
    summary::Reason,
    task::Task,
    workspace::{Workspace, cargo_config_files},
};

/// Bump when the meaning of a key or the entry format changes.
const SCHEMA: &str = "3";

/// The reason for a miss although nothing changed.
pub const SAME_INPUTS: &str = "same inputs, but no usable result is cached";

/// Starts the labels of files outside of a package that its source code names in macros such as
/// `include_str!`. Package names have no spaces.
const INCLUDED: &str = "included file:";

/// Starts the labels of files that only the compiler or a build script knew about. Folders end with
/// a slash.
const COMPILED: &str = "compiled file:";

/// Starts the labels of variables that only a build script knew about.
const SCRIPT_ENV: &str = "build script variable:";

/// Starts the labels of files that belong to a task without a package.
const TASK_FILE: &str = "input file:";

/// Starts the labels of what tasks without a package have created.
const RESULT: &str = "result of task ";

/// Tells variables apart from files in a list of late inputs.
const ENV_PREFIX: &str = "env:";

/// The manifest of the workspace as a whole. Most packages only depend on parts of it.
const ROOT_MANIFEST: &str = "workspace:Cargo.toml";

/// Files outside a package that change how it is built, linted or tested.
const ROOT_FILES: &[&str] = &[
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
            // What a test can reach of them is part of its own hash.
            if label.starts_with(INCLUDED) {
                return true;
            }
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

    /// The outputs of tasks without a package that the key covers as a whole.
    pub fn created(&self, workspace: &Workspace) -> Vec<PathBuf> {
        let names = self.inputs.keys();
        names
            .filter_map(|label| workspace.config.tasks.get(label.strip_prefix(RESULT)?))
            .flat_map(|task| &task.outputs)
            .map(|output| normalize(&workspace.root().join(output)))
            .collect()
    }

    pub fn has(&self, label: &str) -> bool {
        self.inputs.contains_key(label)
    }

    /// Whether an included file, relative to the workspace root, is in the key.
    pub fn includes(&self, file: &str) -> bool {
        self.has(&format!("{INCLUDED}{file}")) || self.has(&format!("{COMPILED}{file}"))
    }

    /// Whether a variable is in the key, or never has to be. Returns its name for a list of late
    /// inputs otherwise.
    pub fn missing_env(&self, name: &str) -> Option<String> {
        let is_known = ["env:", SCRIPT_ENV]
            .iter()
            .any(|prefix| self.has(&format!("{prefix}{name}")));
        // Compiler caches must not change results, and Cargo sets the output folder itself.
        let is_excluded =
            ENV_EXCLUDED.contains(&name) || matches!(name, "RUSTC_WRAPPER" | "OUT_DIR");
        (!is_known && !is_excluded).then(|| format!("{ENV_PREFIX}{name}"))
    }

    /// The key as it is known before a build, without what only the build knew about.
    pub fn base(&self) -> Self {
        let mut inputs = self.inputs.clone();
        inputs.retain(|label, _| !is_late(label));
        Self::new(inputs)
    }

    /// The late inputs: files, folders and variables that only the build knew about.
    pub fn compiled(&self) -> BTreeSet<String> {
        self.inputs
            .keys()
            .filter_map(|label| {
                let variable = label.strip_prefix(SCRIPT_ENV);
                variable
                    .map(|name| format!("{ENV_PREFIX}{name}"))
                    .or_else(|| label.strip_prefix(COMPILED).map(str::to_owned))
            })
            .collect()
    }

    /// Adds the current state of late inputs. Files are relative to the workspace root.
    pub fn with_compiled(
        &self,
        workspace: &Workspace,
        late: &BTreeSet<String>,
    ) -> anyhow::Result<Self> {
        let mut inputs = self.inputs.clone();
        for file in late {
            if let Some(name) = file.strip_prefix(ENV_PREFIX) {
                let value = env::var_os(name).map_or_else(
                    || "unset".to_owned(),
                    |value| blake3::hash(value.as_encoded_bytes()).to_hex().to_string(),
                );
                inputs.insert(format!("{SCRIPT_ENV}{name}"), value);
                continue;
            }
            let label = format!("{COMPILED}{file}");
            let path = workspace.root().join(file);
            if file.ends_with('/') {
                if path.is_dir() {
                    inputs.insert(label.clone(), hash_folder(workspace, &path)?);
                }
            } else {
                add_file(&mut inputs, label.clone(), &path)?;
            }
            inputs.entry(label).or_insert_with(|| "missing".to_owned());
        }
        Ok(Self::new(inputs))
    }

    /// Takes out the included files that did not exist for `before`, and returns them as well.
    pub fn without_new_includes(&self, before: &Self) -> (Self, BTreeSet<String>) {
        let mut inputs = self.inputs.clone();
        let mut new = BTreeSet::new();
        inputs.retain(|label, _| match label.strip_prefix(INCLUDED) {
            Some(file) if !before.has(label) => {
                new.insert(file.to_owned());
                false
            }
            _ => true,
        });
        (Self::new(inputs), new)
    }

    /// All inputs with their hashes.
    pub fn inputs(&self) -> impl Iterator<Item = (&str, &str)> {
        let inputs = self.inputs.iter();
        inputs.map(|(label, hash)| (label.as_str(), hash.as_str()))
    }

    /// All files in the key, given the folders of the local packages by label.
    pub fn files(&self, root: &Path, folders: &BTreeMap<String, &Path>) -> BTreeSet<PathBuf> {
        self.inputs
            .keys()
            .filter_map(|label| Self::file(label, root, folders))
            .collect()
    }

    /// The file that a label stands for, if it does.
    pub fn file(label: &str, root: &Path, folders: &BTreeMap<String, &Path>) -> Option<PathBuf> {
        let mut prefixes = [INCLUDED, COMPILED, TASK_FILE].iter();
        if let Some(file) = prefixes.find_map(|prefix| label.strip_prefix(prefix)) {
            return Some(normalize(&root.join(file)));
        }
        let (owner, file) = label.split_once(':')?;
        let path = match owner {
            "manifest" => folders.get(file)?.join("Cargo.toml"),
            "cargo-config" => cargo_config_files(root)
                .into_iter()
                .find_map(|(name, path)| (name == label).then_some(path))?,
            "workspace" => root.join(file.strip_prefix("input:").unwrap_or(file)),
            _ => folders
                .get(owner)?
                .join(file.strip_prefix("input:").unwrap_or(file)),
        };
        Some(normalize(&path))
    }

    /// The labels of all inputs that differ from an earlier key, each with a note.
    pub fn differences(&self, previous: &Self) -> Vec<(String, &'static str)> {
        let labels: BTreeSet<_> = self.inputs.keys().chain(previous.inputs.keys()).collect();
        labels
            .into_iter()
            .filter_map(|label| {
                let note = match (previous.inputs.get(label), self.inputs.get(label)) {
                    (None, _) => " (new)",
                    // They are only known after a build.
                    (_, None) if is_late(label) => return None,
                    (_, None) => " (removed)",
                    (old, new) if old != new => "",
                    _ => return None,
                };
                Some((label.clone(), note))
            })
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
        let changes: Vec<_> = self
            .differences(previous)
            .into_iter()
            // The previous key can come from a remote, so keep it from controlling the terminal.
            .map(|(label, note)| format!("{label}{note}").replace(char::is_control, "?"))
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
    /// Whether to look at what the tasks before use, and not at what they created.
    ignore_outputs: bool,
    /// `None` if the manifest of the workspace counts as a whole for all packages.
    manifest: Option<RootManifest>,
    /// The state of the outputs of tasks, if it is not the one on disk.
    results: BTreeMap<String, String>,
    /// What each package inherits from it, by the path of its own manifest.
    inherited: RefCell<HashMap<PathBuf, BTreeMap<String, String>>>,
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
        // Cargo also warns about the manifest of the workspace, and that can be an error then.
        let mut strict = env::var_os("CARGO_BUILD_WARNINGS").is_some();
        for (label, path) in cargo_config_files(root) {
            add_file(&mut common, label, &path)?;
            let config = fs::read_to_string(&path).unwrap_or_default();
            unified |= config.contains("feature-unification");
            strict |= sets_warnings(&config);
        }
        let path = root.join("Cargo.toml");
        let manifest = fs::read_to_string(&path)
            .ok()
            .and_then(|text| RootManifest::parse(&text))
            .filter(|_| !unified && !strict);
        if let Some(manifest) = &manifest {
            common.insert("workspace settings".to_owned(), hash(&manifest.common));
        } else {
            add_file(&mut common, ROOT_MANIFEST.to_owned(), &path)?;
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
        add_globs(
            &mut common,
            workspace,
            root,
            "workspace",
            &workspace.config.inputs,
        )?;
        Ok(Self {
            workspace,
            common,
            packages: RefCell::default(),
            ignore_outputs: false,
            manifest,
            results: BTreeMap::new(),
            inherited: RefCell::default(),
        })
    }

    /// For a run that changes nothing, given what the tasks before would have created.
    pub fn with_results(
        workspace: &'a Workspace,
        results: BTreeMap<String, String>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            results,
            ..Self::new(workspace)?
        })
    }

    /// For states of the workspace in which nothing was built.
    pub fn for_comparison(workspace: &'a Workspace) -> anyhow::Result<Self> {
        Ok(Self {
            ignore_outputs: true,
            ..Self::new(workspace)?
        })
    }

    /// Adds what a local package inherits from the manifest of the workspace.
    fn add_inherited(
        &self,
        inputs: &mut BTreeMap<String, String>,
        package: &Package,
    ) -> anyhow::Result<()> {
        let path = package.manifest_path.as_std_path();
        let Some(root) = self.manifest.as_ref() else {
            return Ok(());
        };
        if let Some(inherited) = self.inherited.borrow().get(path) {
            inputs.extend(inherited.clone());
            return Ok(());
        }
        let text = fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let mut inherited = BTreeMap::new();
        if let Some(values) = root.inherited_by(&text) {
            for (name, value) in values {
                inherited.insert(format!("inherited:{name}"), hash(value));
            }
        } else {
            self.add_root_manifest(&mut inherited)?;
        }
        inputs.extend(inherited.clone());
        self.inherited
            .borrow_mut()
            .insert(path.to_owned(), inherited);
        Ok(())
    }

    fn add_root_manifest(&self, inputs: &mut BTreeMap<String, String>) -> anyhow::Result<()> {
        let path = self.workspace.root().join("Cargo.toml");
        add_file(inputs, ROOT_MANIFEST.to_owned(), &path)
    }

    /// The key of a task that runs once for the whole workspace.
    pub fn once_key(&self, name: &str, command: &[String]) -> anyhow::Result<Key> {
        let config = self.workspace.config.tasks.get(name);
        let config = config.with_context(|| format!("the task `{name}` is not configured"))?;
        let root = self.workspace.root();
        let mut inputs = self.common.clone();
        self.add_root_manifest(&mut inputs)?;
        inputs.insert("command".to_owned(), hash(&command.join("\0")));
        inputs.insert("outputs".to_owned(), hash(&config.outputs.join("\0")));
        if let Some(dir) = &config.dir {
            inputs.insert("dir".to_owned(), hash(dir));
        }
        add_env(&mut inputs, config.env.iter().map(String::as_str), &[]);
        let outputs: Vec<_> = config
            .outputs
            .iter()
            .map(|output| normalize(&root.join(output)))
            .collect();
        let patterns = if config.inputs.is_empty() {
            config.dir.as_slice()
        } else {
            &config.inputs
        };
        for pattern in patterns {
            let folder = normalize(&root.join(pattern));
            let files = if folder.is_dir() {
                self.list(&folder, true)?
            } else {
                matches(root, name, pattern)?
            };
            for file in files.iter().map(|file| normalize(file)) {
                if file.is_file() && !outputs.iter().any(|output| file.starts_with(output)) {
                    let label = format!("{TASK_FILE}{}", relative_path(&file, root));
                    add_file(&mut inputs, label, &file)?;
                }
            }
        }
        self.add_needed(&mut inputs, name, None)?;
        Ok(Key::new(inputs))
    }

    /// Adds the results of the tasks that a task depends on.
    fn add_needed(
        &self,
        inputs: &mut BTreeMap<String, String>,
        task: &str,
        package: Option<&str>,
    ) -> anyhow::Result<()> {
        let config = &self.workspace.config;
        for name in once::direct(config, task, package) {
            let needed = Task::resolve(name, config, &[])?;
            let settings = config.tasks.get(name);
            let settings = settings.with_context(|| format!("no settings for `{name}`"))?;
            // With the same outputs, it does not matter what they were made from.
            let state = if self.ignore_outputs || settings.outputs.is_empty() {
                self.once_key(name, &needed.command)?.hash
            } else if let Some(state) = self.results.get(name) {
                state.clone()
            } else {
                let mut files = Vec::new();
                for output in once::outputs(self.workspace, settings)? {
                    if output.exists() {
                        files.extend(once::read(self.workspace, &output)?);
                    }
                }
                hash_artifacts(&files)
            };
            inputs.insert(format!("{RESULT}{name}"), state);
        }
        Ok(())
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
        // Nothing is known about what other commands read.
        let custom = self.workspace.config.tasks.get(task);
        if custom.is_some_and(|task| task.command.is_some()) {
            self.add_root_manifest(&mut inputs)?;
        }
        let config = self.workspace.package_config(package);
        if let Some(extra) = config.and_then(|config| config.tasks.get(task)) {
            let dir = package.manifest_path.as_std_path().parent();
            let dir = dir.context("manifest has no parent directory")?;
            let name = self.workspace.label(package);
            add_env(&mut inputs, extra.env.iter().map(String::as_str), &[]);
            add_globs(&mut inputs, self.workspace, dir, &name, &extra.inputs)?;
        }
        self.add_needed(&mut inputs, task, Some(package.name.as_str()))?;
        // What the tasks before create is in the key already, and may not exist yet.
        let created = Key::new(inputs.clone()).created(self.workspace);
        let root = self.workspace.root();
        inputs.retain(|label, _| {
            let file = label
                .strip_prefix(INCLUDED)
                .map(|file| normalize(&root.join(file)));
            file.is_none_or(|file| !created.iter().any(|output| file.starts_with(output)))
        });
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
                    self.add_inherited(&mut inputs, dependency)?;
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
        self.add_includes(name, dir, &mut inputs)?;
        self.add_inherited(&mut inputs, package)?;
        if !dir.starts_with(self.workspace.root()) {
            // It may inherit settings from another workspace.
            for (depth, parent) in dir.ancestors().enumerate().skip(1) {
                let label = format!("{name}:parent-manifest:{depth}");
                add_file(&mut inputs, label, &parent.join("Cargo.toml"))?;
            }
        }
        if let Some(config) = self.workspace.package_config(package) {
            add_env(&mut inputs, config.env.iter().map(String::as_str), &[]);
            add_globs(&mut inputs, self.workspace, dir, name, &config.inputs)?;
        }
        self.packages
            .borrow_mut()
            .insert(package.id.clone(), inputs.clone());
        Ok(inputs)
    }

    /// Adds the files outside of a package, or ignored by git, that its source code includes or, for
    /// the manifest of the workspace, may read.
    fn add_includes(
        &self,
        name: &str,
        dir: &Path,
        inputs: &mut BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let sources: Vec<_> = inputs
            .keys()
            .filter_map(|label| Some(dir.join(label.strip_prefix(name)?.strip_prefix(':')?)))
            .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
            .collect();
        for source in sources {
            let bytes = fs::read(&source)
                .with_context(|| format!("failed to read {}", source.display()))?;
            let text = String::from_utf8_lossy(&bytes);
            if may_read_manifest(&text) {
                self.add_root_manifest(inputs)?;
            }
            for path in literal_includes(&text) {
                let file = normalize(&source.parent().unwrap_or(dir).join(path));
                let is_own = file.starts_with(dir)
                    && inputs.contains_key(&format!("{name}:{}", relative(&file, dir)));
                if !is_own && file.is_file() {
                    let label = relative_path(&file, self.workspace.root());
                    add_file(inputs, format!("{INCLUDED}{label}"), &file)?;
                }
            }
        }
        Ok(())
    }

    fn package_files(
        &self,
        name: &str,
        dir: &Path,
        git_ignore: bool,
    ) -> anyhow::Result<BTreeMap<String, String>> {
        let mut inputs = BTreeMap::new();
        for file in self.list(dir, git_ignore)? {
            let label = format!("{name}:{}", relative(&file, dir));
            add_file(&mut inputs, label, &file)?;
        }
        Ok(inputs)
    }

    /// The files in a folder that can be inputs.
    fn list(&self, dir: &Path, git_ignore: bool) -> anyhow::Result<Vec<PathBuf>> {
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
        let mut files = Vec::new();
        for entry in walk {
            let entry = entry.with_context(|| format!("failed to list {}", dir.display()))?;
            if entry.file_type().is_some_and(|kind| kind.is_file()) {
                files.push(entry.into_path());
            }
        }
        Ok(files)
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

/// Whether a configuration of Cargo has the setting `build.warnings`.
pub fn sets_warnings(config: &str) -> bool {
    let table = config.parse::<toml::Table>();
    table.map_or_else(
        |_| config.contains("warnings"),
        |table| {
            let build = table.get("build");
            build.is_some_and(|build| build.get("warnings").is_some())
        },
    )
}

/// Whether an input is only known after a build.
fn is_late(label: &str) -> bool {
    label.starts_with(COMPILED) || label.starts_with(SCRIPT_ENV)
}

/// All files in a folder that a build script watches, except for what Cargo and git put there.
pub fn folder_files(workspace: &Workspace, dir: &Path) -> anyhow::Result<BTreeSet<PathBuf>> {
    let outputs = [workspace.target_dir(), workspace.build_dir()].map(Path::to_owned);
    let walk = WalkBuilder::new(dir)
        .standard_filters(false)
        .follow_links(true)
        .filter_entry(move |entry| {
            !outputs.iter().any(|output| entry.path() == output)
                && entry.file_name() != ".git"
                && entry.file_name() != ".DS_Store"
        })
        .build();
    let mut files = BTreeSet::new();
    for entry in walk {
        let entry = entry.with_context(|| format!("failed to list {}", dir.display()))?;
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            files.insert(entry.into_path());
        }
    }
    Ok(files)
}

/// Stands for the outputs of a task.
pub fn hash_artifacts(files: &[Artifact]) -> String {
    let files = files.iter().map(|file| {
        let hash = blake3::hash(&file.data).to_hex().to_string();
        (file.path.clone(), format!("{hash} {}", file.executable))
    });
    Key::new(files.collect()).hash
}

fn hash_folder(workspace: &Workspace, dir: &Path) -> anyhow::Result<String> {
    let mut inputs = BTreeMap::new();
    for file in folder_files(workspace, dir)? {
        add_file(&mut inputs, relative(&file, dir), &file)?;
    }
    Ok(Key::new(inputs).hash)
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
    workspace: &Workspace,
    base: &Path,
    owner: &str,
    patterns: &[String],
) -> anyhow::Result<()> {
    let git = workspace.root().join(".git");
    let is_skipped = |dir: &Path| {
        let dir = normalize(dir);
        [workspace.target_dir(), workspace.build_dir(), &git]
            .iter()
            .any(|skipped| dir.starts_with(skipped))
    };
    for pattern in patterns {
        for path in matches(base, owner, pattern)? {
            let label = format!("{owner}:input:{}", relative(&path, base));
            if path.is_file() {
                add_file(inputs, label, &path)?;
            } else if path.is_dir() && !is_skipped(&path) {
                // Something that lists the parent folder sees this one, but not what is in it.
                inputs.insert(format!("{label}/"), String::new());
            }
        }
    }
    Ok(())
}

fn matches(base: &Path, owner: &str, pattern: &str) -> anyhow::Result<Vec<PathBuf>> {
    let escaped = glob::Pattern::escape(&base.to_string_lossy());
    let paths = glob::glob(&format!("{escaped}/{pattern}"))
        .with_context(|| format!("invalid input pattern `{pattern}` of {owner}"))?;
    Ok(paths.collect::<Result<_, _>>()?)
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
            let paths = matches(list.dir, &list.place, pattern)?;
            // Naming a folder does not add the files in it.
            let is_folder = !pattern.contains(['*', '?', '[']);
            if !paths.iter().any(|path| path.is_file() || !is_folder) {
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
