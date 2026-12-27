use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::Context as _;

use super::setting;
use crate::{config::Config, key::Key};

const ENTRIES: &str = "entries";
const LAST: &str = "last";
const CASES: &str = "cases";

/// They are empty files, so their number matters and not their size.
const MAX_CASES: usize = 100_000;

/// `entries/` holds results by key; `last/` holds the last successful key of each task, which is
/// only used to explain misses. `cases/` has an empty file for each test that passed.
pub struct Local {
    root: PathBuf,
}

impl Local {
    pub const fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Where the cache is, from the environment, the configuration or the user's cache directory.
    pub fn path(config: &Config, workspace: &Path) -> anyhow::Result<PathBuf> {
        match setting("CACHEW_CACHE_DIR", config.cache.dir.as_ref()) {
            Some(dir) => Ok(workspace.join(dir)),
            None => Ok(dirs::cache_dir()
                .context("no cache directory found; set CACHEW_CACHE_DIR")?
                .join("cargo-cachew")),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn entry_path(&self, key: &str) -> PathBuf {
        self.root.join(ENTRIES).join(format!("{key}.tar.zst"))
    }

    pub fn get(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let path = self.entry_path(key);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        // Mark it as recently used for `gc`; a read-only cache still works without that.
        let _ = fs::File::options()
            .append(true)
            .open(&path)
            .and_then(|file| file.set_modified(SystemTime::now()));
        Ok(Some(bytes))
    }

    pub fn put(&self, key: &str, bytes: &[u8]) -> anyhow::Result<()> {
        write_atomic(&self.entry_path(key), bytes)
    }

    pub fn remove(&self, key: &str) -> io::Result<()> {
        ignore_missing(fs::remove_file(self.entry_path(key)))
    }

    fn last_path(&self, workspace: &Path, package: &str, task: &str) -> PathBuf {
        let slot = format!("{}\0{package}\0{task}", workspace.display());
        let name = blake3::hash(slot.as_bytes()).to_hex();
        self.root.join(LAST).join(format!("{name}.json"))
    }

    pub fn last(&self, workspace: &Path, package: &str, task: &str) -> Option<Key> {
        let bytes = fs::read(self.last_path(workspace, package, task)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn set_last(
        &self,
        workspace: &Path,
        package: &str,
        task: &str,
        key: &Key,
    ) -> anyhow::Result<()> {
        write_atomic(
            &self.last_path(workspace, package, task),
            &serde_json::to_vec(key)?,
        )
    }

    /// Whether a single test has passed with this key.
    pub fn has_case(&self, key: &str) -> bool {
        let path = self.root.join(CASES).join(key);
        // Also marks it as recently used.
        fs::File::options()
            .append(true)
            .open(&path)
            .and_then(|file| file.set_modified(SystemTime::now()))
            .is_ok()
    }

    pub fn put_case(&self, key: &str) -> io::Result<()> {
        let dir = self.root.join(CASES);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(key), "")
    }

    pub fn remove_case(&self, key: &str) -> io::Result<()> {
        ignore_missing(fs::remove_file(self.root.join(CASES).join(key)))
    }

    /// Deletes the least recently used entries until the rest fits; returns how many.
    pub fn gc(&self, max_size_mb: u64) -> anyhow::Result<usize> {
        for (_, _, path) in files_by_age(&self.root.join(CASES))?
            .into_iter()
            .skip(MAX_CASES)
        {
            ignore_missing(fs::remove_file(path))?;
        }
        let entries = files_by_age(&self.root.join(ENTRIES))?;
        let limit = max_size_mb.saturating_mul(1_000_000);
        let mut size = 0_u64;
        let mut removed = 0;
        for (_, length, path) in entries {
            size = size.saturating_add(length);
            if size > limit {
                ignore_missing(fs::remove_file(path))?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn clean(&self) -> io::Result<()> {
        // Only delete what this tool created: CACHEW_CACHE_DIR may point to a shared directory.
        for dir in [ENTRIES, LAST, CASES] {
            ignore_missing(fs::remove_dir_all(self.root.join(dir)))?;
        }
        Ok(())
    }
}

/// The files in a directory with their time and size, starting with the most recently used.
fn files_by_age(dir: &Path) -> anyhow::Result<Vec<(SystemTime, u64, PathBuf)>> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut files = Vec::new();
    for entry in listing {
        let entry = entry?;
        // Another process may delete files at the same time.
        if let Ok(metadata) = entry.metadata() {
            files.push((metadata.modified()?, metadata.len(), entry.path()));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files)
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Readers see either the whole file or none of it, even with several processes.
fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path.parent().context("path has no parent directory")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    io::Write::write_all(&mut temp, bytes)?;
    temp.persist(path)?;
    Ok(())
}
