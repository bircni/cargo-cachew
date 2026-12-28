//! Finds files that were compiled into a package but are not part of it, for example through
//! `include_str!("../../shared.json")`. The compiler lists them in its dep-info files.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Component, Path, PathBuf},
};

use anyhow::Context as _;
use cargo_metadata::{Package, PackageId};

use crate::{
    key::{Key, relative},
    workspace::Workspace,
};

/// How many folders deep to look for dep-info below the build directory.
const MAX_DEPTH: usize = 5;

/// The files that the compiler has read for each local package. This can include files from older
/// builds, which at worst cause a needless run.
pub struct Included<'a> {
    workspace: &'a Workspace,
    files: HashMap<&'a PackageId, BTreeSet<PathBuf>>,
}

impl<'a> Included<'a> {
    pub fn scan(workspace: &'a Workspace) -> Self {
        let local: Vec<_> = workspace
            .metadata
            .packages
            .iter()
            .filter(|package| package.source.is_none())
            .collect();
        let mut crates: HashMap<String, Vec<(&Package, PathBuf)>> = HashMap::new();
        for package in &local {
            for target in &package.targets {
                crates
                    .entry(target.name.replace('-', "_"))
                    .or_default()
                    .push((package, normalize(target.src_path.as_std_path())));
            }
        }
        let mut files: HashMap<_, BTreeSet<_>> = HashMap::new();
        for record in dep_info_files(workspace, &local) {
            // `name-hash.d` or `name.d`; crate names have no dashes.
            let stem = record.file_stem().unwrap_or_default().to_string_lossy();
            let name = stem.split('-').next().unwrap_or_default();
            let Some(candidates) = crates.get(name) else {
                continue;
            };
            let Ok(text) = fs::read_to_string(&record) else {
                continue;
            };
            let sources = sources(&text);
            for (package, main) in candidates {
                let base = compile_dir(workspace, package);
                let sources: BTreeSet<_> = sources
                    .iter()
                    .map(|source| normalize(&base.join(source)))
                    .collect();
                // Targets of different packages can have the same name.
                if sources.contains(main) {
                    files.entry(&package.id).or_default().extend(sources);
                }
            }
        }
        Self { workspace, files }
    }

    /// The files that went into a package or its dependencies, but are not in its key. Paths are
    /// relative to the workspace root.
    pub fn missing_from(&self, key: &Key, package: &Package) -> anyhow::Result<BTreeSet<String>> {
        let mut local = Vec::new();
        for dependency in self.workspace.closure(package)? {
            if dependency.source.is_none() {
                local.push((
                    dependency,
                    self.workspace.label(dependency),
                    folder(dependency)?,
                ));
            }
        }
        let is_known = |file: &Path| {
            local.iter().any(|(_, label, dir)| {
                file.starts_with(dir) && key.has(&format!("{label}:{}", relative(file, dir)))
            })
        };
        let is_output = |file: &Path| {
            [self.workspace.target_dir(), self.workspace.build_dir()]
                .iter()
                .any(|dir| file.strip_prefix(dir).is_ok_and(is_generated))
        };
        let files = local
            .iter()
            .filter_map(|(package, ..)| self.files.get(&package.id));
        Ok(files
            .flatten()
            .filter(|file| !is_output(file) && !is_known(file))
            .map(|file| relative_path(file, self.workspace.root()))
            .filter(|file| !key.includes(file))
            .collect())
    }
}

/// Whether a build script made this file in the target directory, so that its own inputs count
/// instead. The folder is `build/<package>-<hash>/out`, or `build/<package>/<hash>/out`.
fn is_generated(file: &Path) -> bool {
    let parts: Vec<_> = file.iter().collect();
    parts.iter().enumerate().any(|(at, part)| {
        let is_out = |distance| parts.get(at + distance).is_some_and(|part| *part == "out");
        *part == "build" && (is_out(2) || is_out(3))
    })
}

