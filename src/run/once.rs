use std::time::{Duration, Instant};

use anyhow::Context as _;

use super::Runner;
use crate::{
    entry::Entry,
    exec,
    key::hash_artifacts,
    once,
    summary::{Reason, State, Summary},
    task::Task,
};

impl Runner<'_> {
    /// Runs what a task needs. Returns the name of a task that failed, if any.
    pub(super) fn run_needed(
        &self,
        task: &Task,
        packages: &[&str],
        summary: &mut Summary,
    ) -> anyhow::Result<Option<String>> {
        let config = &self.workspace.config;
        let mut needed = Vec::new();
        let of_packages = packages.iter().map(|package| Some(*package));
        for package in of_packages.chain([None]) {
            for name in once::dependencies(config, &task.name, package)? {
                if !needed.contains(&name) {
                    needed.push(name);
                }
            }
        }
        for name in needed {
            let task = Task::resolve(name, config, &[])?;
            if !self.run_once(&task, summary)? {
                return Ok(Some(name.to_owned()));
            }
        }
        Ok(None)
    }

    /// Runs a task that has no package, unless it was done before. Returns whether it succeeded.
    pub(super) fn run_once(&self, task: &Task, summary: &mut Summary) -> anyhow::Result<bool> {
        let label = task.name.as_str();
        if let Some(success) = self.done.borrow().get(&task.command) {
            return Ok(*success);
        }
        let config = self.workspace.config.tasks.get(label);
        let config = config.context("the task has no configuration")?;
        let outputs = once::outputs(self.workspace, config)?;
        let key = self.keys()?.once_key(label, &task.command)?;
        let hit = if self.ignores_results() {
            None
        } else {
            self.store.get(&key.hash)
        };
        let success = match hit {
            Some(entry) if !self.args.verify => {
                eprintln!("cachew: cached {label}");
                if self.args.dry_run {
                    let state = hash_artifacts(&entry.files);
                    self.results.borrow_mut().insert(label.to_owned(), state);
                } else {
                    once::restore(self.workspace, &outputs, &entry)?;
                    if !self.args.no_replay {
                        entry.log.replay()?;
                    }
                    self.remember(task, "", &key);
                }
                summary.cached(label, Duration::from_millis(entry.duration_ms));
                true
            }
            hit => {
                let reason = if hit.is_some() {
                    Reason::new("verifying the cached result")
                } else {
                    self.reason(task, "", Some(&key))
                };
                eprintln!("cachew: run {label} ({})", reason.short());
                summary.start(label, reason);
                if self.args.dry_run {
                    // Nobody knows what it would create.
                    let state = "unknown".to_owned();
                    self.results.borrow_mut().insert(label.to_owned(), state);
                    true
                } else {
                    let dir = config.dir.as_deref().unwrap_or_default();
                    let dir = self.workspace.root().join(dir);
                    let start = Instant::now();
                    let outcome = exec::run(exec::command(&task.command, &dir)?, false)?;
                    let success = outcome.status.success();
                    let state = if success {
                        State::Passed
                    } else {
                        State::Failed
                    };
                    summary.finish(label, state, start.elapsed());
                    if success {
                        let now = self.keys()?.once_key(label, &task.command)?;
                        if now == key {
                            let files = once::collect(self.workspace, &outputs)
                                .with_context(|| format!("the task `{label}` is incomplete"))?;
                            let hash = key.hash.clone();
                            let entry = Entry::new(hash, start.elapsed(), outcome.log, files);
                            self.save(task, "", &key, &entry);
                        } else {
                            summary.not_cached(label, "its inputs changed while it ran");
                        }
                    } else {
                        let old = hit.map(|entry| entry.key);
                        self.fail(label.to_owned(), old.as_deref(), summary)?;
                    }
                    success
                }
            }
        };
        self.done.borrow_mut().insert(task.command.clone(), success);
        Ok(success)
    }
}
