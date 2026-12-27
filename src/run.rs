use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use anyhow::ensure;
use cargo_metadata::Package;

use crate::{
    cli::RunArgs,
    embedded::embeds_folder,
    entry::{self, Entry},
    exec::{self, Log, Outcome, Stream},
    hook::{CaseSettings, Record, Session},
    key::{Key, KeyBuilder},
    store::{Store, last_name, max_size_mb},
    summary::{Reason, State, Summary},
    task::{Group, Task},
    workspace::{Workspace, hook_conflict},
};

/// Runs the requested tasks and returns whether all of them succeeded.
pub fn run(args: &RunArgs) -> anyhow::Result<bool> {
    ensure!(
        args.args.is_empty() || args.tasks.len() == 1,
        "extra arguments can only be passed to a single task"
    );
    let mut workspace = Workspace::load(false)?;
    let tasks = args
        .tasks
        .iter()
        .map(|name| Task::resolve(name, &workspace.config, &args.args))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if tasks.iter().any(Task::uses_nextest) {
        workspace = Workspace::load(true)?;
    }
    let runner = Runner {
        args,
        workspace: &workspace,
        store: Store::new(&workspace.config, workspace.root())?,
    };
    let packages = workspace.select(&args.package, &args.exclude)?;

    let mut summary = Summary::default();
    for task in &tasks {
        match task.group.filter(|_| runner.can_group()) {
            Some(group) if args.isolated => {
                for &package in &packages {
                    runner.run_group(task, group, &[package], &mut summary)?;
                }
            }
            Some(group) => runner.run_group(task, group, &packages, &mut summary)?,
            None => {
                for package in &packages {
                    runner.run_one(task, package, &mut summary)?;
                }
            }
        }
    }
    if !args.dry_run {
        let max_size = max_size_mb(&workspace.config)?;
        if let Err(error) = runner.store.local().gc(max_size) {
            eprintln!("warning: could not clean up the local cache: {error:#}");
        }
    }
    summary.print(args.dry_run);
    if !args.dry_run {
        summary.write_step_summary();
    }
    Ok(summary.success())
}

/// A package whose tests have to run.
struct Pending<'a> {
    package: &'a Package,
    label: String,
    /// `None` if the result must not be cached.
    key: Option<Key>,
    /// Whether this checks a cached success.
    verifying: bool,
}

struct Runner<'a> {
    args: &'a RunArgs,
    workspace: &'a Workspace,
    store: Store,
}

