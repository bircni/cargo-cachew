use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, bail, ensure};
use cargo_metadata::{DependencyKind, Metadata, MetadataCommand, Node, Package, PackageId};

use crate::{
    config::{Config, FILE, PackageConfig},
    once, task,
};

pub struct Workspace {
    pub metadata: Metadata,
    pub config: Config,
    /// Tracked files that `.gitignore` would otherwise hide from hashing.
    pub tracked_ignored: Vec<PathBuf>,
    /// Version strings of the tools that take part in a build.
    pub toolchain: BTreeMap<&'static str, String>,
}

impl Workspace {
    pub fn load(with_nextest: bool) -> anyhow::Result<Self> {
        let mut workspace = Self::read(None)?;
        let root = workspace.root();
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let mut toolchain = BTreeMap::from([
            ("rustc", version(rustc, &["-vV"], root)?),
            ("cargo", version(cargo(), &["-V"], root)?),
        ]);
        if with_nextest {
            let nextest = version(cargo(), &["nextest", "--version"], root)?;
            toolchain.insert("nextest", nextest);
        }
        workspace.toolchain = toolchain;
        Ok(workspace)
    }

    /// Loads another state of the workspace, to compare it with this one. The tools count as the
    /// same, because a file that selects others is an input itself.
    pub fn load_base(root: &Path, current: &Self) -> anyhow::Result<Self> {
        let mut workspace = Self::read(Some(root))?;
        workspace.toolchain.clone_from(&current.toolchain);
        Ok(workspace)
    }

    /// Reads everything but the versions of the tools.
    fn read(dir: Option<&Path>) -> anyhow::Result<Self> {
        // Optional dependencies only show up in the graph when their feature is on. Resolving
        // with all features gives a superset, so the key never misses a dependency.
        let mut command = MetadataCommand::new();
        command.other_options(vec!["--all-features".to_owned()]);
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        let metadata = command.exec()?;
        let root = metadata.workspace_root.as_std_path();
        let config = Config::load(root)?;
        once::check(&config)?;
        for (name, settings) in &config.packages {
            let mut local = metadata
                .packages
                .iter()
                .filter(|package| package.source.is_none());
            ensure!(
                local.any(|package| package.name.as_str() == name),
                "{FILE} has settings for `{name}`, which is not a local package"
            );
            for task in settings.tasks.keys() {
                ensure!(
                    task::exists(task, &config),
                    "{FILE} has inputs for the unknown task `{task}` of `{name}`"
                );
            }
        }
        let tracked_ignored = tracked_ignored(root);
        Ok(Self {
            metadata,
            config,
            tracked_ignored,
            toolchain: BTreeMap::new(),
        })
    }

    pub fn root(&self) -> &Path {
        self.metadata.workspace_root.as_std_path()
    }

    /// The folder of the git repository, or the workspace if there is none.
    pub fn repository(&self) -> &Path {
        repository_folder(self.root(), dirs::home_dir().as_deref())
    }

    /// The folders of all local packages by label.
    pub fn local_folders(&self) -> anyhow::Result<BTreeMap<String, &Path>> {
        let packages = self.metadata.packages.iter();
        packages
            .filter(|package| package.source.is_none())
            .map(|package| {
                let dir = package.manifest_path.as_std_path().parent();
                let dir = dir.context("manifest has no parent directory")?;
                Ok((self.label(package), dir))
            })
            .collect()
    }

    /// Which of these files git would ignore. Outside of a repository, none.
    pub fn ignored(&self, files: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
        // Few at a time, because the length of a command line is limited.
        // Git puts paths with `\` in quotes, so on Windows it gets them with `/`, which means the same.
        let files: Vec<_> = files
            .iter()
            .map(|file| match file.to_str() {
                Some(file) if cfg!(windows) => file.replace('\\', "/").into(),
                _ => file.clone(),
            })
            .collect();
        let ignored = files.chunks(100).flat_map(|files| {
            let output = Command::new("git")
                .args(["-c", "core.quotePath=false", "check-ignore", "--"])
                .args(files)
                .current_dir(self.root())
                .output();
            let text = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
            let paths = text.unwrap_or_default();
            paths.lines().map(PathBuf::from).collect::<Vec<_>>()
        });
        ignored.collect()
    }

    /// The directory with the compiled standard library of the host.
    pub fn std_libs(&self) -> anyhow::Result<PathBuf> {
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let sysroot = version(rustc, &["--print", "sysroot"], self.root())?;
        let host = self
            .toolchain
            .get("rustc")
            .and_then(|version| version.lines().find_map(|line| line.strip_prefix("host: ")))
            .context("rustc did not name its host")?;
        Ok(Path::new(sysroot.trim())
            .join("lib/rustlib")
            .join(host)
            .join("lib"))
    }

    pub fn package_config(&self, package: &Package) -> Option<&PackageConfig> {
        self.config
            .packages
            .get(package.name.as_str())
            .filter(|_| package.source.is_none())
    }

