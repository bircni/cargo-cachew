use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use anyhow::ensure;
use cargo_metadata::Package;

use crate::{
    affected::{Base, Comparison},
    cli::RunArgs,
    config::FILE,
    edit::add_inputs,
    embedded::embeds_folder,
    entry::{self, Entry},
    exec::{self, Log, Outcome, Stream},
    hook::{CaseSettings, Record, Session},
    included::Included,
    junit::Report,
    key::{Key, KeyBuilder, SAME_INPUTS, folder_files, unmatched_inputs},
    sandbox::{self, Access, Sandbox},
    store::{Store, last_name, max_size_mb},
    summary::{Reason, State, Summary},
    task::{Group, Task},
    workspace::{Workspace, hook_conflict},
};

mod once;
mod why;

pub use why::why;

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
    let store = Store::new(&workspace.config, workspace.root())?;
    let runner = Runner::new(args, &workspace, store);
    let packages = workspace.select(&args.package, &args.exclude)?;

    if args.dry_run {
        for (place, pattern) in unmatched_inputs(&workspace)? {
            eprintln!("warning: `{pattern}` in {place} matches no file");
        }
    }

    if args.sandbox {
        runner.check_sandbox(&tasks)?;
    }

    let base = args
        .affected
        .then(|| Base::new(&workspace, args.base.as_deref()))
        .transpose()?;
    let comparison = base
        .as_ref()
        .map(|base| Comparison::new(&workspace, base, &runner.store));

    let mut summary = Summary::default();
    for task in &tasks {
        if task.once {
            runner.run_once(task, &mut summary)?;
            continue;
        }
        let group = task.group.filter(|_| runner.can_group());
        let unaffected = match &comparison {
            Some(comparison) => unaffected(comparison, task, group, args.isolated, &packages)?,
            None => BTreeSet::new(),
        };
        let names: Vec<_> = packages
            .iter()
            .map(|package| package.name.as_str())
            .filter(|name| !unaffected.contains(*name))
            .collect();
        if names.is_empty() {
            continue;
        }
        if let Some(failed) = runner.run_needed(task, &names, &mut summary)? {
            summary.fail(format!(
                "{} (did not run, because it needs {failed})",
                task.name
            ));
            continue;
        }
        runner.unaffected.replace(unaffected);
        if task.group == Some(Group::Nextest) {
            let report = Report::find(workspace.root(), &task.extra);
            runner.report.replace(report);
        }
        match group {
            Some(group) if args.isolated => {
                for &package in &packages {
                    runner.run_group(task, group, &[package], &mut summary)?;
                }
            }
            Some(group) => runner.run_group(task, group, &packages, &mut summary)?,
            None => {
                for package in &packages {
                    if !runner.unaffected.borrow().contains(package.name.as_str()) {
                        runner.run_one(task, package, &mut summary)?;
                    }
                }
            }
        }
        if let Some(report) = runner.report.take()
            && !args.dry_run
            && let Err(error) = report.finish()
        {
            eprintln!("warning: the JUnit report is incomplete: {error:#}");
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

/// The packages that did not change since the base.
fn unaffected(
    comparison: &Comparison<'_>,
    task: &Task,
    group: Option<Group>,
    isolated: bool,
    packages: &[&Package],
) -> anyhow::Result<BTreeSet<String>> {
    let together = group.filter(|_| !isolated).map(|group| (group, packages));
    let affected: BTreeSet<_> = comparison
        .changes(task, packages, together)?
        .into_iter()
        .map(|(package, _)| package.name.as_str())
        .collect();
    let unaffected: BTreeSet<_> = packages
        .iter()
        .map(|package| package.name.to_string())
        .filter(|name| !affected.contains(name.as_str()))
        .collect();
    if !unaffected.is_empty() {
        let names = Vec::from_iter(unaffected.iter().map(String::as_str)).join(", ");
        eprintln!("cachew: {} is not affected in {names}", task.name);
    }
    Ok(unaffected)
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
    /// The `JUnit` report of the current task, if nextest writes one.
    report: RefCell<Option<Report>>,
    /// The packages that the current task leaves out.
    unaffected: RefCell<BTreeSet<String>>,
    /// The commands of tasks without a package that have run, and whether they succeeded.
    done: RefCell<HashMap<Vec<String>, bool>>,
    /// The state of the outputs that they would have created, in a dry run.
    results: RefCell<BTreeMap<String, String>>,
}

impl<'r> Runner<'r> {
    fn new(args: &'r RunArgs, workspace: &'r Workspace, store: Store) -> Self {
        Self {
            args,
            workspace,
            store,
            report: RefCell::default(),
            unaffected: RefCell::default(),
            done: RefCell::default(),
            results: RefCell::default(),
        }
    }
}

impl Runner<'_> {
    /// For the current state of all files.
    fn keys(&self) -> anyhow::Result<KeyBuilder<'_>> {
        KeyBuilder::with_results(self.workspace, self.results.borrow().clone())
    }

    const fn ignores_results(&self) -> bool {
        self.args.force || self.args.sandbox
    }

    fn check_sandbox(&self, tasks: &[Task]) -> anyhow::Result<()> {
        for task in tasks {
            Sandbox::new(self.workspace, task)?;
        }
        ensure!(
            self.can_group(),
            "--sandbox does not work with a custom runner or rustdoc"
        );
        Ok(())
    }

    fn can_group(&self) -> bool {
        let conflict = hook_conflict(self.workspace.root());
        if let Some(place) = &conflict {
            eprintln!(
                "warning: testing packages one by one, because {place} sets a runner or rustdoc"
            );
        }
        conflict.is_none()
    }

    /// Reuses the results of cached packages, and returns their names and the other packages.
    fn pending<'a>(
        &self,
        task: &Task,
        packages: &[&'a Package],
        key_command: &[String],
        summary: &mut Summary,
    ) -> anyhow::Result<(BTreeSet<String>, Vec<Pending<'a>>)> {
        let mut skip = BTreeSet::new();
        let mut pending = Vec::new();
        let keys = self.keys()?;
        for &package in packages {
            if self.unaffected.borrow().contains(package.name.as_str()) {
                skip.insert(package.name.to_string());
                continue;
            }
            let label = format!("{} {}", task.name, package.name);
            let (key, hit) = self.look_up(task, package, &label, || {
                keys.group_key(package, &task.name, key_command, packages)
            });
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
        Ok((skip, pending))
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
        let (skip, pending) = self.pending(task, packages, &key_command, summary)?;
        if pending.is_empty() || self.args.dry_run {
            return Ok(());
        }

        let sandbox = self
            .args
            .sandbox
            .then(|| Sandbox::new(self.workspace, task));
        let sandbox = sandbox.transpose()?;
        let existing = sandbox.as_ref().map_or_default(Sandbox::existing);
        let session = Session::new(group, skip, self.case_settings(group, &pending)?, sandbox)?;
        let run: Vec<_> = pending.iter().map(|pending| pending.package).collect();
        let line = group.command(&session.cargo_args(), packages, &run, &task.extra);
        let mut command = exec::command(&line, self.workspace.root())?;
        if group == Group::CargoTest {
            session.install(&mut command);
        }
        let start = SystemTime::now();
        let outcome = exec::run(command, false)?;
        let mut records = session.records()?;
        let suites = self.collect_report(start, &outcome);
        if group == Group::Nextest {
            self.save_cases(
                &unchanged_packages(self.workspace, task, &pending, packages, &key_command)?,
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
        let keys = self.keys()?;
        let included = Included::scan(self.workspace);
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
            let undeclared =
                self.undeclared(task, package, key.as_ref(), &included, &own, &existing)?;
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
            if undeclared {
                if self.args.write {
                    summary.not_cached(&label, "its inputs were just declared");
                } else {
                    summary.not_cached(&label, "it uses undeclared files");
                    summary.fail(format!("{label} (undeclared inputs, see above)"));
                }
                continue;
            }
            let Some(key) = key else { continue };
            let now = keys.group_key(package, &task.name, &key_command, packages);
            let Some(key) = self.key_after_run(package, &key, now, &included, start) else {
                summary.not_cached(&label, "its inputs changed while it ran");
                continue;
            };
            let oldest = own.iter().filter_map(|record| record.cached).min();
            let log = log_of(group, own, package);
            let mut entry = Entry::new(key.hash.clone(), duration, log, Vec::new());
            entry.created = oldest.unwrap_or(entry.created);
            entry.junit = suites_of(suites.as_ref(), package);
            self.save(task, package.name.as_str(), &key, &entry);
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
                let context = pending.key.as_ref()?.base().without_compiled_sources();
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
            reuse: !self.args.verify && !self.ignores_results(),
            max_age: self.store.max_age(),
        }))
    }

    /// Remembers single tests that passed, even if others failed or never ran. `unchanged` are
    /// the packages whose inputs stayed the same during the run.
    fn save_cases(&self, unchanged: &BTreeSet<String>, records: &[Record]) {
        let mut attempts: BTreeMap<&str, bool> = BTreeMap::new();
        let mut counts: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for record in records {
            // A skipped test keeps the time at which it really passed.
            if let Some(case) = &record.case {
                *attempts.entry(case).or_insert(true) &= record.success;
                let (cached, total) = counts.entry(&record.package).or_default();
                *cached += usize::from(record.cached.is_some());
                *total += 1;
            }
        }
        let known: BTreeMap<_, _> = records
            .iter()
            .filter(|record| record.cached.is_none())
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
        let (key, mut hit) = self.look_up(task, package, &label, || {
            self.key(task, package, &key_command)
        });
        if let (None, Some(key), true) = (
            &hit,
            &key,
            task.collect_artifacts && !self.ignores_results(),
        ) {
            hit = self.store.get(&key.in_folder(self.workspace.root()));
        }
        if self.use_hit(task, package, &label, key.as_ref(), hit.as_ref(), summary)?
            || self.args.dry_run
        {
            return Ok(());
        }

        let (start, start_time) = (Instant::now(), SystemTime::now());
        let process = exec::command(&command, self.workspace.root())?;
        let outcome = exec::run(process, task.collect_artifacts)?;
        let duration = start.elapsed();
        let suites = self.collect_report(start_time, &outcome);
        if !outcome.status.success() {
            summary.finish(&label, State::Failed, duration);
            let stale = hit.as_ref().map(|hit| hit.key.as_str());
            return self.fail(label, stale, summary);
        }
        summary.finish(&label, State::Passed, duration);
        let Some(key) = key else { return Ok(()) };
        // A result only belongs to the key if the inputs stayed the same during the run.
        let now = self.key(task, package, &key_command);
        let included = Included::scan(self.workspace);
        let Some(key) = self.key_after_run(package, &key, now, &included, start_time) else {
            summary.not_cached(&label, "its inputs changed while it ran");
            return Ok(());
        };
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
        let mut entry = Entry::new(hash, duration, outcome.log, files);
        entry.junit = suites_of(suites.as_ref(), package);
        self.save(task, package.name.as_str(), &key, &entry);
        Ok(())
    }

    /// Computes a key and looks for a result. There is no key if caching is turned off or if inputs
    /// are unreadable.
    fn look_up(
        &self,
        task: &Task,
        package: &Package,
        label: &str,
        compute: impl FnOnce() -> anyhow::Result<Key>,
    ) -> (Option<Key>, Option<Entry>) {
        let config = self.workspace.package_config(package);
        if task.no_run || config.is_some_and(|config| config.no_cache.applies_to(&task.name)) {
            return (None, None);
        }
        let found = compute().and_then(|key| {
            if self.ignores_results() {
                return Ok((key, None));
            }
            match self.store.get(&key.hash) {
                Some(entry) if !entry.included.is_empty() => {
                    let key = key.with_compiled(self.workspace, &entry.included)?;
                    let hit = self.store.get(&key.hash);
                    Ok((key, hit))
                }
                hit => Ok((key, hit)),
            }
        });
        match found {
            Ok((key, hit)) => (Some(key), hit),
            Err(error) => {
                eprintln!("warning: not caching {label}: {error:#}");
                (None, None)
            }
        }
    }

    /// Adds what the compiler included and what build scripts watch to a key. Returns nothing if any input changed
    /// since `start`, because the result then belongs to neither state.
    fn key_after_run(
        &self,
        package: &Package,
        before: &Key,
        now: anyhow::Result<Key>,
        included: &Included<'_>,
        start: SystemTime,
    ) -> Option<Key> {
        // Files that did not exist before and are included now were made by a build script. They
        // are not inputs, because a new checkout does not have them.
        let (now, outputs) = now.ok()?.without_new_includes(before);
        if now != before.base() {
            return None;
        }
        let mut files = included.missing_from(&now, package).ok()?;
        files.retain(|file| !outputs.contains(file));
        files.extend(before.compiled());
        let root = self.workspace.root();
        let is_new_file = |file: &Path| {
            let modified = fs::metadata(file).and_then(|file| file.modified());
            modified.is_ok_and(|modified| modified > start)
        };
        let is_new = |file: &String| {
            let path = root.join(file);
            is_new_file(&path)
                || file.ends_with('/')
                    && path.is_dir()
                    && folder_files(self.workspace, &path)
                        .map_or(true, |files| files.iter().any(|file| is_new_file(file)))
        };
        if files.iter().any(is_new) {
            return None;
        }
        let key = now.with_compiled(self.workspace, &files).ok()?;
        key.extends(before).then_some(key)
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
            let reason = self.reason(task, package.name.as_str(), key);
            eprintln!("cachew: run {label} ({})", reason.short());
            summary.start(label, reason);
        }
        Ok(false)
    }

    /// Shows the files that the tests of a package used without being in its key, and returns
    /// whether there are any.
    fn undeclared(
        &self,
        task: &Task,
        package: &Package,
        key: Option<&Key>,
        included: &Included<'_>,
        records: &[Record],
        existing: &BTreeSet<PathBuf>,
    ) -> anyhow::Result<bool> {
        let Some(key) = key.filter(|_| self.args.sandbox) else {
            return Ok(false);
        };
        let mut access = Access::default();
        for record in records {
            access.add(record.access.clone().settle(existing));
        }
        let files = included.missing_from(key, package)?;
        let key = key.with_compiled(self.workspace, &files)?;
        let access = sandbox::undeclared(access, &key, package, &task.name, self.workspace)?;
        if access.is_empty() {
            return Ok(false);
        }
        if self.args.write {
            let patterns = sandbox::patterns(&access, package).into_iter();
            let patterns: Vec<_> = patterns.map(|(pattern, _)| pattern).collect();
            let path = self.workspace.root().join(FILE);
            let added = add_inputs(&path, &package.name, &task.name, &patterns)?;
            eprintln!(
                "cachew: added {added} inputs of the tests of {} to {FILE}. Remove those \
                 that do not matter for the results",
                package.name
            );
            return Ok(true);
        }
        eprintln!(
            "cachew: the tests of {} use files that are not part of the key. If results depend on \
             them, declare them in {FILE}:\n\n{}",
            package.name,
            sandbox::suggestion(&access, &task.name, package)
        );
        Ok(true)
    }

    /// The test suites that nextest just reported, by package.
    fn collect_report(
        &self,
        start: SystemTime,
        outcome: &Outcome,
    ) -> Option<BTreeMap<String, String>> {
        let mut report = self.report.borrow_mut();
        report.as_mut()?.collect(start, outcome.status.success())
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

    fn save(&self, task: &Task, package: &str, key: &Key, entry: &Entry) {
        self.store.put(entry);
        let included = key.compiled();
        if !included.is_empty() {
            self.store.put(&Entry::pointer(key.base().hash, included));
        }
        self.remember(task, package, key);
        let project = self.workspace.project();
        self.store.share_last(&project, package, &task.name, key);
    }

    fn key(&self, task: &Task, package: &Package, command: &[String]) -> anyhow::Result<Key> {
        self.keys()?.key(package, &task.name, command)
    }

    fn reuse(
        &self,
        task: &Task,
        package: &Package,
        key: &Key,
        entry: &Entry,
    ) -> anyhow::Result<()> {
        entry.restore(self.workspace.target_dir())?;
        if let Some(report) = self.report.borrow_mut().as_mut() {
            report.add_cached(entry.junit.as_deref());
        }
        if !self.args.no_replay {
            entry.log.replay()?;
        }
        self.remember(task, package.name.as_str(), key);
        Ok(())
    }

    fn reason(&self, task: &Task, package: &str, key: Option<&Key>) -> Reason {
        let Some(key) = key else {
            return Reason::new(if task.no_run {
                "--no-run is not cached"
            } else {
                "caching is off"
            });
        };
        if self.args.force {
            return Reason::new("forced");
        }
        if self.args.sandbox {
            return Reason::new("in the sandbox");
        }
        let task = &task.name;
        let last = self
            .store
            .local()
            .last(&last_name(self.workspace.root().display(), package, task))
            .or_else(|| {
                self.store
                    .shared_last(&self.workspace.project(), package, task)
            });
        let mut reason = key.explain(last.as_ref());
        if reason.text == SAME_INPUTS && self.store.max_age().is_set() {
            reason.text.push_str(", or it is too old");
        }
        reason
    }

    fn remember(&self, task: &Task, package: &str, key: &Key) {
        let name = last_name(self.workspace.root().display(), package, &task.name);
        if let Err(error) = self.store.local().set_last(&name, key) {
            eprintln!("warning: could not write to the local cache: {error:#}");
        }
    }
}

