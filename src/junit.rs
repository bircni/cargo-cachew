//! Completes the `JUnit` report of nextest, which only has the tests that ran, with those of cached
//! packages. nextest escapes everything that tests print, so its tags can be found as plain text.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::Context as _;

use crate::task::flag_value;

const SUITE_START: &str = "<testsuite ";
const SUITE_END: &str = "</testsuite>";
/// The attributes of the whole report that add up those of its suites.
const COUNTS: [&str; 4] = ["tests", "skipped", "failures", "errors"];

pub struct Report {
    path: PathBuf,
    name: String,
    /// The first tag of the last report from nextest.
    root: Option<String>,
    suites: Vec<String>,
    /// How many times nextest ran, and how many packages were cached.
    runs: usize,
    cached: usize,
    /// Whether nextest stopped before it wrote a report.
    failed: bool,
    /// Whether a cached result has no test cases, because no report was configured then.
    incomplete: bool,
}

impl Report {
    /// Finds out whether nextest writes a report when it is started with these arguments.
    pub fn find(root: &Path, args: &[String]) -> Option<Self> {
        let file = flag_value(args, "--config-file", None).unwrap_or(".config/nextest.toml");
        let config = fs::read_to_string(root.join(file)).ok()?;
        let config: toml::Table = config.parse().ok()?;
        let profile = flag_value(args, "--profile", Some("-P"))
            .map(str::to_owned)
            .or_else(|| std::env::var("NEXTEST_PROFILE").ok())
            .unwrap_or_else(|| "default".to_owned());
        let path = junit_setting(&config, &profile, "path")?;
        let store = config
            .get("store")
            .and_then(|store| store.get("dir")?.as_str())
            // Not the target directory of Cargo, even if that is another one.
            .map_or_else(|| root.join("target/nextest"), |dir| root.join(dir));
        Some(Self {
            path: store.join(&profile).join(path),
            name: junit_setting(&config, &profile, "report-name")
                .unwrap_or_else(|| "nextest-run".to_owned()),
            root: None,
            suites: Vec::new(),
            runs: 0,
            cached: 0,
            failed: false,
            incomplete: false,
        })
    }

    /// Reads what nextest wrote since `start`, and returns the suites of each package.
    /// Returns nothing if there is no new report.
    pub fn collect(
        &mut self,
        start: SystemTime,
        success: bool,
    ) -> Option<BTreeMap<String, String>> {
        self.runs += 1;
        let is_new = fs::metadata(&self.path)
            .and_then(|file| file.modified())
            .is_ok_and(|modified| modified >= start);
        let text = is_new
            .then(|| fs::read_to_string(&self.path).ok())
            .flatten();
        let Some((root, suites)) = text.as_deref().and_then(split) else {
            self.failed |= !success;
            return None;
        };
        self.root = Some(root.to_owned());
        let mut packages: BTreeMap<String, String> = BTreeMap::new();
        for suite in suites {
            // The name is `package`, `package::test` or `package::bin/name`.
            let name = attribute(suite, "name").unwrap_or_default();
            let package = name.split("::").next().unwrap_or_default();
            packages
                .entry(package.to_owned())
                .or_default()
                .push_str(suite);
            self.suites.push(suite.to_owned());
        }
        Some(packages)
    }

    /// Adds the suites of a cached package.
    pub fn add_cached(&mut self, suites: Option<&str>) {
        self.cached += 1;
        match suites.map(split_suites) {
            Some(Some(suites)) => self.suites.extend(suites.into_iter().map(str::to_owned)),
            _ => self.incomplete = true,
        }
    }

    /// Writes the whole report, unless the one from nextest is already complete.
    pub fn finish(&self) -> anyhow::Result<()> {
        if self.incomplete {
            eprintln!(
                "warning: the JUnit report does not have the tests of all cached packages; use \
                 --force once to add them"
            );
        }
        // After a build error, there is no report without cachew either.
        if self.failed || (self.cached == 0 && self.runs < 2) {
            return Ok(());
        }
        let dir = self.path.parent().context("the report has no folder")?;
        fs::create_dir_all(dir)?;
        fs::write(&self.path, self.text())
            .with_context(|| format!("cannot write {}", self.path.display()))
    }

    fn text(&self) -> String {
        let mut root = self.root.clone().unwrap_or_else(|| {
            let name = self.name.replace('&', "&amp;").replace('<', "&lt;");
            let name = name.replace('"', "&quot;");
            format!(
                "<testsuites name=\"{name}\" tests=\"0\" skipped=\"0\" failures=\"0\" \
                 errors=\"0\" time=\"0.000\">"
            )
        });
        for count in COUNTS {
            let sum: u64 = self
                .suites
                .iter()
                .filter_map(|suite| attribute(suite, count)?.parse::<u64>().ok())
                .sum();
            set_attribute(&mut root, count, &sum.to_string());
        }
        let mut text = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{root}\n");
        for suite in &self.suites {
            text.push_str("    ");
            text.push_str(suite);
            text.push('\n');
        }
        text.push_str("</testsuites>\n");
        text
    }
}

/// A setting from the `junit` table of a profile. Profiles can inherit from others, and all of them
/// fall back to the default one in the end.
fn junit_setting(config: &toml::Table, profile: &str, key: &str) -> Option<String> {
    let profiles = config.get("profile")?;
    let mut name = profile;
    let mut seen = HashSet::new();
    while seen.insert(name) {
        let profile = profiles.get(name);
        let value = profile.and_then(|profile| profile.get("junit")?.get(key)?.as_str());
        if let Some(value) = value {
            return Some(value.to_owned());
        }
        let parent = profile.and_then(|profile| profile.get("inherits")?.as_str());
        name = parent.unwrap_or("default");
    }
    None
}

/// The first tag of a report, and its suites.
fn split(text: &str) -> Option<(&str, Vec<&str>)> {
    let (_, text) = text.split_at(text.find("<testsuites ")?);
    let (root, rest) = text.split_at(text.find('>')? + 1);
    if root.ends_with("/>") {
        return None;
    }
    Some((root, split_suites(rest)?))
}

/// Returns nothing if a suite does not end.
fn split_suites(mut text: &str) -> Option<Vec<&str>> {
    let mut suites = Vec::new();
    while let Some(start) = text.find(SUITE_START) {
        let (_, rest) = text.split_at(start);
        let (suite, rest) = rest.split_at(rest.find(SUITE_END)? + SUITE_END.len());
        suites.push(suite);
        text = rest;
    }
    Some(suites)
}

/// The value of an attribute in the first tag.
fn attribute<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let tag = text.split('>').next()?;
    let (_, value) = tag.split_once(&format!(" {name}=\""))?;
    value.split('"').next()
}

fn set_attribute(tag: &mut String, name: &str, value: &str) {
    let start = format!(" {name}=\"");
    if let Some((before, rest)) = tag.split_once(&start)
        && let Some((_, after)) = rest.split_once('"')
    {
        *tag = format!("{before}{start}{value}\"{after}");
    }
}