    /// A name for the project that is the same in all of its checkouts: the owner and repository
    /// of the git remote, or else the name of the folder.
    pub fn project(&self) -> String {
        let remote = Command::new("git")
            .args(["config", "--get", "remote.origin.url"])
            .current_dir(self.root())
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|url| repository(&url));
        remote.unwrap_or_else(|| {
            let folder = self.root().file_name().unwrap_or_default();
            folder.to_string_lossy().into_owned()
        })
    }

    /// Where Cargo keeps intermediate files, which is the target directory by default.
    pub fn build_dir(&self) -> &Path {
        self.metadata
            .build_directory
            .as_ref()
            .map_or_else(|| self.target_dir(), |dir| dir.as_std_path())
    }

    pub fn target_dir(&self) -> &Path {
        self.metadata.target_directory.as_std_path()
    }

    /// Names a local package in a key. The version is only added if the name is not unique.
    pub fn label(&self, package: &Package) -> String {
        let mut local = self
            .metadata
            .packages
            .iter()
            .filter(|other| other.source.is_none());
        if local.any(|other| other.name == package.name && other.id != package.id) {
            format!("{}@{}", package.name, package.version)
        } else {
            package.name.to_string()
        }
    }

    pub fn select(&self, include: &[String], exclude: &[String]) -> anyhow::Result<Vec<&Package>> {
        let members = self.metadata.workspace_packages();
        for name in include.iter().chain(exclude) {
            if !members.iter().any(|package| package.name.as_str() == name) {
                bail!("package `{name}` is not a workspace member");
            }
        }
        let listed = |names: &[String], package: &Package| {
            names.iter().any(|name| name == package.name.as_str())
        };
        Ok(members
            .into_iter()
            .filter(|package| include.is_empty() || listed(include, package))
            .filter(|package| !listed(exclude, package))
            .collect())
    }

    /// The package and everything it can be built from. Dev-dependencies only count for the
    /// package itself, because Cargo does not build those of its dependencies.
    pub fn closure(&self, package: &Package) -> anyhow::Result<Vec<&Package>> {
        let resolve = self
            .metadata
            .resolve
            .as_ref()
            .context("cargo metadata has no graph")?;
        let nodes: HashMap<&PackageId, &Node> =
            resolve.nodes.iter().map(|node| (&node.id, node)).collect();
        let mut seen = HashSet::from([&package.id]);
        let mut pending = vec![&package.id];
        while let Some(id) = pending.pop() {
            let node = nodes
                .get(id)
                .with_context(|| format!("{id} is not in the graph"))?;
            for dep in &node.deps {
                let dev_only = !dep.dep_kinds.is_empty()
                    && dep
                        .dep_kinds
                        .iter()
                        .all(|kind| kind.kind == DependencyKind::Development);
                if (id == &package.id || !dev_only) && seen.insert(&dep.pkg) {
                    pending.push(&dep.pkg);
                }
            }
        }
        Ok(self
            .metadata
            .packages
            .iter()
            .filter(|package| seen.contains(&package.id))
            .collect())
    }
}

/// The folder of the git repository around a workspace, because tests often use files next to it. A
/// repository for the whole home folder is too large to watch.
pub fn repository_folder<'a>(workspace: &'a Path, home: Option<&Path>) -> &'a Path {
    workspace
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .filter(|dir| home.is_none_or(|home| !home.starts_with(dir)))
        .unwrap_or(workspace)
}

/// Finds a setting that conflicts with the hooks for grouped test runs, in the environment or in a
/// Cargo configuration file.
pub fn hook_conflict(root: &Path) -> Option<String> {
    let runner = std::env::vars_os().find_map(|(name, _)| {
        let name = name.into_string().ok()?;
        (name.starts_with("CARGO_TARGET_") && name.ends_with("_RUNNER")).then_some(name)
    });
    runner.or_else(|| {
        cargo_config_files(root).into_iter().find_map(|(_, path)| {
            let config: toml::Table = std::fs::read_to_string(&path).ok()?.parse().ok()?;
            let rustdoc = config
                .get("build")
                .is_some_and(|build| build.get("rustdoc").is_some());
            let runner = config
                .get("target")
                .and_then(toml::Value::as_table)
                .is_some_and(|targets| targets.values().any(|table| table.get("runner").is_some()));
            (rustdoc || runner).then(|| path.display().to_string())
        })
    })
}

/// Where Cargo looks for its configuration, with labels that do not depend on the machine.
pub fn cargo_config_files(root: &Path) -> Vec<(String, PathBuf)> {
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".cargo")));
    root.ancestors()
        .enumerate()
        .map(|(depth, dir)| (depth.to_string(), dir.join(".cargo")))
        .chain(home.map(|dir| ("home".to_owned(), dir)))
        .flat_map(|(label, dir)| {
            ["config.toml", "config"]
                .map(|name| (format!("cargo-config:{label}:{name}"), dir.join(name)))
        })
        .collect()
}

/// `owner/name` for the URL of a git remote, which may use HTTPS or SSH.
pub fn repository(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let mut parts = url.rsplit(['/', ':']);
    let (name, owner) = (parts.next()?, parts.next()?);
    (!name.is_empty() && !owner.is_empty()).then(|| format!("{owner}/{name}"))
}

/// The root of the workspace around the current directory, if there is one.
pub fn find_root() -> Option<PathBuf> {
    let output = Command::new(cargo())
        .args(["locate-project", "--workspace", "--message-format=plain"])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let manifest = String::from_utf8(output.stdout).ok()?;
    Path::new(manifest.trim()).parent().map(Path::to_owned)
}

/// The Cargo that invoked this plugin, or the one in `PATH`.
pub fn cargo() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}

fn version(program: OsString, args: &[&str], dir: &Path) -> anyhow::Result<String> {
    let name = program.to_string_lossy().into_owned();
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .with_context(|| format!("failed to run {name}"))?;
    ensure!(
        output.status.success(),
        "`{name} {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn tracked_ignored(root: &Path) -> Vec<PathBuf> {
    // Not being in a git repository is fine: nothing is ignored then.
    let output = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output();
    output
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map_or_default(|files| {
            files
                .split('\0')
                .filter(|file| !file.is_empty())
                .map(|file| root.join(file))
                .collect()
        })
}