/// The output to show again for a cached package.
fn log_of(group: Group, records: Vec<Record>, package: &Package) -> Log {
    Log(match group {
        Group::CargoTest => records
            .into_iter()
            .flat_map(|record| record.log.0)
            .collect(),
        Group::Nextest => {
            let line = format!("        PASS {} tests of {}\n", records.len(), package.name);
            vec![(Stream::Stderr, line.into_bytes())]
        }
    })
}

/// What to store for a package if there is a report. It is empty for a package without tests.
fn suites_of(suites: Option<&BTreeMap<String, String>>, package: &Package) -> Option<String> {
    let suites = suites?.get(package.name.as_str());
    Some(suites.cloned().unwrap_or_default())
}

/// The packages whose keys are the same as before the run.
fn unchanged_packages(
    workspace: &Workspace,
    task: &Task,
    pending: &[Pending<'_>],
    packages: &[&Package],
    command: &[String],
) -> anyhow::Result<BTreeSet<String>> {
    let keys = KeyBuilder::new(workspace)?;
    Ok(pending
        .iter()
        .filter(|pending| {
            let now = keys
                .group_key(pending.package, &task.name, command, packages)
                .ok();
            let keys = pending.key.as_ref().zip(now);
            keys.is_some_and(|(before, now)| now.without_new_includes(before).0 == before.base())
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
