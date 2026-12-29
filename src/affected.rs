//! Finds the packages that changed since a commit, by comparing the keys of both states. That way,
//! the same inputs count as for the cache.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, bail, ensure};
use cargo_metadata::Package;
use tempfile::TempDir;

use crate::{
    cli::AffectedArgs,
    included::Included,
    key::{Key, KeyBuilder},
    store::Store,
    task::{Group, Task},
    workspace::Workspace,
};

/// The branch that a clone starts with.
const DEFAULT_BASE: &str = "origin/HEAD";

/// The workspace as it was at the base commit.
pub struct Base {
    /// `None` if Cargo cannot read it. Everything is affected then.
    workspace: Option<Workspace>,
    _dir: TempDir,
}

impl Base {
    /// Checks out the commit at which the current branch left `reference` into a temporary folder.
    /// The repository itself stays as it is.
    pub fn new(current: &Workspace, reference: Option<&str>) -> anyhow::Result<Self> {
        let root = current.root();
        let reference = reference.unwrap_or(DEFAULT_BASE);
        ensure!(!reference.starts_with('-'), "`{reference}` is not a commit");
        let commit = git(root, &["merge-base", reference, "HEAD"], None).with_context(|| {
            format!(
                "cannot compare with `{reference}`; choose another commit with --base, or fetch \
                 more of the history"
            )
        })?;
        let top = PathBuf::from(git(root, &["rev-parse", "--show-toplevel"], None)?);
        let prefix = git(root, &["rev-parse", "--show-prefix"], None)?;
        let dir = tempfile::tempdir()?;
        // Links to temporary folders would make paths differ. On Windows, git does not know the form
        // of paths that `canonicalize` of the standard library returns.
        let files = dunce::canonicalize(dir.path())?.join("files");
        let index = dir.path().join("index");
        git(&top, &["read-tree", &commit], Some(&index))?;
        let target = format!("--prefix={}/", files.display());
        git(&top, &["checkout-index", "--all", &target], Some(&index))?;
        let base_root = files.join(prefix);
        let lock = root.join("Cargo.lock");
        if base_root.is_dir() && !base_root.join("Cargo.lock").exists() && lock.exists() {
            // Cargo would choose the newest versions, which says nothing about what changed.
            eprintln!("cachew: using the current Cargo.lock for the base, which has none");
            fs::copy(lock, base_root.join("Cargo.lock"))?;
        }
        let workspace = match Workspace::load_base(&base_root, current) {
            Ok(workspace) => Some(workspace),
            Err(error) => {
                eprintln!(
                    "warning: everything counts as affected, because the base is unusable: {error:#}"
                );
                None
            }
        };
        Ok(Self {
            workspace,
            _dir: dir,
        })
    }
}

fn git(dir: &Path, args: &[&str], index: Option<&Path>) -> anyhow::Result<String> {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let output = command.output().context("failed to run git")?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        bail!("git failed: {}", message.trim());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

/// Compares packages of the current workspace with those of the base.
pub struct Comparison<'a> {
    now: &'a Workspace,
    base: &'a Base,
    store: &'a Store,
    included: Included<'a>,
}

impl<'a> Comparison<'a> {
    pub fn new(now: &'a Workspace, base: &'a Base, store: &'a Store) -> Self {
        Self {
            now,
            base,
            store,
            included: Included::scan(now),
        }
    }

