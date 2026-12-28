use std::{
    cell::RefCell,
    env,
    fmt::Display,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Context as _;

use serde::{Deserialize, Serialize};

use crate::{config::Config, entry::Entry, key::Key};

pub use local::Local;
use s3::S3;

mod local;
mod s3;

pub const DEFAULT_MAX_SIZE_MB: u64 = 5000;

/// The size limit from the environment or the configuration.
pub fn max_size_mb(config: &Config) -> anyhow::Result<u64> {
    let configured = config.cache.max_size_mb.unwrap_or(DEFAULT_MAX_SIZE_MB);
    setting("CACHEW_MAX_SIZE_MB", None).map_or(Ok(configured), |value| {
        value.parse().context("invalid CACHEW_MAX_SIZE_MB")
    })
}

/// How long results can be used, which limits the effect of inputs that nobody declared.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct MaxAge {
    days: Option<u64>,
}

impl MaxAge {
    /// From the environment or the configuration. There is no limit by default.
    pub fn new(config: &Config) -> anyhow::Result<Self> {
        let days = match setting("CACHEW_MAX_AGE_DAYS", None) {
            Some(value) => Some(value.parse().context("invalid CACHEW_MAX_AGE_DAYS")?),
            None => config.cache.max_age_days,
        };
        Ok(Self { days })
    }

    /// Whether a result from this time, in seconds since 1970, is too old.
    pub fn is_over(self, created: u64) -> bool {
        self.days
            .is_some_and(|days| now().saturating_sub(created) >= days.saturating_mul(24 * 60 * 60))
    }

    pub const fn is_set(self) -> bool {
        self.days.is_some()
    }
}

/// Seconds since 1970.
pub fn now() -> u64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.map_or(0, |time| time.as_secs())
}

/// The environment takes precedence over the configuration.
fn setting(name: &str, configured: Option<&String>) -> Option<String> {
    let value = env::var(name).ok().filter(|value| !value.is_empty());
    value.or_else(|| configured.cloned())
}

/// The local cache, optionally backed by an S3 bucket.
pub struct Store {
    local: Local,
    remote: RefCell<Option<S3>>,
    max_age: MaxAge,
}

impl Store {
    pub fn new(config: &Config, root: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            local: Local::new(Local::path(config, root)?),
            remote: RefCell::new(S3::new(config)?),
            max_age: MaxAge::new(config)?,
        })
    }

    pub const fn local(&self) -> &Local {
        &self.local
    }

    pub const fn max_age(&self) -> MaxAge {
        self.max_age
    }

    /// Looks an entry up. Broken or old entries and storage problems count as misses.
    pub fn get(&self, key: &str) -> Option<Entry> {
        // What a build includes depends on nothing but the key, so that does not get too old.
        let is_old =
            |entry: &Entry| entry.included.is_empty() && self.max_age.is_over(entry.created);
        let local = self
            .local
            .get(key)
            .and_then(|bytes| bytes.map(|bytes| Entry::decode(&bytes, key)).transpose());
        match local {
            Ok(Some(entry)) if !is_old(&entry) => return Some(entry),
            Ok(_) => {}
            Err(error) => warn("ignoring local cache entry", &error),
        }
        let bytes = self.with_remote("read from", |remote| remote.get(&entry_name(key)))??;
        match Entry::decode(&bytes, key) {
            Ok(entry) if is_old(&entry) => None,
            Ok(entry) => {
                if let Err(error) = self.local.put(key, &bytes) {
                    warn("could not write to the local cache", &error);
                }
                Some(entry)
            }
            Err(error) => {
                warn("ignoring remote cache entry", &error);
                None
            }
        }
    }

    /// Saves an entry. A failure must not fail a task that succeeded, so it only warns.
    pub fn put(&self, entry: &Entry) {
        let bytes = match entry.encode() {
            Ok(bytes) => bytes,
            Err(error) => return warn("could not create a cache entry", &error),
        };
        if let Err(error) = self.local.put(&entry.key, &bytes) {
            warn("could not write to the local cache", &error);
        }
        self.with_remote("write to", |remote| {
            remote.put(&entry_name(&entry.key), &bytes)
        });
    }

    /// Remembers what a success looked like for other checkouts of the project.
    pub fn share_last(&self, project: &str, package: &str, task: &str, key: &Key) {
        let name = shared_name(project, package, task);
        let result = self
            .local
            .set_last(&name, key)
            .and_then(|()| Ok(serde_json::to_vec(key)?));
        match result {
            Ok(bytes) => {
                self.with_remote("write to", |remote| {
                    remote.put(&format!("last/{name}"), &bytes)
                });
            }
            Err(error) => warn("could not write to the local cache", &error),
        }
    }

    /// The last success in any checkout of the project. The remote comes first, because CI often
    /// restores an old local cache.
    pub fn shared_last(&self, project: &str, package: &str, task: &str) -> Option<Key> {
        let name = shared_name(project, package, task);
        self.with_remote("read from", |remote| remote.get(&format!("last/{name}")))
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .or_else(|| self.local.last(&name))
    }

    /// Uses the remote, and turns it off after the first problem so that being offline does not
    /// cost one timeout per task.
    fn with_remote<T>(&self, action: &str, f: impl Fn(&S3) -> anyhow::Result<T>) -> Option<T> {
        let result = self.remote.borrow().as_ref().map(f)?;
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                warn(
                    &format!("could not {action} S3, continuing without it"),
                    &error,
                );
                self.remote.take();
                None
            }
        }
    }
}

fn entry_name(key: &str) -> String {
    format!("{key}.tar.zst")
}

/// The file with the last successful key of a task. `place` is a folder or a project.
pub fn last_name(place: impl Display, package: &str, task: &str) -> String {
    let slot = format!("{place}\0{package}\0{task}");
    format!("{}.json", blake3::hash(slot.as_bytes()).to_hex())
}

/// Other platforms have other keys, which would only be confusing as an explanation.
fn shared_name(project: &str, package: &str, task: &str) -> String {
    let (os, arch) = (env::consts::OS, env::consts::ARCH);
    last_name(format_args!("{project}\0{os}\0{arch}"), package, task)
}

fn warn(what: &str, error: &anyhow::Error) {
    eprintln!("warning: {what}: {error:#}");
}
