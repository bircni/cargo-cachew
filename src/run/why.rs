use std::fmt::Write as _;

use anyhow::{Context as _, ensure};

use super::Runner;
use crate::{
    cli::{RunArgs, WhyArgs},
    store::Store,
    summary::Summary,
    task::Task,
    workspace::Workspace,
};

/// Shows the inputs of a task, and which of them changed since its last success.
pub fn why(args: &WhyArgs) -> anyhow::Result<bool> {
    let run = RunArgs {
        tasks: vec![args.task.clone()],
        package: args.package.clone(),
        exclude: args.exclude.clone(),
        isolated: args.isolated,
        args: args.args.clone(),
        dry_run: true,
        ..RunArgs::default()
    };
    let mut workspace = Workspace::load(false)?;
    let task = Task::resolve(&args.task, &workspace.config, &args.args)?;
    if task.uses_nextest() {
        workspace = Workspace::load(true)?;
    }
    let store = Store::new(&workspace.config, workspace.root())?;
    let runner = Runner::new(&run, &workspace, store);
    let packages = workspace.select(&args.package, &args.exclude)?;
    let mut needed = Summary::default();
    let names: Vec<_> = args.name.as_deref().into_iter().collect();
    runner.run_needed(&task, &names, &mut needed)?;
    let keys = runner.keys()?;

    let (label, name, key, hit) = if task.once {
        ensure!(
            args.name.is_none(),
            "`{}` runs once, and not for a package",
            task.name
        );
        let key = keys.once_key(&task.name, &task.command)?;
        let hit = runner.store.get(&key.hash);
        (task.name.clone(), "", Some(key), hit)
    } else {
        let name = args.name.as_deref().context("name a package as well")?;
        let package = packages
            .iter()
            .find(|package| package.name.as_str() == name)
            .with_context(|| format!("package `{name}` is not selected"))?;
        let label = format!("{} {name}", task.name);
        let (key, hit) = runner.look_up(&task, package, &label, || {
            match task.group.filter(|_| runner.can_group()) {
                Some(group) => {
                    let alone = [*package];
                    let all = if args.isolated { &alone[..] } else { &packages };
                    keys.group_key(package, &task.name, &group.key_command(&task.extra), all)
                }
                None => keys.key(package, &task.name, &task.key_command_for(package)),
            }
        });
        (label, name, key, hit)
    };

    let mut text = String::new();
    if hit.is_some() {
        let _ = writeln!(text, "{label}: cached");
    } else {
        let reason = runner.reason(&task, name, key.as_ref());
        let _ = writeln!(text, "{label}: has to run ({})", reason.text);
        for change in &reason.changes {
            let _ = writeln!(text, "  {change}");
        }
    }
    if let Some(key) = key.filter(|_| args.inputs) {
        let _ = writeln!(text, "\nkey {}", key.hash);
        for (label, hash) in key.inputs() {
            let _ = writeln!(text, "  {:12}  {label}", hash.get(..12).unwrap_or(hash));
        }
    }
    print!("{text}");
    Ok(true)
}
