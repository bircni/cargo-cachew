//! Finds files of the workspace that tests use although they are not part of the key.
//!
//! On Linux, `strace` lists what a test and the programs that it starts ask for. On macOS, that
//! would need root. There, the access times of all files are set back before a test binary starts,
//! which shows what was read, but not which files a test looked for in vain.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, ensure};
use cargo_metadata::Package;
use serde::{Deserialize, Serialize};

use crate::{
    config::{FILE, LOCAL_FILE},
    key::{Key, declared_inputs},
    task::Task,
    workspace::Workspace,
};

/// More files than this in one folder are shown as a pattern.
const MAX_FILES: usize = 10;

/// What the test hooks need to watch tests.
#[derive(Serialize, Deserialize)]
pub struct Sandbox {
    root: PathBuf,
    /// Folders with build outputs.
    outputs: Vec<PathBuf>,
    /// The files whose access times are checked.
    files: Vec<PathBuf>,
}

/// The files of the workspace that a test used.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub used: BTreeSet<PathBuf>,
    /// These did not exist, so the test may do something else when they do.
    pub missing: BTreeSet<PathBuf>,
}

impl Sandbox {
    pub fn new(workspace: &Workspace, task: &Task) -> anyhow::Result<Self> {
        ensure!(
            task.group.is_some() && !task.no_run,
            "--sandbox only works with the tasks `test` and `nextest`"
        );
        let mut sandbox = Self {
            root: workspace.root().to_owned(),
            outputs: vec![
                workspace.target_dir().to_owned(),
                workspace.build_dir().to_owned(),
            ],
            files: Vec::new(),
        };
        sandbox.prepare(task)?;
        Ok(sandbox)
    }

    /// Whether a file can be reported at all.
    #[cfg_attr(windows, expect(dead_code, reason = "there is no sandbox"))]
    fn is_relevant(&self, file: &Path) -> bool {
        let Ok(relative) = file.strip_prefix(&self.root) else {
            return false;
        };
        let name = file.file_name().unwrap_or_default();
        // Of git's own files, only these say something about the state of the repository.
        let in_git = relative.starts_with(".git")
            && !["HEAD", "packed-refs", "refs"]
                .iter()
                .any(|name| relative.starts_with(Path::new(".git").join(name)));
        !in_git
            && ![FILE, LOCAL_FILE, ".DS_Store"]
                .iter()
                .any(|other| name == *other)
            && !self.outputs.iter().any(|dir| file.starts_with(dir))
    }
}

#[cfg(target_os = "linux")]
impl Sandbox {
    #[expect(
        clippy::unused_self,
        clippy::needless_pass_by_ref_mut,
        reason = "as on macOS"
    )]
    fn prepare(&mut self, _: &Task) -> anyhow::Result<()> {
        let version = Command::new("strace").arg("-V").output();
        ensure!(
            version.is_ok_and(|output| output.status.success()),
            "--sandbox needs strace; install it, for example with `apt install strace`"
        );
        Ok(())
    }

    /// Runs a test with `run`, and returns what it used.
    #[expect(clippy::needless_pass_by_value, reason = "as on macOS")]
    pub fn watch<T>(
        &self,
        command: Command,
        run: impl FnOnce(Command) -> anyhow::Result<T>,
    ) -> anyhow::Result<(T, Access)> {
        let dir = tempfile::tempdir()?;
        let mut traced = Command::new("strace");
        // One file for each thread, so that calls do not interrupt each other.
        traced
            .args(["-f", "-ff", "-y", "-qq", "--seccomp-bpf"])
            .args(["-e", "trace=%file", "-e", "signal=none", "-o"])
            .arg(dir.path().join("trace"))
            .arg("--")
            .arg(command.get_program())
            .args(command.get_args());
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => traced.env(name, value),
                None => traced.env_remove(name),
            };
        }
        let result = run(traced)?;
        let cwd = std::env::current_dir()?;
        let mut trace = Trace::default();
        for file in std::fs::read_dir(dir.path())? {
            let text = std::fs::read(file?.path())?;
            trace.read(&String::from_utf8_lossy(&text), &cwd);
        }
        let mut access = trace.finish();
        access
            .used
            .retain(|file| self.is_relevant(file) && file.is_file());
        access
            .missing
            .retain(|file| self.is_relevant(file) && !file.exists());
        Ok((result, access))
    }
}

