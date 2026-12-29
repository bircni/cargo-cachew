use std::{
    ffi::OsStr,
    io::{self, IsTerminal as _, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, ExitStatus, Stdio},
    sync::{Mutex, PoisonError},
    thread,
};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::workspace::cargo;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    fn write(self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Stdout => write_all(io::stdout().lock(), bytes),
            Self::Stderr => write_all(io::stderr().lock(), bytes),
        }
    }
}

fn write_all(mut out: impl Write, bytes: &[u8]) -> io::Result<()> {
    out.write_all(bytes)?;
    out.flush()
}

/// Output of a command, in the order in which it arrived.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log(pub Vec<(Stream, Vec<u8>)>);

impl Log {
    pub fn replay(&self) -> io::Result<()> {
        self.0
            .iter()
            .try_for_each(|(stream, bytes)| stream.write(bytes))
    }
}

impl Log {
    /// Everything as text without ANSI colors.
    pub fn plain_text(&self) -> String {
        let bytes: Vec<u8> = self
            .0
            .iter()
            .flat_map(|(_, bytes)| bytes)
            .copied()
            .collect();
        let text = String::from_utf8_lossy(&bytes);
        let mut parts = text.split("\u{1b}[");
        let mut plain = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            // A color code ends with the first letter.
            let end = part.find(|c: char| c.is_ascii_alphabetic());
            plain.push_str(end.and_then(|end| part.get(end + 1..)).unwrap_or_default());
        }
        plain
    }
}

pub struct Outcome {
    pub status: ExitStatus,
    pub log: Log,
    /// Standard output, if it was captured instead of shown.
    pub captured: Vec<u8>,
}

/// Finds a program like the shells of Windows do. There, tools such as `npm` are scripts, and they only
/// start with their full name.
pub fn find_program(name: &str, path: &OsStr) -> Option<PathBuf> {
    if name.contains(['/', '\\']) {
        return None;
    }
    let files = std::env::split_paths(path)
        .flat_map(|dir| ["exe", "cmd", "bat"].map(|kind| dir.join(format!("{name}.{kind}"))));
    files.into_iter().find(|file| file.is_file())
}

/// Prepares a command line; `cargo` means the Cargo that started this plugin.
pub fn command(line: &[String], dir: &Path) -> anyhow::Result<Command> {
    let (program, args) = line.split_first().context("empty command")?;
    let mut command = if program == "cargo" {
        Command::new(cargo())
    } else {
        let path = std::env::var_os("PATH").filter(|_| cfg!(windows));
        let found = path.and_then(|path| find_program(program, &path));
        Command::new(found.unwrap_or_else(|| program.into()))
    };
    command.args(args).current_dir(dir);
    if io::stderr().is_terminal() && std::env::var_os("CARGO_TERM_COLOR").is_none() {
        command.env("CARGO_TERM_COLOR", "always");
    }
    Ok(command)
}

/// The exit code to pass on. Being killed by a signal has none, and counts as a failure.
pub fn exit_code(status: ExitStatus) -> ExitCode {
    if status.success() {
        return ExitCode::SUCCESS;
    }
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    code.filter(|&code| code != 0)
        .map_or(ExitCode::FAILURE, ExitCode::from)
}

/// Runs a command while showing and recording its output. With `capture_stdout`, standard output
/// is returned separately and not shown.
pub fn run(mut process: Command, capture_stdout: bool) -> anyhow::Result<Outcome> {
    let mut child = process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to run {}", process.get_program().display()))?;
    let stdout = child.stdout.take().context("stdout is not piped")?;
    let mut stderr = child.stderr.take().context("stderr is not piped")?;

    let log = Mutex::new(Log::default());
    let captured = thread::scope(|scope| {
        let errors = scope.spawn(|| tee(&mut stderr, Stream::Stderr, &log));
        let mut stdout = stdout;
        let mut captured = Vec::new();
        let output = if capture_stdout {
            stdout.read_to_end(&mut captured).map(|_| ())
        } else {
            tee(&mut stdout, Stream::Stdout, &log)
        };
        // Close the pipe before waiting, so that a failed read cannot block the child.
        drop(stdout);
        errors
            .join()
            .map_err(|_| io::Error::other("output thread panicked"))??;
        output.map(|()| captured)
    });
    let status = child.wait()?;
    let log = log.into_inner().unwrap_or_else(PoisonError::into_inner);
    Ok(Outcome {
        status,
        log,
        captured: captured?,
    })
}

fn tee(from: &mut impl Read, stream: Stream, log: &Mutex<Log>) -> io::Result<()> {
    let mut buffer = [0; 8192];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let bytes = buffer.get(..read).unwrap_or_default();
        let mut log = log.lock().unwrap_or_else(PoisonError::into_inner);
        stream.write(bytes)?;
        match log.0.last_mut() {
            Some((last, chunk)) if *last == stream => chunk.extend_from_slice(bytes),
            _ => log.0.push((stream, bytes.to_vec())),
        }
    }
}