    /// The inputs of a task that differ for each affected package. `together` are the packages that
    /// are built in one go, if the task does that.
    pub fn changes<'p>(
        &self,
        task: &Task,
        packages: &[&'p Package],
        together: Option<(Group, &[&Package])>,
    ) -> anyhow::Result<Vec<(&'p Package, Vec<String>)>> {
        let Some(base) = &self.base.workspace else {
            let all = packages.iter();
            return Ok(all
                .map(|package| (*package, vec!["the base is unusable".to_owned()]))
                .collect());
        };
        let (now_keys, base_keys) = (
            KeyBuilder::for_comparison(self.now)?,
            KeyBuilder::for_comparison(base)?,
        );
        let old: BTreeMap<_, _> = base
            .metadata
            .workspace_packages()
            .into_iter()
            .map(|package| (package.name.as_str(), package))
            .collect();
        let old_together: Vec<_> = together
            .iter()
            .flat_map(|(_, all)| all.iter())
            .filter_map(|package| old.get(package.name.as_str()).copied())
            .collect();
        let key = |keys: &KeyBuilder<'_>, package: &Package, all: &[&Package]| match together {
            Some((group, _)) => {
                keys.group_key(package, &task.name, &group.key_command(&task.extra), all)
            }
            None => keys.key(package, &task.name, &task.command),
        };
        let mut affected = Vec::new();
        for &package in packages {
            let all = together.map_or(&[][..], |(_, all)| all);
            let after = key(&now_keys, package, all)?;
            let changes = match old.get(package.name.as_str()) {
                Some(old) => {
                    let before = key(&base_keys, old, &old_together)?;
                    // What only a build knows about: from this folder, or from the cache.
                    let mut late = self.included.missing_from(&after, package)?;
                    late.extend(
                        self.store
                            .get(&after.hash)
                            .map_or_default(|entry| entry.included),
                    );
                    let after = after.with_compiled(self.now, &late)?;
                    let before = before.with_compiled(base, &late)?;
                    self.relevant(&after, &before)?
                }
                None => vec!["new package".to_owned()],
            };
            if !changes.is_empty() {
                affected.push((package, changes));
            }
        }
        Ok(affected)
    }

    /// Leaves out what the base cannot have: files that git ignores or that are elsewhere.
    fn relevant(&self, after: &Key, before: &Key) -> anyhow::Result<Vec<String>> {
        let root = self.now.root();
        let folders = self.now.local_folders()?;
        let differences = after.differences(before);
        let repository = self.now.repository();
        let files: Vec<_> = differences
            .iter()
            .map(|(label, _)| Key::file(label, root, &folders))
            .collect();
        let inside: BTreeSet<_> = files
            .iter()
            .flatten()
            .filter(|file| file.starts_with(repository))
            .cloned()
            .collect();
        let ignored = self.now.ignored(&inside);
        let is_relevant = |file: &Option<PathBuf>| {
            file.as_ref()
                .is_none_or(|file| inside.contains(file) && !ignored.contains(file))
        };
        Ok(differences
            .into_iter()
            .zip(&files)
            .filter(|(_, file)| is_relevant(file))
            .map(|((label, note), _)| format!("{label}{note}"))
            .collect())
    }
}

/// Lists the affected packages.
pub fn list(args: &AffectedArgs) -> anyhow::Result<bool> {
    let workspace = Workspace::load(false)?;
    let store = Store::new(&workspace.config, workspace.root())?;
    let base = Base::new(&workspace, args.base.as_deref())?;
    let comparison = Comparison::new(&workspace, &base, &store);
    let packages = workspace.select(&[], &[])?;
    // Some inputs only count for one task, so look at all of them.
    let mut names = BTreeSet::from(["test"]);
    names.extend(
        workspace
            .config
            .packages
            .values()
            .flat_map(|package| package.tasks.keys().map(String::as_str)),
    );
    names.extend(
        workspace
            .config
            .tasks
            .iter()
            .filter(|(_, task)| !task.once && !task.depends_on.is_empty())
            .map(|(name, _)| name.as_str()),
    );
    let mut affected: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for name in names {
        let task = Task::resolve(name, &workspace.config, &[])?;
        for (package, changes) in comparison.changes(&task, &packages, None)? {
            affected.entry(package.name.as_str()).or_insert(changes);
        }
    }
    for (package, changes) in &affected {
        eprintln!("cachew: affected {package} ({})", short(changes));
    }
    let names: Vec<_> = affected.keys().collect();
    if args.json {
        println!("{}", serde_json::to_string(&names)?);
    } else {
        for name in names {
            println!("{name}");
        }
    }
    Ok(true)
}

fn short(changes: &[String]) -> String {
    let reason = crate::summary::Reason {
        text: "changed".to_owned(),
        changes: changes.to_vec(),
    };
    reason.short()
}
