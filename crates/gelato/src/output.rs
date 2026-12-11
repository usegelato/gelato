//! Terminal output in uv's style.
//!
//! Data (lists, paths, manifests) goes to stdout; everything else goes to stderr, so output
//! pipes cleanly. `--quiet` hides progress and status lines, never warnings or errors.
//!
//! Every stderr line goes through one `MultiProgress`, so lines printed while bars or spinners
//! are on screen appear above them instead of through them. Bars are drawn only on a terminal.

use std::fmt::Display;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use owo_colors::OwoColorize;

/// Maximum log file size before older entries are trimmed.
const MAX_LOG_BYTES: u64 = 64 * 1024;
const KEEP_LOG_BYTES: usize = 32 * 1024;

static LOG_FILE: OnceLock<Mutex<anstream::StripStream<std::fs::File>>> = OnceLock::new();

static VERBOSITY: AtomicU8 = AtomicU8::new(NORMAL);
const QUIET: u8 = 0;
const NORMAL: u8 = 1;
const VERBOSE: u8 = 2;

const TICK: Duration = Duration::from_millis(100);

/// Created on first use, after `set_verbosity`.
static BARS: LazyLock<MultiProgress> = LazyLock::new(|| {
    if quiet() {
        MultiProgress::with_draw_target(ProgressDrawTarget::hidden())
    } else {
        MultiProgress::new()
    }
});

pub fn set_verbosity(quiet: bool, verbose: bool) {
    let level = if quiet {
        QUIET
    } else if verbose {
        VERBOSE
    } else {
        NORMAL
    };
    VERBOSITY.store(level, Ordering::Relaxed);
}

static UNATTENDED: AtomicBool = AtomicBool::new(false);

/// Marks a run nobody watches (a scheduled update): its console is hidden, so nothing may ask.
pub fn set_unattended() {
    UNATTENDED.store(true, Ordering::Relaxed);
}

/// Mirrors status lines, warnings and errors (stripped of ANSI codes) to `path`, capping the
/// file size so scheduled updates leave a bounded audit trail.
pub fn log_to(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG_BYTES)
        && let Ok(bytes) = std::fs::read(path)
    {
        let start = bytes.len().saturating_sub(KEEP_LOG_BYTES);
        let cut = bytes[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(start, |i| start + i + 1);
        let _ = std::fs::write(path, &bytes[cut..]);
    }
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let mut stream = anstream::StripStream::new(file);
        let now = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(stream, "=== {now} ===");
        let _ = LOG_FILE.set(Mutex::new(stream));
    }
}

/// Whether gelato may ask the user a question: someone is at a terminal.
#[must_use]
pub fn can_ask() -> bool {
    use std::io::IsTerminal;
    !UNATTENDED.load(Ordering::Relaxed) && std::io::stdin().is_terminal()
}

#[must_use]
pub fn quiet() -> bool {
    VERBOSITY.load(Ordering::Relaxed) == QUIET
}

#[must_use]
pub fn verbose() -> bool {
    VERBOSITY.load(Ordering::Relaxed) == VERBOSE
}

/// Prints a line to stderr above any bars (and mirrors to the log file when enabled).
fn line(text: impl Display) {
    if let Some(log) = LOG_FILE.get()
        && let Ok(mut stream) = log.lock()
    {
        let _ = writeln!(stream, "{text}");
    }
    BARS.suspend(|| anstream::eprintln!("{text}"));
}

/// A plain status line.
pub fn info(message: impl Display) {
    if !quiet() {
        line(message);
    }
}

/// Extra detail shown with `--verbose`.
pub fn detail(message: impl Display) {
    if verbose() {
        line(message.dimmed());
    }
}

/// Output of a program gelato runs (manifest scripts, installers), indented under its source.
pub fn program_output(text: &str) {
    if !quiet() {
        line(format_args!("  {text}"));
    }
}

/// What a failed program printed, shown even with `--quiet` because it explains the error.
pub fn failed_program(title: &str, lines: &[String]) {
    line(format_args!("{}", format!("{title} printed:").bold()));
    for text in lines {
        line(format_args!("  {text}"));
    }
}

/// `Installed 2 apps in 1.23s`
pub fn summary(message: impl Display, elapsed: Duration) {
    if !quiet() {
        line(format_args!(
            "{message} {}",
            format!("in {}", format_duration(elapsed)).dimmed()
        ));
    }
}

pub enum Change {
    Added,
    Removed,
    Updated,
}

/// ` + git 2.47.1`, ` - foo 1.0`, ` ~ 7zip 24.08 -> 24.09`
pub fn change(kind: &Change, app: &str, detail: impl Display) {
    if quiet() {
        return;
    }
    let sign = match kind {
        Change::Added => "+".green().bold().to_string(),
        Change::Removed => "-".red().bold().to_string(),
        Change::Updated => "~".yellow().bold().to_string(),
    };
    line(format_args!(" {sign} {} {}", app.bold(), detail.dimmed()));
}

pub fn warn(message: impl Display) {
    line(format_args!(
        "{}{} {message}",
        "warning".yellow().bold(),
        ":".bold()
    ));
}

/// `hint: ...`, what to do about an error just shown; like warnings, shown even with `--quiet`.
pub fn hint(message: impl Display) {
    line(format_args!(
        "{}{} {message}",
        "hint".cyan().bold(),
        ":".bold()
    ));
}

/// `error: ...` with a `Caused by:` line per cause.
pub fn error(err: &anyhow::Error) {
    line(format_args!("{}{} {err}", "error".red().bold(), ":".bold()));
    for cause in err.chain().skip(1) {
        line(format_args!(
            "  {}{} {cause}",
            "Caused by".red().bold(),
            ":".bold()
        ));
    }
}

