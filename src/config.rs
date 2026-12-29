use std::{collections::BTreeMap, fs, io, path::Path, process::Command};

use anyhow::{Context as _, anyhow, bail, ensure};
use serde::{Deserialize, de::DeserializeOwned};

/// Shared settings in the workspace root, meant to be committed.
pub const FILE: &str = ".cachew.toml";
/// Settings of one machine next to it, which git should ignore.
pub const LOCAL_FILE: &str = ".cachew.local.toml";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    /// From the local file if it has any, or else from the shared one.
    #[serde(skip)]
    pub s3_keys: Option<S3Keys>,
    /// Extra input globs for every package, relative to the workspace root.
    pub inputs: Vec<String>,
    /// Extra environment variables for every package; a trailing `*` matches a prefix.
    pub env: Vec<String>,
    pub cache: CacheConfig,
    pub s3: S3Config,
    pub tasks: BTreeMap<String, TaskConfig>,
    /// Settings by package name.
    pub packages: BTreeMap<String, PackageConfig>,
}

/// The local file cannot change what a task does, because that would be hard to notice.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct LocalConfig {
    cache: CacheConfig,
    s3: S3Config,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct CacheConfig {
    /// Relative to the workspace root.
    pub dir: Option<String>,
    pub max_size_mb: Option<u64>,
    /// Older results are not used.
    pub max_age_days: Option<u64>,
}

/// Not `Debug`, so that keys cannot end up in a message.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct S3Config {
    pub bucket: Option<String>,
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub prefix: Option<String>,
    pub write: Option<bool>,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    session_token: Option<String>,
}

pub struct S3Keys {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct TaskConfig {
    /// Run once per package, or with `once`. Not needed to add arguments to a built-in task.
    pub command: Option<Vec<String>>,
    /// Arguments that are always added.
    pub args: Vec<String>,
    /// Tasks with `once` that have to run before.
    pub depends_on: Vec<String>,
    /// Run for the whole workspace instead of for each package. What follows needs this.
    pub once: bool,
    /// Where to run the command, relative to the workspace root like all paths here.
    pub dir: Option<String>,
    /// Globs, or folders with all files that git does not ignore. The default is `dir`.
    pub inputs: Vec<String>,
    pub env: Vec<String>,
    /// Files and folders that the command creates. They are cached.
    pub outputs: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct PackageConfig {
    /// Extra input globs, relative to the package. Dependents inherit them.
    pub inputs: Vec<String>,
    /// Extra environment variables. Dependents inherit them.
    pub env: Vec<String>,
    /// Tasks that must always run for this package.
    pub no_cache: NoCache,
    /// With nextest, also remember single tests, by the compiled code that they can reach.
    pub test_cases: bool,
    /// Extra inputs by task name.
    pub tasks: BTreeMap<String, TaskInputs>,
}

/// Inputs that only count when a task runs for the package itself, and not for dependents.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct TaskInputs {
    /// Globs relative to the package.
    pub inputs: Vec<String>,
    pub env: Vec<String>,
    /// Tasks with `once` that have to run before.
    pub depends_on: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum NoCache {
    All(bool),
    Tasks(Vec<String>),
}

impl Default for NoCache {
    fn default() -> Self {
        Self::All(false)
    }
}

impl NoCache {
    pub fn applies_to(&self, task: &str) -> bool {
        match self {
            Self::All(all) => *all,
            Self::Tasks(tasks) => tasks.iter().any(|name| name == task),
        }
    }
}

impl S3Config {
    /// Keys only make sense together, so a part of them is an error.
    fn keys(&self, file: &str) -> anyhow::Result<Option<S3Keys>> {
        match (&self.access_key_id, &self.secret_access_key) {
            (Some(id), Some(secret)) => Ok(Some(S3Keys {
                access_key_id: id.clone(),
                secret_access_key: secret.clone(),
                session_token: self.session_token.clone(),
            })),
            (None, None) => Ok(None),
            _ => bail!("{file} needs both s3.access-key-id and s3.secret-access-key"),
        }
    }
}

impl Config {
    /// Reads the shared and the local file from the workspace root. Both are optional.
    pub fn load(root: &Path) -> anyhow::Result<Self> {
        let mut config: Self = read(&root.join(FILE))?;
        let shared_keys = config.s3.keys(FILE)?;
        if shared_keys.is_some() {
            eprintln!("warning: {FILE} contains S3 keys; move them to {LOCAL_FILE}");
        }
        let local: LocalConfig = read(&root.join(LOCAL_FILE))?;
        let local_keys = local.s3.keys(LOCAL_FILE)?;
        if local_keys.is_some() {
            ensure!(
                !git(root, &["ls-files", "--error-unmatch", LOCAL_FILE]),
                "{LOCAL_FILE} contains S3 keys but is tracked by git; remove it with \
                 `git rm --cached {LOCAL_FILE}` and replace the keys if they were pushed"
            );
            if git(root, &["rev-parse"]) && !git(root, &["check-ignore", "-q", LOCAL_FILE]) {
                eprintln!("warning: {LOCAL_FILE} contains S3 keys; add it to .gitignore");
            }
        }
        config.cache.dir = local.cache.dir.or(config.cache.dir);
        config.cache.max_size_mb = local.cache.max_size_mb.or(config.cache.max_size_mb);
        config.cache.max_age_days = local.cache.max_age_days.or(config.cache.max_age_days);
        config.s3 = S3Config {
            bucket: local.s3.bucket.or(config.s3.bucket),
            endpoint: local.s3.endpoint.or(config.s3.endpoint),
            region: local.s3.region.or(config.s3.region),
            prefix: local.s3.prefix.or(config.s3.prefix),
            write: local.s3.write.or(config.s3.write),
            ..S3Config::default()
        };
        config.s3_keys = local_keys.or(shared_keys);
        Ok(config)
    }
}

fn read<T: Default + DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", path.display()));
        }
    };
    toml::from_str(&text).map_err(|error: toml::de::Error| {
        // The full message quotes the line, which may contain a key.
        let start = error.span().map_or(0, |span| span.start);
        let line = text
            .bytes()
            .take(start)
            .filter(|&byte| byte == b'\n')
            .count()
            + 1;
        anyhow!("{} line {line}: {}", path.display(), error.message())
    })
}

/// Whether a git command succeeds. Without git or a repository it does not.
fn git(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .is_ok_and(|output| output.status.success())
}
