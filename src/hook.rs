//! Lets one `cargo test` cover many packages while skipping the tests of cached ones.
//!
//! Cargo starts test binaries through a configurable runner, and doctests through `$RUSTDOC`.
//! nextest uses the same runner, once per test. In each case, a session puts this executable in place under another name. The hook looks at which
//! package Cargo is testing, and then either skips it or runs it and records the result.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant, SystemTime},
};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::{
    exec::{self, Log},
    reach::{Binary, Reach},
    sandbox::{Access, Sandbox},
    store::{Local, MaxAge},
    task::Group,
};

const RUNNER: &str = "cachew-runner";
const RUSTDOC: &str = "cachew-rustdoc";
pub const RUNTOOL: &str = "--test-runtool";

#[derive(Serialize, Deserialize)]
struct Settings {
    skip: BTreeSet<String>,
    group: Group,
    /// The user's `RUSTDOC`, if set.
    rustdoc: Option<String>,
    cases: Option<CaseSettings>,
    sandbox: Option<Sandbox>,
}

/// How to cache single tests.
#[derive(Serialize, Deserialize)]
pub struct CaseSettings {
    /// A hash of everything but the compiled code, for each package that opted in.
    pub packages: BTreeMap<String, String>,
    pub cache_dir: PathBuf,
    pub std_libs: PathBuf,
    /// Whether to skip tests that passed before, or only to record new results.
    pub reuse: bool,
    pub max_age: MaxAge,
}

/// The keys of the tests in one binary, and why others have none.
#[derive(Default, Serialize, Deserialize)]
struct Cases {
    keys: BTreeMap<String, String>,
    notes: BTreeMap<String, usize>,
}

/// One test binary, the doctests of one package, or with nextest one attempt at a single test.
#[derive(Serialize, Deserialize)]
pub struct Record {
    pub package: String,
    /// The binary and its arguments, which are the same for all attempts at a test.
    pub test: String,
    /// Also `false` if it did not finish, for example because of a timeout.
    pub success: bool,
    pub duration: Duration,
    pub log: Log,
    /// The key of a single test, if it can be cached.
    pub case: Option<String>,
    /// If the test was skipped because it passed before, when that was, in seconds since 1970.
    pub cached: Option<u64>,
    /// What it used, if that was watched.
    pub access: Access,
}

pub struct Session {
    dir: tempfile::TempDir,
}

impl Session {
    pub fn new(
        group: Group,
        skip: BTreeSet<String>,
        cases: Option<CaseSettings>,
        sandbox: Option<Sandbox>,
    ) -> anyhow::Result<Self> {
        let session = Self {
            dir: tempfile::tempdir()?,
        };
        let executable = env::current_exe()?;
        for name in [RUNNER, RUSTDOC] {
            let link = session.program(name);
            if fs::hard_link(&executable, &link).is_err() {
                fs::copy(&executable, &link).context("could not set up the test hooks")?;
            }
        }
        let rustdoc = env::var("RUSTDOC")
            .or_else(|_| env::var("CARGO_BUILD_RUSTDOC"))
            .ok();
        let settings = serde_json::to_vec(&Settings {
            skip,
            group,
            rustdoc,
            cases,
            sandbox,
        })?;
        fs::write(settings_path(session.dir.path()), settings)?;
        fs::create_dir_all(records_path(session.dir.path()))?;
        fs::create_dir_all(cases_path(session.dir.path()))?;
        Ok(session)
    }

    fn program(&self, name: &str) -> PathBuf {
        self.dir
            .path()
            .join(format!("{name}{}", env::consts::EXE_SUFFIX))
    }

    /// Configuration arguments for Cargo or nextest.
    pub fn cargo_args(&self) -> [String; 2] {
        let runner = toml::Value::from(vec![self.program(RUNNER).to_string_lossy().into_owned()]);
        [
            "--config".to_owned(),
            format!("target.'cfg(all())'.runner={runner}"),
        ]
    }

    pub fn install(&self, command: &mut Command) {
        command.env("RUSTDOC", self.program(RUSTDOC));
    }

    /// Why tests cannot be cached on their own, with the number of tests.
    pub fn case_notes(&self) -> anyhow::Result<BTreeMap<String, usize>> {
        let mut notes = BTreeMap::new();
        for entry in fs::read_dir(cases_path(self.dir.path()))? {
            let cases: Cases = serde_json::from_slice(&fs::read(entry?.path())?)?;
            for (note, count) in cases.notes {
                *notes.entry(note).or_default() += count;
            }
        }
        Ok(notes)
    }