impl Runner<'_> {
    fn can_group(&self) -> bool {
        let conflict = hook_conflict(self.workspace.root());
        if let Some(place) = &conflict {
            eprintln!(
                "warning: testing packages one by one, because {place} sets a runner or rustdoc"
            );
        }
        conflict.is_none()
    }

    /// Tests several packages with a single command, which skips the cached ones.
    fn run_group(
        &self,
        task: &Task,
        group: Group,
        packages: &[&Package],
        summary: &mut Summary,
    ) -> anyhow::Result<()> {
        let key_command = group.key_command(&task.extra);
        let mut skip = BTreeSet::new();
        let mut pending = Vec::new();
        let keys = KeyBuilder::new(self.workspace)?;
        for &package in packages {
            let label = format!("{} {}", task.name, package.name);
            let key = self.checked_key(task, package, &label, || {
                keys.group_key(package, &key_command, packages)
            });
            let hit = self.lookup(key.as_ref());
            if self.use_hit(task, package, &label, key.as_ref(), hit.as_ref(), summary)? {
                skip.insert(package.name.to_string());
            } else {
                pending.push(Pending {
                    package,
                    label,
                    key,
                    verifying: hit.is_some(),
                });
            }
        }
        if pending.is_empty() || self.args.dry_run {
            return Ok(());
        }

        let session = Session::new(group, skip, self.case_settings(group, &pending)?)?;
        let run: Vec<_> = pending.iter().map(|pending| pending.package).collect();
        let line = group.command(&session.cargo_args(), packages, &run, &task.extra);
        let mut command = exec::command(&line, self.workspace.root())?;
        if group == Group::CargoTest {
            session.install(&mut command);
        }
        let outcome = exec::run(command, false)?;
        let mut records = session.records()?;
        if group == Group::Nextest {
            self.save_cases(
                &unchanged_packages(self.workspace, group, &pending, packages, &task.extra)?,
                &records,
            );
            for (note, count) in session.case_notes()? {
                eprintln!("cachew: {count} tests are not cached on their own: {note}");
            }
        }
        let complete = outcome.status.success()
            || match group {
                Group::CargoTest => cargo_test_is_complete(&outcome, &records),
                Group::Nextest => nextest_is_complete(&outcome),
            };
        if !complete {
            // Packages without a recorded failure may not have been tested at all.
            summary.fail(format!("{} (stopped early, see above)", task.name));
            return Ok(());
        }

        // A result only belongs to its key if the inputs stayed the same during the run.
        let keys = KeyBuilder::new(self.workspace)?;
        for Pending {
            package,
            label,
            key,
            verifying,
        } in pending
        {
            let own: Vec<_> = records
                .extract_if(.., |record| record.package == package.name.as_str())
                .collect();
            let duration = own.iter().map(|record| record.duration).sum();
            // With retries, the last attempt at a test counts.
            let last: BTreeMap<_, _> = own
                .iter()
                .map(|record| (&record.test, record.success))
                .collect();
            if !outcome.status.success() && last.values().any(|success| !success) {
                let stale = key.as_ref().filter(|_| verifying);
                summary.finish(&label, State::Failed, duration);
                self.fail(label, stale.map(|key| key.hash.as_str()), summary)?;
                continue;
            }
            summary.finish(&label, State::Passed, duration);
            if own.iter().any(|record| !record.success) {
                summary.not_cached(&label, "it has flaky or unfinished tests");
                continue;
            }
            let Some(key) = key else { continue };
            let now = keys.group_key(package, &key_command, packages).ok();
            if now.as_ref() != Some(&key) {
                summary.not_cached(&label, "its inputs changed while it ran");
                continue;
            }
            let log = match group {
                Group::CargoTest => own.into_iter().flat_map(|record| record.log.0).collect(),
                Group::Nextest => {
                    let line = format!("        PASS {} tests of {}\n", own.len(), package.name);
                    vec![(Stream::Stderr, line.into_bytes())]
                }
            };
            let log = Log(log);
            let entry = Entry::new(key.hash.clone(), duration, log, Vec::new());
            self.save(task, package, &key, &entry);
        }
        Ok(())
    }

    fn case_settings(
        &self,
        group: Group,
        pending: &[Pending<'_>],
    ) -> anyhow::Result<Option<CaseSettings>> {
        if group != Group::Nextest {
            return Ok(None);
        }
        let packages: BTreeMap<_, _> = pending
            .iter()
            .filter(|pending| {
                let config = self.workspace.package_config(pending.package);
                config.is_some_and(|config| config.test_cases)
            })
            .filter_map(|pending| {
                let context = pending.key.as_ref()?.without_compiled_sources();
                Some((pending.package.name.to_string(), context))
            })
            .collect();
        if packages.is_empty() {
            return Ok(None);
        }
        Ok(Some(CaseSettings {
            packages,
            cache_dir: self.store.local().root().to_owned(),
            std_libs: self.workspace.std_libs()?,
            reuse: !self.args.force && !self.args.verify,
        }))
    }

    /// Remembers single tests that passed, even if others failed or never ran. `unchanged` are
    /// the packages whose inputs stayed the same during the run.
    fn save_cases(&self, unchanged: &BTreeSet<String>, records: &[Record]) {
        let mut attempts: BTreeMap<&str, bool> = BTreeMap::new();
        let mut counts: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for record in records {
            if let Some(case) = &record.case {
                *attempts.entry(case).or_insert(true) &= record.success;
                let (cached, total) = counts.entry(&record.package).or_default();
                *cached += usize::from(record.cached);
                *total += 1;
            }
        }
        let known: BTreeMap<_, _> = records
            .iter()
            .filter_map(|record| Some((record.case.as_deref()?, record.package.as_str())))
            .collect();
        for (case, passed) in attempts {
            let result = if !passed {
                self.store.local().remove_case(case)
            } else if known
                .get(case)
                .is_some_and(|package| unchanged.contains(*package))
            {
                self.store.local().put_case(case)
            } else {
                Ok(())
            };
            if let Err(error) = result {
                eprintln!("warning: could not write to the local cache: {error}");
                return;
            }
        }
        for (package, (cached, total)) in counts {
            eprintln!("cachew: skipped {cached} of {total} tests of {package}");
        }
    }

    fn run_one(&self, task: &Task, package: &Package, summary: &mut Summary) -> anyhow::Result<()> {
        let label = format!("{} {}", task.name, package.name);
        let command = task.command_for(package);
        let key_command = task.key_command_for(package);
        // Earlier tasks can change files, so hash everything again for each task.
        let key = self.checked_key(task, package, &label, || self.key(package, &key_command));
        let mut hit = self.lookup(key.as_ref());
        if let (None, Some(key), true) = (&hit, &key, task.collect_artifacts && !self.args.force) {
            hit = self.store.get(&key.in_folder(self.workspace.root()));
        }
        if self.use_hit(task, package, &label, key.as_ref(), hit.as_ref(), summary)?
            || self.args.dry_run
        {
            return Ok(());
        }

        let start = Instant::now();
        let process = exec::command(&command, self.workspace.root())?;
        let outcome = exec::run(process, task.collect_artifacts)?;
        let duration = start.elapsed();
        if !outcome.status.success() {
            summary.finish(&label, State::Failed, duration);
            let stale = hit.as_ref().map(|hit| hit.key.as_str());
            return self.fail(label, stale, summary);
        }
        summary.finish(&label, State::Passed, duration);
        let Some(key) = key else { return Ok(()) };
        // A result only belongs to the key if the inputs stayed the same during the run.
        if self.key(package, &key_command).ok().as_ref() != Some(&key) {
            summary.not_cached(&label, "its inputs changed while it ran");
            return Ok(());
        }
        let files = if task.collect_artifacts {
            match entry::collect_artifacts(&outcome.captured, self.workspace.target_dir()) {
                Ok(files) => files,
                Err(error) => {
                    eprintln!("warning: not caching {label}: {error:#}");
                    return Ok(());
                }
            }
        } else {
            Vec::new()
        };
        // Without files, there is nothing that could contain a path.
        let is_local =
            !files.is_empty() && embeds_folder(&outcome.captured, self.workspace).unwrap_or(true);
        let hash = if is_local {
            key.in_folder(self.workspace.root())
        } else {
            key.hash.clone()
        };
        let entry = Entry::new(hash, duration, outcome.log, files);
        self.save(task, package, &key, &entry);
        Ok(())
    }

    /// Computes a key, unless caching is turned off for the package or its inputs are unreadable.
    fn checked_key(
        &self,
        task: &Task,
        package: &Package,
        label: &str,
        compute: impl FnOnce() -> anyhow::Result<Key>,
    ) -> Option<Key> {
        let config = self.workspace.package_config(package);
        if config.is_some_and(|config| config.no_cache.applies_to(&task.name)) {
            return None;
        }
        match compute() {
            Ok(key) => Some(key),
            Err(error) => {
                eprintln!("warning: not caching {label}: {error:#}");
                None
            }
        }
    }

    fn lookup(&self, key: Option<&Key>) -> Option<Entry> {
        key.filter(|_| !self.args.force)
            .and_then(|key| self.store.get(&key.hash))
    }

    /// Reports what happens to a package, and reuses the cached result if there is one. Returns
    /// whether that settles it.
    fn use_hit(
        &self,
        task: &Task,
        package: &Package,
        label: &str,
        key: Option<&Key>,
        hit: Option<&Entry>,
        summary: &mut Summary,
    ) -> anyhow::Result<bool> {
        if let (Some(key), Some(entry), false) = (key, hit, self.args.verify) {
            eprintln!("cachew: cached {label}");
            if !self.args.dry_run {
                self.reuse(task, package, key, entry)?;
            }
            summary.cached(label, Duration::from_millis(entry.duration_ms));
            return Ok(true);
        }
        if hit.is_some() {
            eprintln!("cachew: verify {label}");
            summary.start(label, Reason::new("verifying the cached result"));
        } else {
            let reason = self.reason(task, package, key);
            eprintln!("cachew: run {label} ({})", reason.short());
            summary.start(label, reason);
        }
        Ok(false)
    }

    /// Reports a failure. `stale` is the hash of a cached success that it disproves.
    fn fail(
        &self,
        label: String,
        stale: Option<&str>,
        summary: &mut Summary,
    ) -> anyhow::Result<()> {
        if let Some(hash) = stale {
            self.store.local().remove(hash)?;
            summary.fail(format!(
                "{label} (its cached success is stale: it is flaky or has an undeclared input)"
            ));
        } else {
            summary.fail(label);
        }
        Ok(())
    }

    fn save(&self, task: &Task, package: &Package, key: &Key, entry: &Entry) {
        self.store.put(entry);
        self.remember(task, package, key);
        let project = self.workspace.project();
        self.store
            .share_last(&project, &package.name, &task.name, key);
    }

    fn key(&self, package: &Package, command: &[String]) -> anyhow::Result<Key> {
        KeyBuilder::new(self.workspace)?.key(package, command)
    }

    fn reuse(
        &self,
        task: &Task,
        package: &Package,
        key: &Key,
        entry: &Entry,
    ) -> anyhow::Result<()> {
        entry.restore(self.workspace.target_dir())?;
        if !self.args.no_replay {
            entry.log.replay()?;
        }
        self.remember(task, package, key);
        Ok(())
    }

    fn reason(&self, task: &Task, package: &Package, key: Option<&Key>) -> Reason {
        let Some(key) = key else {
            return Reason::new("caching is off");
        };
        if self.args.force {
            return Reason::new("forced");
        }
        let (package, task) = (&package.name, &task.name);
        let last = self
            .store
            .local()
            .last(&last_name(self.workspace.root().display(), package, task))
            .or_else(|| {
                self.store
                    .shared_last(&self.workspace.project(), package, task)
            });
        key.explain(last.as_ref())
    }

    fn remember(&self, task: &Task, package: &Package, key: &Key) {
        let name = last_name(self.workspace.root().display(), &package.name, &task.name);
        if let Err(error) = self.store.local().set_last(&name, key) {
            eprintln!("warning: could not write to the local cache: {error:#}");
        }
    }
}

