//! Finds out whether build outputs contain the path of the folder they were built in, for example
//! through `env!("CARGO_MANIFEST_DIR")`. The compiler lists such variables in its dep-info files.

use std::{
    fs,
    path::{Path, PathBuf},
};

use cargo_metadata::{Artifact, Message, TargetKind};

use crate::workspace::Workspace;

/// Checks all crates that Cargo reported as JSON. If the compiler's records are missing, the
/// answer is yes, because that only costs a rebuild elsewhere.
pub fn embeds_folder(messages: &[u8], workspace: &Workspace) -> anyhow::Result<bool> {
    for message in Message::parse_stream(messages) {
        let Message::CompilerArtifact(artifact) = message? else {
            continue;
        };
        // These run during the build and are not part of its outputs.
        let is_tool = artifact
            .target
            .kind
            .iter()
            .any(|kind| matches!(kind, TargetKind::CustomBuild | TargetKind::ProcMacro));
        if is_tool {
            continue;
        }
        let package = workspace
            .metadata
            .packages
            .iter()
            .find(|package| package.id == artifact.package_id);
        let is_local = package.is_none_or(|package| package.source.is_none());
        let folders = [
            workspace.root(),
            workspace.target_dir(),
            workspace.build_dir(),
        ];
        let records = dep_info_files(&artifact, workspace);
        if records.is_empty() {
            return Ok(true);
        }
        for record in records {
            if has_path(&fs::read_to_string(record)?, &folders, is_local) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether dep-info lists a variable with a path in one of the folders. For local packages, any
/// absolute path counts. Those of other packages are in Cargo's home, which all checkouts share.
pub fn has_path(dep_info: &str, folders: &[&Path], is_local: bool) -> bool {
    let is_in_folder = |value: &str| {
        folders
            .iter()
            .any(|folder| value.contains(folder.to_string_lossy().as_ref()))
    };
    dep_info
        .lines()
        .filter_map(|line| line.strip_prefix("# env-dep:")?.split_once('='))
        // Nearly always used to include generated code, which does not embed the path itself.
        .filter(|(name, _)| *name != "OUT_DIR")
        .map(|(_, value)| value.replace("\\\\", "\\"))
        .any(|value| (is_local && Path::new(&value).is_absolute()) || is_in_folder(&value))
}

fn dep_info_files(artifact: &Artifact, workspace: &Workspace) -> Vec<PathBuf> {
    let Some(file) = artifact.filenames.iter().find(|file| file.is_file()) else {
        return Vec::new();
    };
    let file = file.as_std_path();
    let Some(dir) = file.parent() else {
        return Vec::new();
    };
    if dir.ends_with("deps") || dir.ends_with("out") {
        let record = dir.join(format!("{}.d", crate_stem(file)));
        return Vec::from_iter(record.is_file().then_some(record));
    }

    // Cargo copied this file out of its build directory under another name.
    let name = artifact.target.name.replace('-', "_");
    let mut candidates = Vec::new();
    for path in build_dirs(artifact, dir, workspace)
        .iter()
        .flat_map(|dir| files(dir))
    {
        let stem = crate_stem(&path);
        let is_crate = stem
            .strip_prefix(&name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'));
        if is_crate && path.extension().is_some_and(|extension| extension == "d") {
            candidates.push(path);
        }
    }
    // There can be records of other builds, such as the tests of the same crate.
    let exact: Vec<_> = candidates
        .iter()
        .filter(|record| is_record_of(record, file))
        .cloned()
        .collect();
    if exact.is_empty() { candidates } else { exact }
}

/// Where Cargo may have compiled an artifact that is now in `dir`.
fn build_dirs(artifact: &Artifact, dir: &Path, workspace: &Workspace) -> Vec<PathBuf> {
    let profile = if dir.ends_with("examples") {
        dir.parent().unwrap_or(dir)
    } else {
        dir
    };
    let Ok(profile) = profile.strip_prefix(workspace.target_dir()) else {
        return Vec::new();
    };
    let base = workspace.build_dir().join(profile);
    let mut dirs = vec![base.join("deps"), base.join("examples")];
    let package = workspace
        .metadata
        .packages
        .iter()
        .find(|package| package.id == artifact.package_id);
    if let Some(package) = package {
        let builds = files(&base.join("build").join(package.name.as_str()));
        dirs.extend(builds.into_iter().map(|build| build.join("out")));
    }
    dirs
}

/// Whether the compiler output next to a dep-info file is the same as `file`.
fn is_record_of(record: &Path, file: &Path) -> bool {
    let Some(dir) = record.parent() else {
        return false;
    };
    let size = |path: &Path| fs::metadata(path).map(|metadata| metadata.len()).ok();
    files(dir).iter().any(|output| {
        output.extension() == file.extension()
            && crate_stem(output) == crate_stem(record)
            && size(output) == size(file)
            && fs::read(output).ok() == fs::read(file).ok()
    })
}

fn files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect()
}

/// `foo-123` for `libfoo-123.rlib` and `foo-123.d`.
fn crate_stem(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let is_library = path.extension().is_some_and(|extension| {
        ["rlib", "rmeta", "a", "so", "dylib"].contains(&extension.to_string_lossy().as_ref())
    });
    let name = stem.strip_prefix("lib").filter(|_| is_library);
    name.unwrap_or(&stem).to_owned()
}