    /// The results so far, in the order in which they ran.
    pub fn records(&self) -> anyhow::Result<Vec<Record>> {
        let mut paths = fs::read_dir(records_path(self.dir.path()))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()?;
        paths.retain(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        });
        paths.sort_unstable();
        paths
            .iter()
            .map(|path| Ok(serde_json::from_slice(&fs::read(path)?)?))
            .collect()
    }
}

fn cases_path(session: &Path) -> PathBuf {
    session.join("cases")
}

fn settings_path(session: &Path) -> PathBuf {
    session.join("settings.json")
}

fn records_path(session: &Path) -> PathBuf {
    session.join("records")
}

/// Runs as a hook if this process was started under one of the hook names.
pub fn run_if_hook() -> Option<ExitCode> {
    let mut args = env::args_os();
    let program = PathBuf::from(args.next()?);
    let name = program.file_stem()?.to_str()?;
    let args: Vec<_> = args.collect();
    let session = program.parent()?;
    let result = match name {
        RUNNER => run_tests(session, &args),
        RUSTDOC => run_rustdoc(session, args),
        _ => return None,
    };
    Some(result.unwrap_or_else(|error| {
        eprintln!("error: cachew test hook: {error:#}");
        ExitCode::FAILURE
    }))
}

fn load(session: &Path) -> anyhow::Result<Settings> {
    Ok(serde_json::from_slice(&fs::read(settings_path(session))?)?)
}

fn run_tests(session: &Path, args: &[OsString]) -> anyhow::Result<ExitCode> {
    let (binary, args) = args.split_first().context("no test binary given")?;
    let mut command = Command::new(binary);
    command.args(args);
    let settings = load(session)?;
    match settings.group {
        Group::CargoTest => record(session, &settings, command, false),
        Group::Nextest if args.iter().any(|arg| arg == "--list") => {
            list_nextest(session, &settings, Path::new(binary), args, command)
        }
        Group::Nextest => {
            let name = args.iter().skip_while(|arg| *arg != "--exact").nth(1);
            let case = name.and_then(|name| {
                let cases = fs::read(case_file(session, Path::new(binary))).ok()?;
                let mut cases: Cases = serde_json::from_slice(&cases).ok()?;
                cases.keys.remove(name.to_str()?)
            });
            record_nextest(session, &settings, command, case)
        }
    }
}

/// nextest lists the tests of each binary before it runs any of them, which is the time to compute
/// their keys. It asks separately for ignored tests; the first list contains them as well.
fn list_nextest(
    session: &Path,
    settings: &Settings,
    binary: &Path,
    args: &[OsString],
    mut command: Command,
) -> anyhow::Result<ExitCode> {
    let package = env::var("CARGO_PKG_NAME").context("nextest did not name the package")?;
    let cases = settings.cases.as_ref();
    let context = cases.and_then(|cases| Some((cases, cases.packages.get(&package)?)));
    let Some((cases, context)) = context.filter(|_| !args.iter().any(|arg| arg == "--ignored"))
    else {
        let status = command.status().context("failed to list the tests")?;
        return Ok(exec::exit_code(status));
    };
    let output = command
        .stderr(Stdio::inherit())
        .output()
        .context("failed to list the tests")?;
    io::stdout().write_all(&output.stdout)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let tests: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .collect();

    let mut result = Cases::default();
    let reach = Binary::load(binary, &cases.std_libs)
        .and_then(|loaded| loaded.tests(tests.iter().copied()));
    match reach {
        Ok(reach) => {
            for (test, reach) in reach {
                match reach {
                    Reach::Hash(hash) => {
                        let key = blake3::hash(format!("{context}\0{hash}\0{test}").as_bytes());
                        result.keys.insert(test, key.to_hex().to_string());
                    }
                    Reach::Unknown(note) => *result.notes.entry(note.to_owned()).or_default() += 1,
                }
            }
        }
        Err(error) => {
            result.notes.insert(format!("{error:#}"), tests.len());
        }
    }
    fs::write(case_file(session, binary), serde_json::to_vec(&result)?)?;
    Ok(exec::exit_code(output.status))
}

fn case_file(session: &Path, binary: &Path) -> PathBuf {
    let name = blake3::hash(binary.as_os_str().as_encoded_bytes()).to_hex();
    cases_path(session).join(name.as_str())
}

fn run_rustdoc(session: &Path, args: Vec<OsString>) -> anyhow::Result<ExitCode> {
    let settings = load(session)?;
    let mut command = Command::new(settings.rustdoc.as_deref().unwrap_or("rustdoc"));
    if args.iter().any(|arg| arg == "--test") {
        command.args(without_runtool(args));
        return record(session, &settings, command, true);
    }
    // Cargo also asks for the version, and build scripts may use $RUSTDOC.
    restore_env(&mut command, &settings);
    let status = command
        .args(args)
        .status()
        .context("failed to run rustdoc")?;
    Ok(exec::exit_code(status))
}