/// A path that leads from the folder `base` to a file, with `/` separators. It is the same in all
/// checkouts of a repository, also if the file is outside of the workspace.
pub fn relative_path(file: &Path, base: &Path) -> String {
    let (mut path, mut dir) = (file.components().peekable(), base.components().peekable());
    let is_first = path.peek() == dir.peek();
    while path.peek().is_some() && path.peek() == dir.peek() {
        path.next();
        dir.next();
    }
    if !is_first {
        // On another drive.
        return file.to_string_lossy().replace('\\', "/");
    }
    let up = dir.map(|_| "..".into());
    let down = path.map(|part| part.as_os_str().to_string_lossy());
    up.chain(down).collect::<Vec<_>>().join("/")
}

/// The paths in `include_str!("...")` and similar macros. Dep-info does not have those that only
/// rustdoc reads, and there is none before the first build. This also finds macros in comments and
/// strings, which at worst cause a needless run.
pub fn literal_includes(source: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for name in ["include_str!", "include_bytes!", "include!"] {
        for (at, _) in source.match_indices(name) {
            let rest = source
                .get(at + name.len()..)
                .unwrap_or_default()
                .trim_start();
            let Some(rest) = rest.strip_prefix(['(', '[', '{']) else {
                continue;
            };
            let rest = rest.trim_start();
            let raw = rest
                .strip_prefix('r')
                .map(|raw| raw.trim_start_matches('#'));
            let text = raw.unwrap_or(rest).strip_prefix('"');
            let Some((path, _)) = text.and_then(|text| text.split_once('"')) else {
                continue;
            };
            paths.push(if raw.is_some() {
                path.to_owned()
            } else {
                path.replace("\\\\", "\\")
            });
        }
    }
    paths
}

/// The source files in a dep-info file, which has a line `path:` for each of them.
pub fn sources(dep_info: &str) -> Vec<String> {
    dep_info
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.strip_suffix(':'))
        .map(|path| path.replace("\\ ", " "))
        .collect()
}

fn folder(package: &Package) -> anyhow::Result<&Path> {
    let dir = package.manifest_path.as_std_path().parent();
    dir.context("manifest has no parent directory")
}

/// Where Cargo starts the compiler, which relative paths refer to.
fn compile_dir<'a>(workspace: &'a Workspace, package: &'a Package) -> &'a Path {
    match folder(package) {
        Ok(dir) if !dir.starts_with(workspace.root()) => dir,
        _ => workspace.root(),
    }
}

/// Resolves `..` without touching the rest, except behind symlinks, where it means another folder.
pub fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if !result.is_symlink() && !result.ends_with("..") => {
                result.pop();
            }
            Component::ParentDir
            | Component::Normal(_)
            | Component::RootDir
            | Component::Prefix(_) => result.push(part),
        }
    }
    result
}

/// All dep-info files that can belong to local packages, for every profile and platform.
fn dep_info_files(workspace: &Workspace, local: &[&Package]) -> Vec<PathBuf> {
    let is_local = |dir: &Path| {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        local.iter().any(|package| {
            name.strip_prefix(package.name.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        })
    };
    let mut dirs = Vec::new();
    // Usually `<profile>`, or `<platform>/<profile>`. Tools such as Miri add another level.
    let mut level = vec![workspace.build_dir().to_owned()];
    for _ in 0..MAX_DEPTH {
        let mut next = Vec::new();
        for dir in level.iter().flat_map(|dir| list(dir)) {
            match dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .as_ref()
            {
                "deps" | "examples" => dirs.push(dir),
                "build" => {
                    for package in list(&dir).into_iter().filter(|dir| is_local(dir)) {
                        // Newer versions of Cargo use `build/<package>/<hash>/out` for everything.
                        dirs.extend(list(&package).into_iter().map(|build| build.join("out")));
                        dirs.push(package);
                    }
                }
                "incremental" | "doc" | ".fingerprint" => {}
                _ if dir.is_dir() => next.push(dir),
                _ => {}
            }
        }
        level = next;
    }
    dirs.iter()
        .flat_map(|dir| list(dir))
        .filter(|path| path.extension().is_some_and(|extension| extension == "d"))
        .collect()
}

fn list(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect()
}
