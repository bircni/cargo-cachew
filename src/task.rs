use anyhow::{Context as _, bail};
use cargo_metadata::Package;
use serde::{Deserialize, Serialize};

use crate::config::{Config, FILE};

/// A test command that can cover several packages in one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Group {
    CargoTest,
    Nextest,
}

#[derive(Debug)]
pub struct Task {
    pub name: String,
    pub command: Vec<String>,
    /// The configured arguments and those from the command line.
    pub extra: Vec<String>,
    /// Whether the command reports Cargo artifacts as JSON, which are then cached.
    pub collect_artifacts: bool,
    pub group: Option<Group>,
    /// Whether test binaries are only built. A cached result would be of no use without them.
    pub no_run: bool,
    /// Whether it runs for the whole workspace instead of for each package.
    pub once: bool,
}

/// Flags that would change what is run in ways the cache key does not see.
const REJECTED: &[&str] = &[
    "-p",
    "--package",
    "--workspace",
    "--all",
    "--exclude",
    "--manifest-path",
    "--target-dir",
    "--artifact-dir",
    "--message-format",
    "--config",
    "--fix",
    "-C",
];

/// The tasks that need no configuration.
const BUILT_IN: &[&str] = &["test", "nextest", "clippy", "check", "build"];

/// Whether there is a task with this name.
pub fn exists(name: &str, config: &Config) -> bool {
    let custom = config.tasks.get(name);
    BUILT_IN.contains(&name) || custom.is_some_and(|task| task.command.is_some())
}

impl Task {
    pub fn resolve(name: &str, config: &Config, args: &[String]) -> anyhow::Result<Self> {
        let settings = config.tasks.get(name);
        let extra = combine(settings.map_or(&[], |task| &task.args), args);
        // Everything after a second `--` belongs to the test binary, not to Cargo.
        for arg in extra.iter().take_while(|arg| *arg != "--") {
            let flag = arg.split_once('=').map_or(arg.as_str(), |(flag, _)| flag);
            let short = |prefix| flag.starts_with(prefix) && !flag.starts_with("--");
            if REJECTED.contains(&flag) || short("-p") || short("-C") {
                bail!("`{arg}` cannot be passed through to a cached task");
            }
        }
        let custom = settings.and_then(|task| task.command.as_ref());
        let mut command = match (custom, name) {
            (Some(command), _) => command.clone(),
            (None, "test" | "clippy" | "check") => words(&["cargo", name, "-p", "{spec}"]),
            (None, "build") => words(&[
                "cargo",
                "build",
                "-p",
                "{spec}",
                "--message-format=json-render-diagnostics",
            ]),
            // Without --no-tests=pass, packages without tests would fail.
            (None, "nextest") => {
                words(&["cargo", "nextest", "run", "-p", "{spec}", "--no-tests=pass"])
            }
            _ => bail!("unknown task `{name}`; define its command in {FILE}"),
        };
        command.extend_from_slice(&extra);
        command
            .first()
            .with_context(|| format!("task `{name}` has an empty command"))?;
        let group = match (custom, name) {
            (None, "test") => Some(Group::CargoTest),
            (None, "nextest") => Some(Group::Nextest),
            _ => None,
        };
        Ok(Self {
            name: name.to_owned(),
            once: settings.is_some_and(|task| task.once),
            no_run: group.is_some() && flags_contain(&extra, "--no-run"),
            extra,
            command,
            collect_artifacts: custom.is_none() && name == "build",
            group,
        })
    }

    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "placeholders of the config"
    )]
    fn expand(&self, package: &Package, spec: &str) -> Vec<String> {
        self.command
            .iter()
            .map(|arg| {
                arg.replace("{spec}", spec)
                    .replace("{package}", &package.name)
            })
            .collect()
    }

    /// The command to run. It uses the full package ID, because a dependency can have the same
    /// name and version as a workspace member.
    pub fn command_for(&self, package: &Package) -> Vec<String> {
        self.expand(package, &package.id.repr)
    }

    /// The command as part of a key: package IDs contain the path of the checkout.
    pub fn key_command_for(&self, package: &Package) -> Vec<String> {
        self.expand(package, &format!("{}@{}", package.name, package.version))
    }

    pub fn uses_nextest(&self) -> bool {
        self.command.iter().any(|arg| arg == "nextest")
    }
}