/// Doctests must not go through the runner as well: they are recorded as a whole.
pub fn without_runtool(args: Vec<OsString>) -> Vec<OsString> {
    let mut args = args.into_iter();
    let mut kept = Vec::new();
    while let Some(arg) = args.next() {
        if arg == RUNTOOL {
            args.next();
        } else if !arg.to_string_lossy().starts_with("--test-runtool=") {
            kept.push(arg);
        }
    }
    kept
}

/// Tests may run Cargo themselves, and that must not see the hook.
fn restore_env(command: &mut Command, settings: &Settings) {
    match &settings.rustdoc {
        Some(rustdoc) => command.env("RUSTDOC", rustdoc),
        None => command.env_remove("RUSTDOC"),
    };
}

fn record(
    session: &Path,
    settings: &Settings,
    mut command: Command,
    is_doctest: bool,
) -> anyhow::Result<ExitCode> {
    let package = env::var("CARGO_PKG_NAME").context("Cargo did not name the package")?;
    if settings.skip.contains(&package) {
        eprintln!("     Skipped (cached)");
        return Ok(ExitCode::SUCCESS);
    }
    restore_env(&mut command, settings);
    let command_line = command.get_program().to_owned();
    let start = Instant::now();
    let (outcome, mut access) = watch(settings, command, |command| exec::run(command, false))?;
    if is_doctest {
        // The compiler and the linker look for libraries in many places.
        access.missing.clear();
    }
    if outcome.status.code().is_none() {
        eprintln!("test process ended abnormally: {}", outcome.status);
    }
    let record = Record {
        package,
        test: command_line.display().to_string(),
        success: outcome.status.success(),
        duration: start.elapsed(),
        log: outcome.log,
        case: None,
        cached: None,
        access,
    };
    save(&new_record_path(session)?, &record)?;
    Ok(exec::exit_code(outcome.status))
}

/// Runs a test, and watches it if the user asked for that.
fn watch<T>(
    settings: &Settings,
    command: Command,
    run: impl FnOnce(Command) -> anyhow::Result<T>,
) -> anyhow::Result<(T, Access)> {
    match &settings.sandbox {
        Some(sandbox) => sandbox.watch(command, run),
        None => Ok((run(command)?, Access::default())),
    }
}

/// Runs a single test. nextest handles its output, and may kill it together with this process, so
/// it counts as failed until it has finished.
fn record_nextest(
    session: &Path,
    settings: &Settings,
    command: Command,
    case: Option<String>,
) -> anyhow::Result<ExitCode> {
    let cached = settings
        .cases
        .as_ref()
        .filter(|cases| cases.reuse)
        .zip(case.as_ref())
        .and_then(|(cases, key)| {
            let created = Local::new(cases.cache_dir.clone()).case(key);
            created.filter(|&created| !cases.max_age.is_over(created))
        });
    let mut record = Record {
        package: env::var("CARGO_PKG_NAME").context("nextest did not name the package")?,
        test: format!("{command:?}"),
        success: cached.is_some(),
        duration: Duration::ZERO,
        log: Log::default(),
        case,
        cached,
        access: Access::default(),
    };
    let path = new_record_path(session)?;
    save(&path, &record)?;
    if cached.is_some() {
        println!("cachew: passed before with the same code");
        return Ok(ExitCode::SUCCESS);
    }
    let start = Instant::now();
    let (status, access) = watch(settings, command, |mut command| {
        command.status().context("failed to run the test")
    })?;
    record.access = access;
    if status.code().is_none() {
        eprintln!("test process ended abnormally: {status}");
    }
    record.success = status.success();
    record.duration = start.elapsed();
    save(&path, &record)?;
    Ok(exec::exit_code(status))
}

/// The names sort by time, which gives the order of targets and of attempts at a test.
fn new_record_path(session: &Path) -> anyhow::Result<PathBuf> {
    let time = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_nanos();
    let name = format!("{time:039}-{}.json", std::process::id());
    Ok(records_path(session).join(name))
}

/// Replaces the file as a whole, because this process can be killed at any time.
fn save(path: &Path, record: &Record) -> anyhow::Result<()> {
    let temp = path.with_extension("tmp");
    fs::write(&temp, serde_json::to_vec(record)?)?;
    fs::rename(temp, path)?;
    Ok(())
}
