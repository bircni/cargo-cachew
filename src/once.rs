//! Tasks with `once = true`, which run for the whole workspace instead of for each package. Others can
//! depend on them, for example a build that embeds a web page.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, bail, ensure};

use crate::{
    config::{Config, FILE, TaskConfig},
    entry::{Artifact, Entry, artifact},
    included::normalize,
    key::folder_files,
    workspace::Workspace,
};

/// Finds mistakes in the settings of tasks.
pub fn check(config: &Config) -> anyhow::Result<()> {
    for (name, task) in &config.tasks {
        if task.once {
            ensure!(
                task.command.is_some(),
                "{FILE}: the task `{name}` has `once` but no command"
            );
            ensure!(
                task.dir.is_some() || !task.inputs.is_empty(),
                "{FILE}: the task `{name}` needs `dir` or `inputs`, because it has no package"
            );
        } else {
            ensure!(
                task.dir.is_none()
                    && task.inputs.is_empty()
                    && task.env.is_empty()
                    && task.outputs.is_empty(),
                "{FILE}: `dir`, `inputs`, `env` and `outputs` of the task `{name}` need `once = true`"
            );
        }
        dependencies(config, name, None)?;
    }
    for (package, settings) in &config.packages {
        for task in settings.tasks.keys() {
            dependencies(config, task, Some(package))?;
        }
    }
    Ok(())
}

/// The tasks that a task needs directly, for one package or in general.
pub fn direct<'c>(config: &'c Config, task: &str, package: Option<&str>) -> BTreeSet<&'c str> {
    let general = config.tasks.get(task).map(|task| &task.depends_on);
    let own = package
        .and_then(|package| config.packages.get(package)?.tasks.get(task))
        .map(|task| &task.depends_on);
    let names = general.into_iter().chain(own).flatten();
    names.map(String::as_str).collect()
}

/// All tasks that have to run before a task, in that order.
pub fn dependencies<'c>(
    config: &'c Config,
    task: &str,
    package: Option<&str>,
) -> anyhow::Result<Vec<&'c str>> {
    let mut order = Vec::new();
    let mut path = vec![task.to_owned()];
    for name in direct(config, task, package) {
        visit(config, name, &mut path, &mut order)?;
    }
    Ok(order)
}

fn visit<'c>(
    config: &'c Config,
    name: &'c str,
    path: &mut Vec<String>,
    order: &mut Vec<&'c str>,
) -> anyhow::Result<()> {
    if path.iter().any(|other| other == name) {
        bail!(
            "{FILE}: tasks depend on each other: {} -> {name}",
            path.join(" -> ")
        );
    }
    if order.contains(&name) {
        return Ok(());
    }
    let user = path.last().cloned().unwrap_or_default();
    ensure!(
        config.tasks.get(name).is_some_and(|task| task.once),
        "{FILE}: `{user}` depends on `{name}`, which is not a task with `once = true`"
    );
    path.push(name.to_owned());
    for next in direct(config, name, None) {
        visit(config, next, path, order)?;
    }
    path.pop();
    order.push(name);
    Ok(())
}

/// Where a task writes its results. They are replaced on a hit, so nothing else may be there.
pub fn outputs(workspace: &Workspace, task: &TaskConfig) -> anyhow::Result<Vec<PathBuf>> {
    let repository = workspace.repository();
    let mut paths = Vec::new();
    for output in &task.outputs {
        let path = normalize(&workspace.root().join(output));
        ensure!(
            path.starts_with(repository) && !workspace.root().starts_with(&path),
            "{FILE}: the output `{output}` must be inside of the repository, and not contain the \
             workspace"
        );
        ensure!(
            !path.is_symlink(),
            "{FILE}: the output `{output}` is a link"
        );
        let tracked = Command::new("git")
            .args(["ls-files", "--"])
            .arg(&path)
            .current_dir(workspace.root())
            .output();
        ensure!(
            tracked.is_ok_and(|tracked| tracked.stdout.is_empty()),
            "{FILE}: the output `{output}` contains files that are tracked by git"
        );
        paths.push(path);
    }
    Ok(paths)
}

/// Reads what a task has written.
pub fn collect(workspace: &Workspace, outputs: &[PathBuf]) -> anyhow::Result<Vec<Artifact>> {
    let mut artifacts = Vec::new();
    for output in outputs {
        ensure!(output.exists(), "it did not create {}", output.display());
        artifacts.extend(read(workspace, output)?);
    }
    Ok(artifacts)
}

/// Reads one output, which is a file or a folder.
pub fn read(workspace: &Workspace, output: &Path) -> anyhow::Result<Vec<Artifact>> {
    let files = if output.is_dir() {
        folder_files(workspace, output)?
    } else {
        BTreeSet::from([output.to_owned()])
    };
    let files = files.iter();
    files
        .map(|file| artifact(file, workspace.repository()))
        .collect()
}

/// Puts the outputs of an earlier run back, and removes what other runs left there.
pub fn restore(workspace: &Workspace, outputs: &[PathBuf], entry: &Entry) -> anyhow::Result<()> {
    let repository = workspace.repository();
    let expected: BTreeMap<_, _> = entry
        .files
        .iter()
        .map(|file| (repository.join(&file.path), file))
        .collect();
    for path in expected.keys() {
        // Entries can come from a remote.
        ensure!(
            outputs.iter().any(|output| path.starts_with(output)),
            "the cache entry contains {}, which is not an output",
            path.display()
        );
    }
    for output in outputs {
        clean(output, &|path| expected.contains_key(path))?;
    }
    entry.restore(repository)
}

/// Removes files that are not expected. Links are removed themselves, and never followed.
fn clean(path: &Path, is_expected: &impl Fn(&Path) -> bool) -> anyhow::Result<()> {
    if path.is_dir() && !path.is_symlink() {
        for entry in fs::read_dir(path)? {
            clean(&entry?.path(), is_expected)?;
        }
    } else if (path.exists() || path.is_symlink()) && !is_expected(path) {
        fs::remove_file(path).with_context(|| format!("failed to remove {}", path.display()))?;
    }
    Ok(())
}
