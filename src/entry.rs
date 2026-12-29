use std::{
    collections::BTreeSet,
    fs,
    io::{Cursor, Read as _},
    path::{Component, Path},
    time::Duration,
};

use anyhow::{Context as _, ensure};
use cargo_metadata::{Message, TargetKind};
use serde::{Deserialize, Serialize};

use crate::{
    exec::{Log, Stream},
    store::now,
};

/// A successful task run, stored as a zstd-compressed tar archive.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub duration_ms: u64,
    /// When the task ran, in seconds since 1970.
    pub created: u64,
    pub log: Log,
    pub files: Vec<Artifact>,
    /// If there are any, this is not a result. It only says that these files, which are not known
    /// before a build, belong to the key of the result as well.
    pub included: BTreeSet<String>,
    /// The test suites for the `JUnit` report of nextest, if it writes one.
    pub junit: Option<String>,
}

/// A build output, relative to the target directory.
#[derive(Debug, PartialEq, Eq)]
pub struct Artifact {
    pub path: String,
    pub executable: bool,
    pub data: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Header {
    key: String,
    duration_ms: u64,
    created: u64,
    log: Vec<(Stream, usize)>,
    files: Vec<(String, bool)>,
    included: BTreeSet<String>,
    junit: Option<String>,
}

impl Entry {
    pub fn new(key: String, duration: Duration, log: Log, files: Vec<Artifact>) -> Self {
        Self {
            key,
            duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
            created: now(),
            log,
            files,
            included: BTreeSet::new(),
            junit: None,
        }
    }

    /// Leads from the key without included files to the one with them.
    pub fn pointer(key: String, included: BTreeSet<String>) -> Self {
        Self {
            included,
            ..Self::new(key, Duration::ZERO, Log::default(), Vec::new())
        }
    }

    /// The archive holds the header first, then the log, then the files in header order.
    pub fn encode(&self) -> anyhow::Result<Vec<u8>> {
        let header = Header {
            key: self.key.clone(),
            duration_ms: self.duration_ms,
            created: self.created,
            log: self
                .log
                .0
                .iter()
                .map(|(stream, bytes)| (*stream, bytes.len()))
                .collect(),
            files: self
                .files
                .iter()
                .map(|file| (file.path.clone(), file.executable))
                .collect(),
            included: self.included.clone(),
            junit: self.junit.clone(),
        };
        let log: Vec<u8> = self
            .log
            .0
            .iter()
            .flat_map(|(_, bytes)| bytes)
            .copied()
            .collect();
        let mut tar = tar::Builder::new(zstd::Encoder::new(Vec::new(), 3)?);
        append(&mut tar, "entry.json", &serde_json::to_vec(&header)?)?;
        append(&mut tar, "log", &log)?;
        for (index, file) in self.files.iter().enumerate() {
            append(&mut tar, &format!("files/{index}"), &file.data)?;
        }
        Ok(tar.into_inner()?.finish()?)
    }

    pub fn decode(bytes: &[u8], key: &str) -> anyhow::Result<Self> {
        let mut tar = tar::Archive::new(zstd::Decoder::new(Cursor::new(bytes))?);
        let mut parts = tar.entries()?.map(|part| {
            let mut data = Vec::new();
            part?.read_to_end(&mut data)?;
            anyhow::Ok(data)
        });
        let mut next = || parts.next().context("cache entry is truncated")?;
        let header: Header = serde_json::from_slice(&next()?)?;
        ensure!(header.key == key, "cache entry belongs to another key");

        let data = next()?;
        let mut rest = data.as_slice();
        let mut log = Vec::with_capacity(header.log.len());
        for (stream, length) in header.log {
            let (chunk, tail) = rest
                .split_at_checked(length)
                .context("cached log is truncated")?;
            log.push((stream, chunk.to_vec()));
            rest = tail;
        }
        let mut files = Vec::with_capacity(header.files.len());
        for (path, executable) in header.files {
            // Entries can come from a remote, so never let them write elsewhere.
            ensure!(
                is_contained(&path),
                "cache entry has an unsafe path: {path}"
            );
            files.push(Artifact {
                path,
                executable,
                data: next()?,
            });
        }
        Ok(Self {
            key: header.key,
            duration_ms: header.duration_ms,
            created: header.created,
            log: Log(log),
            files,
            included: header.included,
            junit: header.junit,
        })
    }

    /// Writes outputs that are missing or different.
    pub fn restore(&self, base: &Path) -> anyhow::Result<()> {
        for file in &self.files {
            let path = base.join(&file.path);
            if fs::read(&path).is_ok_and(|current| current == file.data) {
                continue;
            }
            let parent = path.parent().context("artifact has no parent directory")?;
            fs::create_dir_all(parent)?;
            // Cargo hard-links outputs, so replace the file instead of writing through the link.
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            std::io::Write::write_all(&mut temp, &file.data)?;
            set_mode(temp.path(), file.executable)?;
            temp.persist(&path)
                .with_context(|| format!("failed to restore {}", path.display()))?;
        }
        Ok(())
    }
}

fn append<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    name: &str,
    data: &[u8],
) -> anyhow::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    tar.append_data(&mut header, name, data)?;
    Ok(())
}

fn is_contained(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// Reads a file, which is named relative to `base`.
pub fn artifact(file: &Path, base: &Path) -> anyhow::Result<Artifact> {
    let relative = file
        .strip_prefix(base)
        .with_context(|| format!("{} is outside of {}", file.display(), base.display()))?;
    Ok(Artifact {
        path: relative.to_string_lossy().replace('\\', "/"),
        executable: is_executable(file)?,
        data: fs::read(file)?,
    })
}

/// Reads the final outputs (binaries, examples, C libraries) that Cargo reported as JSON.
/// Rust libraries are left out: they are only useful together with Cargo's own bookkeeping.
pub fn collect_artifacts(messages: &[u8], target_dir: &Path) -> anyhow::Result<Vec<Artifact>> {
    let mut artifacts = Vec::new();
    for message in Message::parse_stream(messages) {
        let Message::CompilerArtifact(built) = message? else {
            continue;
        };
        let is_final = built.target.kind.iter().any(|kind| {
            matches!(
                kind,
                TargetKind::Bin | TargetKind::Example | TargetKind::CDyLib | TargetKind::StaticLib
            )
        });
        if !is_final {
            continue;
        }
        for file in built.filenames.iter().filter(|file| file.is_file()) {
            artifacts.push(artifact(file.as_std_path(), target_dir)?);
        }
    }
    Ok(artifacts)
}

#[cfg(unix)]
fn is_executable(path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::PermissionsExt as _;
    Ok(fs::metadata(path)?.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "same signature as on Unix")]
const fn is_executable(_: &Path) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(unix)]
fn set_mode(path: &Path, executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "same signature as on Unix")]
const fn set_mode(_: &Path, _: bool) -> std::io::Result<()> {
    Ok(())
}