#[cfg(target_os = "macos")]
impl Sandbox {
    fn prepare(&mut self, task: &Task) -> anyhow::Result<()> {
        ensure!(
            task.group == Some(crate::task::Group::CargoTest),
            "on macOS, --sandbox only works with the task `test`, because nextest runs several \
             tests at the same time"
        );
        let mut dirs = vec![self.root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let (path, kind) = (entry.path(), entry.file_type()?);
                if kind.is_dir() && !self.outputs.contains(&path) {
                    dirs.push(path);
                } else if kind.is_file() && self.is_relevant(&path) {
                    self.files.push(path);
                }
            }
        }
        Ok(())
    }

    /// Runs a test with `run`, and returns what it used.
    pub fn watch<T>(
        &self,
        command: Command,
        run: impl FnOnce(Command) -> anyhow::Result<T>,
    ) -> anyhow::Result<(T, Access)> {
        use std::{
            fs::{self, File, FileTimes},
            time::{Duration, SystemTime},
        };

        // macOS only updates access times that are older than the last change.
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        let times = FileTimes::new().set_accessed(old);
        let accessed = |file: &Path| fs::metadata(file).and_then(|file| file.accessed()).ok();
        // This has to be done for all files before the test starts.
        let mut watched = Vec::new();
        for path in &self.files {
            let is_set = File::open(path).is_ok_and(|file| file.set_times(times).is_ok());
            if is_set && accessed(path) == Some(old) {
                watched.push(path);
            }
        }
        let result = run(command)?;
        let used = watched
            .into_iter()
            .filter(|file| accessed(file).is_some_and(|time| time != old))
            .cloned()
            .collect();
        let missing = BTreeSet::new();
        Ok((result, Access { used, missing }))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Sandbox {
    #[expect(
        clippy::unused_self,
        clippy::needless_pass_by_ref_mut,
        reason = "as on macOS"
    )]
    fn prepare(&mut self, _: &Task) -> anyhow::Result<()> {
        anyhow::bail!("--sandbox only works on Linux and macOS")
    }

    #[expect(clippy::unused_self, reason = "as on macOS")]
    pub fn watch<T>(
        &self,
        command: Command,
        run: impl FnOnce(Command) -> anyhow::Result<T>,
    ) -> anyhow::Result<(T, Access)> {
        Ok((run(command)?, Access::default()))
    }
}

/// Reads the output of `strace -y`.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub struct Trace {
    access: Access,
    /// Files and folders that the test made itself.
    written: BTreeSet<PathBuf>,
}

#[cfg(any(target_os = "linux", test))]
impl Trace {
    /// Adds the calls of one thread, which starts in the folder `cwd`.
    pub fn read(&mut self, trace: &str, cwd: &Path) {
        let mut cwd = cwd.to_owned();
        for line in trace.lines() {
            let Some((name, rest)) = line.split_once('(') else {
                continue;
            };
            let Some((args, result)) = rest.rsplit_once(" = ") else {
                continue;
            };
            let paths = paths(args, &mut cwd);
            let Some(first) = paths.first() else { continue };
            let failed = result.starts_with('-');
            match name {
                "chdir" if !failed => cwd.clone_from(first),
                "open" | "openat" | "openat2" | "creat" if args.contains("O_CREAT") => {
                    self.written.insert(first.clone());
                }
                "creat" | "mkdir" | "mkdirat" | "mknod" | "mknodat" | "rename" | "renameat"
                | "renameat2" | "link" | "linkat" | "symlink" | "symlinkat"
                    if !failed =>
                {
                    self.written.extend(paths.last().cloned());
                }
                "open" | "openat" | "openat2" | "stat" | "stat64" | "lstat" | "lstat64"
                | "newfstatat" | "fstatat64" | "statx" | "access" | "faccessat" | "faccessat2"
                | "execve" | "execveat" => {
                    if !failed {
                        self.access.used.insert(first.clone());
                    } else if result.contains(" ENOENT ") {
                        self.access.missing.insert(first.clone());
                    }
                }
                _ => {}
            }
        }
    }

    pub fn finish(self) -> Access {
        let Self {
            mut access,
            written,
        } = self;
        let is_foreign = |file: &PathBuf| !file.ancestors().any(|dir| written.contains(dir));
        access.used.retain(is_foreign);
        access.missing.retain(is_foreign);
        access
    }
}

