use std::{cell::RefCell, env, path::Path};

use anyhow::Context as _;

use crate::{config::Config, entry::Entry};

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

/// The environment takes precedence over the configuration.
fn setting(name: &str, configured: Option<&String>) -> Option<String> {
    let value = env::var(name).ok().filter(|value| !value.is_empty());
    value.or_else(|| configured.cloned())
}

/// The local cache, optionally backed by an S3 bucket.
pub struct Store {
    local: Local,
    remote: RefCell<Option<S3>>,
}

impl Store {
    pub fn new(config: &Config, root: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            local: Local::new(Local::path(config, root)?),
            remote: RefCell::new(S3::new(config)?),
        })
    }

    pub const fn local(&self) -> &Local {
        &self.local
    }

    /// Looks an entry up. Broken entries and storage problems count as misses.
    pub fn get(&self, key: &str) -> Option<Entry> {
        let local = self
            .local
            .get(key)
            .and_then(|bytes| bytes.map(|bytes| Entry::decode(&bytes, key)).transpose());
        match local {
            Ok(Some(entry)) => return Some(entry),
            Ok(None) => {}
            Err(error) => warn("ignoring local cache entry", &error),
        }
        let bytes = self.with_remote("read from", |remote| remote.get(key))??;
        match Entry::decode(&bytes, key) {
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
        self.with_remote("write to", |remote| remote.put(&entry.key, &bytes));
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

fn warn(what: &str, error: &anyhow::Error) {
    eprintln!("warning: {what}: {error:#}");
}