/// The packages whose keys are the same as before the run.
fn unchanged_packages(
    workspace: &Workspace,
    group: Group,
    pending: &[Pending<'_>],
    packages: &[&Package],
    extra: &[String],
) -> anyhow::Result<BTreeSet<String>> {
    let keys = KeyBuilder::new(workspace)?;
    let command = group.key_command(extra);
    Ok(pending
        .iter()
        .filter(|pending| {
            let now = keys.group_key(pending.package, &command, packages).ok();
            pending.key.is_some() && pending.key == now
        })
        .map(|pending| pending.package.name.to_string())
        .collect())
}

/// Whether every test ran although `cargo test` failed. Cargo then reports as many failed targets
/// as were recorded. Otherwise something else went wrong, such as a build error.
fn cargo_test_is_complete(outcome: &Outcome, records: &[Record]) -> bool {
    let failed = records.iter().filter(|record| !record.success).count();
    let noun = if failed == 1 { "target" } else { "targets" };
    failed > 0
        && outcome
            .log
            .plain_text()
            .contains(&format!(" {failed} {noun} failed:"))
}

/// Whether every test ran although nextest failed. Its summary then has the number of tests, and
/// otherwise something like `3/10 tests run`.
fn nextest_is_complete(outcome: &Outcome) -> bool {
    outcome.status.code() == Some(100)
        && outcome.log.plain_text().lines().any(|line| {
            line.trim_start()
                .strip_prefix("Summary [")
                .and_then(|rest| rest.split_once("] "))
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .is_some_and(|count| count.parse::<u64>().is_ok())
        })
}