/// The paths among the arguments of a call. Each one is relative to the folder before it, as in
/// `AT_FDCWD</folder>, "file"`, or else to the current one.
#[cfg(any(target_os = "linux", test))]
fn paths(args: &str, cwd: &mut PathBuf) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut base = None;
    let mut rest = args;
    while let Some(at) = rest.find(['"', '<']) {
        let (before, quoted) = rest.split_at(at);
        let is_folder = quoted.starts_with('<');
        let (text, after) = unquote(
            quoted.get(1..).unwrap_or_default(),
            if is_folder { '>' } else { '"' },
        );
        if is_folder {
            let folder = PathBuf::from(text);
            if before.ends_with("AT_FDCWD") {
                cwd.clone_from(&folder);
            }
            base = Some(folder);
        } else if !text.is_empty() {
            let base = base.take();
            paths.push(crate::included::normalize(
                &base.as_ref().unwrap_or(cwd).join(text),
            ));
        }
        // What follows are the arguments of a program or the details of a file.
        if after.starts_with(", [") || after.contains(", {") && !is_folder {
            break;
        }
        rest = after;
    }
    paths
}

/// Decodes a string up to its end, and returns the rest after that.
#[cfg(any(target_os = "linux", test))]
fn unquote(text: &str, end: char) -> (String, &str) {
    let mut bytes = Vec::new();
    let mut chars = text.char_indices().peekable();
    let mut rest = "";
    while let Some((at, char)) = chars.next() {
        if char == end {
            rest = text.get(at + 1..).unwrap_or_default();
            break;
        }
        if char != '\\' {
            bytes.extend_from_slice(char.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        let Some((_, escaped)) = chars.next() else {
            break;
        };
        if let Some(mut code) = escaped.to_digit(8) {
            for _ in 0..2 {
                let Some(digit) = chars.peek().and_then(|(_, next)| next.to_digit(8)) else {
                    break;
                };
                code = code * 8 + digit;
                chars.next();
            }
            bytes.extend(u8::try_from(code));
        } else {
            bytes.push(match escaped {
                'n' => b'\n',
                't' => b'\t',
                'r' => b'\r',
                'v' => 11,
                'f' => 12,
                other => u8::try_from(other).unwrap_or(b'?'),
            });
        }
    }
    (String::from_utf8_lossy(&bytes).into_owned(), rest)
}

/// Removes what is in the key already.
pub fn undeclared(
    mut access: Access,
    key: &Key,
    package: &Package,
    task: &str,
    workspace: &Workspace,
) -> anyhow::Result<Access> {
    let mut folders = BTreeMap::new();
    for dependency in workspace.closure(package)? {
        if dependency.source.is_none() {
            let dir = dependency.manifest_path.as_std_path().parent();
            let dir = dir.context("manifest has no parent directory")?;
            folders.insert(workspace.label(dependency), dir);
        }
    }
    let known = key.files(workspace.root(), &folders);
    access.used.retain(|file| !known.contains(file));
    let declared = declared_inputs(workspace, package, task)?;
    let options = glob::MatchOptions {
        require_literal_separator: true,
        ..glob::MatchOptions::default()
    };
    // A new file in one of the packages changes the key anyway.
    access.missing.retain(|file| {
        !folders.values().any(|dir| file.starts_with(dir))
            && !declared
                .iter()
                .any(|pattern| pattern.matches_path_with(file, options))
    });
    Ok(access)
}

/// The configuration that would add these files to the key.
pub fn suggestion(access: &Access, task: &str, package: &Package) -> String {
    let dir = package.manifest_path.as_std_path().parent();
    let dir = dir.unwrap_or_else(|| Path::new(""));
    let mut lines = Vec::new();
    for (files, note) in [(&access.used, ""), (&access.missing, " # does not exist")] {
        let mut folders: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for file in files {
            folders.entry(file.parent()).or_default().push(file);
        }
        for (folder, files) in folders {
            if let Some(folder) = folder.filter(|_| files.len() > MAX_FILES) {
                let folder = pattern(folder, dir);
                let all = quote(&format!("{folder}/*"));
                lines.push(format!("{all}, # {} files", files.len()));
            } else {
                lines.extend(
                    files
                        .iter()
                        .map(|file| format!("{},{note}", quote(&pattern(file, dir)))),
                );
            }
        }
    }
    let lines = lines.join("\n    ");
    let name = &package.name;
    format!("[packages.{name}.tasks.{task}]\ninputs = [\n    {lines}\n]\n")
}

fn quote(text: &str) -> String {
    toml::Value::from(text).to_string()
}

/// A glob for a file or folder, relative to `base`.
fn pattern(path: &Path, base: &Path) -> String {
    let (mut path, mut base) = (path.components().peekable(), base.components().peekable());
    while path.peek().is_some() && path.peek() == base.peek() {
        path.next();
        base.next();
    }
    let up = base.map(|_| "..".to_owned());
    let down = path.filter(|part| matches!(part, Component::Normal(_)));
    let down = down.map(|part| glob::Pattern::escape(&part.as_os_str().to_string_lossy()));
    up.chain(down).collect::<Vec<_>>().join("/")
}