impl Group {
    /// Tests exactly `packages`. All of them are built together, but only `run` have to run:
    /// nextest gets a filter for that, while for `cargo test` it is up to the hooks.
    pub fn command(
        self,
        config: &[String],
        packages: &[&Package],
        run: &[&Package],
        extra: &[String],
    ) -> Vec<String> {
        let split = extra.iter().position(|arg| arg == "--");
        let (flags, test_args) = extra.split_at(split.unwrap_or(extra.len()));
        let mut command = words(&["cargo"]);
        match self {
            Self::CargoTest => {
                command.extend_from_slice(config);
                command.push("test".to_owned());
                command.extend_from_slice(flags);
            }
            Self::Nextest => {
                command.extend(words(&["nextest", "run"]));
                command.extend_from_slice(config);
                let (filters, flags) = split_filters(flags);
                command.extend(flags);
                if !flags_contain(extra, "--no-tests") {
                    command.push("--no-tests=pass".to_owned());
                }
                let names: Vec<_> = run
                    .iter()
                    .map(|package| format!("package(={})", package.name))
                    .collect();
                let mut filter = format!("({})", names.join(" | "));
                if !filters.is_empty() {
                    // nextest runs what matches any filter, so combine them explicitly.
                    let filters: Vec<_> = filters.iter().map(|text| format!("({text})")).collect();
                    filter = format!("{filter} & ({})", filters.join(" | "));
                }
                command.push("-E".to_owned());
                command.push(filter);
            }
        }
        for package in packages {
            command.push("-p".to_owned());
            command.push(package.id.repr.clone());
        }
        // A failure must not keep the tests of other packages from running. nextest rejects this
        // together with --no-run.
        if !flags_contain(extra, "--no-fail-fast") && !flags_contain(extra, "--no-run") {
            command.push("--no-fail-fast".to_owned());
        }
        command.extend_from_slice(test_args);
        command
    }

    /// The command as part of a key. The packages are part of the key separately.
    pub fn key_command(self, extra: &[String]) -> Vec<String> {
        let mut command = match self {
            Self::CargoTest => words(&["cargo", "test"]),
            Self::Nextest => words(&["cargo", "nextest", "run"]),
        };
        command.extend_from_slice(extra);
        command
    }
}

/// Joins two lists of arguments that can both have a part for the test binary after `--`.
pub fn combine(first: &[String], second: &[String]) -> Vec<String> {
    let split = |args: &[String]| {
        let at = args.iter().position(|arg| arg == "--");
        let (flags, rest) = args.split_at(at.unwrap_or(args.len()));
        (
            flags.to_vec(),
            rest.iter().skip(1).cloned().collect::<Vec<_>>(),
        )
    };
    let ((mut flags, mut test_args), (more_flags, more_test_args)) = (split(first), split(second));
    flags.extend(more_flags);
    test_args.extend(more_test_args);
    if !test_args.is_empty() {
        flags.push("--".to_owned());
        flags.extend(test_args);
    }
    flags
}

/// The last value of a flag, given as `--flag value`, `--flag=value`, `-f value` or `-fvalue`.
pub fn flag_value<'a>(args: &'a [String], long: &str, short: Option<&str>) -> Option<&'a str> {
    let mut args = args.iter().take_while(|arg| *arg != "--");
    let mut value = None;
    while let Some(arg) = args.next() {
        if arg == long || Some(arg.as_str()) == short {
            value = args.next().map(String::as_str);
        } else if let Some(rest) = arg
            .strip_prefix(long)
            .and_then(|rest| rest.strip_prefix('='))
        {
            value = Some(rest);
        } else if let Some(rest) = short.and_then(|short| arg.strip_prefix(short)) {
            value = Some(rest.strip_prefix('=').unwrap_or(rest));
        }
    }
    value
}

fn flags_contain(args: &[String], flag: &str) -> bool {
    args.iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg.split('=').next() == Some(flag))
}

/// Separates nextest filter expressions from other flags.
pub fn split_filters(flags: &[String]) -> (Vec<String>, Vec<String>) {
    const NAMES: [&str; 3] = ["--filterset", "--filter-expr", "-E"];
    let (mut filters, mut rest) = (Vec::new(), Vec::new());
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        if NAMES.contains(&flag.as_str()) {
            filters.extend(flags.next().cloned());
        } else if let Some(value) = NAMES.iter().find_map(|name| flag.strip_prefix(name)) {
            filters.push(value.strip_prefix('=').unwrap_or(value).to_owned());
        } else {
            rest.push(flag.clone());
        }
    }
    (filters, rest)
}

pub fn words(words: &[&str]) -> Vec<String> {
    words.iter().map(|&word| word.to_owned()).collect()
}