/// Asks a yes/no question on the terminal; anything but `y` is no. Bars pause meanwhile.
/// Apps install in parallel: one question at a time.
pub fn confirm(question: &str) -> std::io::Result<bool> {
    static ASKING: Mutex<()> = Mutex::new(());
    let _asking = ASKING.lock().unwrap_or_else(PoisonError::into_inner);
    BARS.suspend(|| {
        eprint!("{question} [y/N] ");
        std::io::stderr().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        Ok(answer.trim().eq_ignore_ascii_case("y"))
    })
}

/// A spinner with a message, for work of unknown length.
pub fn spinner(message: impl Into<String>) -> ProgressBar {
    let bar = BARS.add(ProgressBar::new_spinner());
    bar.set_style(style("{spinner:.cyan} {msg}"));
    bar.set_message(message.into());
    bar.enable_steady_tick(TICK);
    bar
}

/// A download: a spinner with the bytes so far until the size is known (`set_total`), then a bar.
pub fn download_bar(name: &str) -> ProgressBar {
    let bar = BARS.add(ProgressBar::no_length());
    bar.set_style(style("{spinner:.cyan} {msg:24!} {bytes:>10}"));
    bar.set_message(name.to_owned());
    bar.enable_steady_tick(TICK);
    bar
}

/// Switches a download bar to show progress towards `total` bytes.
pub fn set_total(bar: &ProgressBar, total: u64) {
    if bar.length() != Some(total) {
        bar.set_style(
            style("{spinner:.cyan} {msg:24!} {bar:30.cyan/dim} {bytes:>10}/{total_bytes:10} {bytes_per_sec:>12}")
                .progress_chars(BAR),
        );
        bar.set_length(total);
    }
}

/// The line that shows what's happening to one app: `⠙ git 2.47.1 extracting dl.7z`. It
/// disappears when dropped; the summary that follows says what was done.
///
/// With `--verbose`, each step's time is printed when the next one starts, and the app's total
/// when it's dropped: `git 2.47.1: extracting dl.7z 4.21s`, which shows where installs spend it.
pub struct Activity {
    bar: ProgressBar,
    counting: AtomicBool,
    label: String,
    started: Instant,
    current: Mutex<Option<(String, Instant)>>,
}

pub fn activity(label: impl Display) -> Activity {
    let label = label.to_string();
    let bar = BARS.add(ProgressBar::new_spinner());
    bar.set_style(step_style());
    bar.set_prefix(label.clone());
    bar.enable_steady_tick(TICK);
    Activity {
        bar,
        counting: AtomicBool::new(false),
        label,
        started: Instant::now(),
        current: Mutex::new(None),
    }
}

impl Activity {
    /// Shows the current step.
    pub fn step(&self, step: impl Display) {
        let step = step.to_string();
        self.finish_step(Some(step.clone()));
        if self.counting.swap(false, Ordering::Relaxed) {
            self.bar.set_style(step_style());
            self.bar.unset_length();
        }
        self.bar.set_message(step);
    }

    /// Ends the step being timed (printing its time with `--verbose`) and starts timing `next`.
    fn finish_step(&self, next: Option<String>) {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((step, since)) = current.take() {
            detail(format_args!(
                "{}: {step} {}",
                self.label,
                format_duration(since.elapsed())
            ));
        }
        *current = next.map(|step| (step, Instant::now()));
    }

    /// Shows progress through the current step's `total` items, such as files extracted.
    pub fn items(&self, done: u64, total: u64) {
        if !self.counting.swap(true, Ordering::Relaxed) {
            self.bar.set_style(
                style("{spinner:.cyan} {prefix:.bold} {msg} {bar:30.cyan/dim} {pos}/{len}")
                    .progress_chars(BAR),
            );
        }
        self.bar.set_length(total);
        self.bar.set_position(done);
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        self.finish_step(None);
        detail(format_args!(
            "{}: done in {}",
            self.label,
            format_duration(self.started.elapsed())
        ));
        self.bar.finish_and_clear();
    }
}

fn step_style() -> ProgressStyle {
    style("{spinner:.cyan} {prefix:.bold} {msg}")
}

/// A thin line: the done part in the bar's color, the rest of the track dimmed.
const BAR: &str = "──";

fn style(template: &str) -> ProgressStyle {
    ProgressStyle::with_template(template).expect("valid template")
}

/// `4.21s` or `350ms`.
#[must_use]
pub fn duration(d: Duration) -> String {
    format_duration(d)
}

fn format_duration(d: Duration) -> String {
    if d.as_secs() >= 1 {
        format!("{:.2}s", d.as_secs_f64())
    } else {
        format!("{}ms", d.as_millis())
    }
}

/// `5 minutes ago`, `3 hours ago`, `2 days ago`.
#[must_use]
pub fn ago(time: jiff::Timestamp) -> String {
    let seconds = jiff::Timestamp::now().duration_since(time).as_secs().max(0);
    let (n, unit) = match seconds {
        ..3600 => (seconds / 60, "minute"),
        3600..86_400 => (seconds / 3600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    format!(
        "{} ago",
        count(usize::try_from(n).unwrap_or(usize::MAX), unit)
    )
}

/// `1 app`, `2 apps`
#[must_use]
pub fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_ago() {
        let before = |seconds: i64| {
            jiff::Timestamp::now()
                .checked_sub(jiff::SignedDuration::from_secs(seconds))
                .unwrap()
        };
        assert_eq!(ago(before(30)), "0 minutes ago");
        assert_eq!(ago(before(120)), "2 minutes ago");
        assert_eq!(ago(before(3 * 3600 + 5)), "3 hours ago");
        assert_eq!(ago(before(86_400)), "1 day ago");
    }
}
