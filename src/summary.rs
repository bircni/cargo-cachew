use std::{env, fmt::Write as _, fs, io::Write as _, time::Duration};

/// GitHub rejects summaries above 1 MiB, and nobody reads that many lines.
const MAX_ROWS: usize = 100;
const MAX_CHANGES: usize = 10;

/// Why a task has to run.
#[derive(Clone, Debug, Default)]
pub struct Reason {
    pub text: String,
    /// The inputs that changed, if there is an earlier success to compare with.
    pub changes: Vec<String>,
}

impl Reason {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            changes: Vec::new(),
        }
    }

    /// One line that names at most three inputs.
    pub fn short(&self) -> String {
        let shown: Vec<_> = self.changes.iter().take(3).map(String::as_str).collect();
        let mut text = self.text.clone();
        if !shown.is_empty() {
            let _ = write!(text, ": {}", shown.join(", "));
        }
        let rest = self.changes.len() - shown.len();
        if rest > 0 {
            let _ = write!(text, " and {rest} more");
        }
        text
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Failed,
    /// Something else stopped the run before this was done.
    Unfinished,
    Passed,
    Cached,
}

#[derive(Debug)]
struct Row {
    label: String,
    state: State,
    /// For cached results, the time that they saved.
    duration: Duration,
    reason: Reason,
    note: String,
}

#[derive(Debug, Default)]
pub struct Summary {
    rows: Vec<Row>,
    failures: Vec<String>,
}

impl Summary {
    pub fn cached(&mut self, label: &str, saved: Duration) {
        self.rows.push(Row {
            label: label.to_owned(),
            state: State::Cached,
            duration: saved,
            reason: Reason::default(),
            note: String::new(),
        });
    }

    /// Adds a task that has to run. It counts as unfinished until `finish`.
    pub fn start(&mut self, label: &str, reason: Reason) {
        self.rows.push(Row {
            label: label.to_owned(),
            state: State::Unfinished,
            duration: Duration::ZERO,
            reason,
            note: String::new(),
        });
    }

    pub fn finish(&mut self, label: &str, state: State, duration: Duration) {
        if let Some(row) = self.started(label, State::Unfinished) {
            row.state = state;
            row.duration = duration;
        }
    }

    /// Explains why a success is not cached.
    pub fn not_cached(&mut self, label: &str, why: &str) {
        eprintln!("cachew: not caching {label}: {why}");
        if let Some(row) = self.started(label, State::Passed) {
            why.clone_into(&mut row.note);
        }
    }

    fn started(&mut self, label: &str, state: State) -> Option<&mut Row> {
        self.rows
            .iter_mut()
            .rfind(|row| row.label == label && row.state == state)
    }

    pub fn fail(&mut self, message: String) {
        self.failures.push(message);
    }

    pub const fn success(&self) -> bool {
        self.failures.is_empty()
    }

    pub fn has_cached(&self, task: &str) -> bool {
        self.rows
            .iter()
            .any(|row| row.state == State::Cached && row.label.split(' ').next() == Some(task))
    }

    fn count(&self, state: State) -> usize {
        self.rows.iter().filter(|row| row.state == state).count()
    }

    fn line(&self, dry_run: bool) -> String {
        let cached = self.count(State::Cached);
        let saved: Duration = self
            .rows
            .iter()
            .filter(|row| row.state == State::Cached)
            .map(|row| row.duration)
            .sum();
        format!(
            "{cached} cached, {} {}, {} failed, saved {:.1}s",
            self.rows.len() - cached,
            if dry_run { "to run" } else { "ran" },
            self.failures.len(),
            saved.as_secs_f64()
        )
    }

    pub fn print(&self, dry_run: bool) {
        eprintln!("cachew: {}", self.line(dry_run));
        for failure in &self.failures {
            eprintln!("  failed: {failure}");
        }
    }

    /// Adds a report to the summary page of the job, if GitHub Actions asks for one.
    pub fn write_step_summary(&self) {
        let Some(path) = env::var_os("GITHUB_STEP_SUMMARY").filter(|path| !path.is_empty()) else {
            return;
        };
        let result = fs::File::options()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(self.markdown().as_bytes()));
        if let Err(error) = result {
            eprintln!("warning: could not write the step summary: {error}");
        }
    }

    pub fn markdown(&self) -> String {
        let mut text = format!("### cachew\n\n{}\n", self.line(false));
        for failure in &self.failures {
            let _ = write!(text, "\n- Failed: {}", code(failure));
        }
        if !self.failures.is_empty() {
            text.push('\n');
        }
        let mut ran: Vec<_> = self
            .rows
            .iter()
            .filter(|row| row.state != State::Cached)
            .collect();
        ran.sort_by_key(|row| row.state);
        if !ran.is_empty() {
            text.push_str("\n| Task | Result | Time | Why it ran |\n|---|---|--:|---|\n");
        }
        for row in ran.iter().take(MAX_ROWS) {
            let result = match row.state {
                State::Failed => "❌ failed",
                State::Unfinished => "⚠️ not finished",
                State::Passed | State::Cached => "✅ passed",
            };
            let note = if row.note.is_empty() {
                String::new()
            } else {
                format!("<br>not cached: {}", escape(&row.note))
            };
            let _ = writeln!(
                text,
                "| {} | {result}{note} | {:.1}s | {} |",
                code(&row.label),
                row.duration.as_secs_f64(),
                why(&row.reason)
            );
        }
        omitted(&mut text, ran.len());

        let cached: Vec<_> = self
            .rows
            .iter()
            .filter(|row| row.state == State::Cached)
            .collect();
        if !cached.is_empty() {
            let _ = write!(
                text,
                "\n<details><summary>{} cached</summary>\n\n| Task | Time saved |\n|---|--:|\n",
                cached.len()
            );
            for row in cached.iter().take(MAX_ROWS) {
                let _ = writeln!(
                    text,
                    "| {} | {:.1}s |",
                    code(&row.label),
                    row.duration.as_secs_f64()
                );
            }
            omitted(&mut text, cached.len());
            text.push_str("\n</details>\n");
        }
        text.push('\n');
        text
    }
}

fn omitted(text: &mut String, rows: usize) {
    if let Some(rest) = rows.checked_sub(MAX_ROWS).filter(|rest| *rest > 0) {
        let _ = write!(text, "\n{rest} more are not shown.\n");
    }
}

fn why(reason: &Reason) -> String {
    let mut text = escape(&reason.text);
    let shown = reason.changes.iter().take(MAX_CHANGES);
    text.extend(shown.map(|change| format!("<br>{}", code(change))));
    let rest = reason.changes.len().saturating_sub(MAX_CHANGES);
    if rest > 0 {
        let _ = write!(text, "<br>and {rest} more");
    }
    text
}

fn code(text: &str) -> String {
    format!("<code>{}</code>", escape(text))
}

/// Keeps file names from being read as Markdown, HTML or mentions.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for char in text.chars() {
        if char.is_control() {
            escaped.push(' ');
        } else if char.is_ascii_punctuation() && !",.-/()".contains(char) {
            let _ = write!(escaped, "&#{};", u32::from(char));
        } else {
            escaped.push(char);
        }
    }
    escaped
}
