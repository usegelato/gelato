//! Background updates: the `auto_update` setting registers a Windows Scheduled Task that runs
//! `gelato update --all` daily or weekly as the current user (no administrator rights needed).
//!
//! The task starts a launcher next to gelato's folder, a copy of the shim launcher marked as a
//! GUI program, so no console window pops up. Held apps stay as they are; apps that are running,
//! need approval for their scripts or administrator rights fail on their own and are retried on
//! the next run.

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

use crate::ctx::Ctx;
use crate::output;

/// The task's name in Task Scheduler's root folder (subfolders may need administrator rights).
const TASK: &str = "gelato auto-update";
/// What the task runs (output goes to `auto-update.log`, no console opens).
const ARGS: &str = "update --all --scheduled";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    Daily,
    Weekly,
}

impl Schedule {
    /// `daily` or `weekly`; `off` (or `false`, `never`) is `None`.
    pub fn parse(value: &str) -> Result<Option<Self>> {
        Ok(match value.to_ascii_lowercase().as_str() {
            "daily" => Some(Self::Daily),
            "weekly" => Some(Self::Weekly),
            "off" | "false" | "never" => None,
            _ => bail!("auto_update is `daily`, `weekly` or `off`, not '{value}'"),
        })
    }

    fn days(self) -> u32 {
        match self {
            Self::Daily => 1,
            Self::Weekly => 7,
        }
    }
}

/// Registers the task for `schedule`, or removes it for `None`.
pub fn apply(ctx: &Ctx, schedule: Option<Schedule>) -> Result<()> {
    let launcher = launcher(ctx);
    let Some(schedule) = schedule else {
        let removed = schtasks(&["/Delete", "/TN", TASK, "/F"]);
        for file in [
            launcher.clone(),
            launcher.with_extension("shim"),
            launcher.with_extension("exe.old"),
            log_path(&ctx.layout),
        ] {
            let _ = std::fs::remove_file(file);
        }
        match removed {
            Ok(()) => output::info("Removed the scheduled update"),
            Err(err) => output::detail(format!("no scheduled update to remove: {err:#}")),
        }
        return Ok(());
    };
    let gelato = std::env::current_exe()?;
    crate::link::write_hidden_launcher(&launcher, &gelato, ARGS)?;
    // A plain file in a temporary folder: schtasks can't read a file gelato holds open.
    let dir = tempfile::Builder::new().prefix("gelato-task-").tempdir()?;
    let xml = dir.path().join("task.xml");
    std::fs::write(&xml, utf16(&task_xml(schedule, &launcher)))?;
    let file = xml.display().to_string();
    schtasks(&["/Create", "/TN", TASK, "/XML", &file, "/F"])
        .context("can't register the scheduled update")?;
    output::info(format!(
        "gelato updates your apps {} at noon, or when you next log on if the computer was off \
         (Task Scheduler: \"{TASK}\")",
        match schedule {
            Schedule::Daily => "every day",
            Schedule::Weekly => "every week",
        }
    ));
    Ok(())
}

/// `apps\gelato\auto-update.exe`, outside `current`, which belongs to gelato's own updates.
#[must_use]
pub fn launcher(ctx: &Ctx) -> PathBuf {
    ctx.layout.app("gelato").join("auto-update.exe")
}

/// `apps\gelato\auto-update.log`: audit trail of scheduled background updates.
#[must_use]
pub fn log_path(layout: &crate::layout::Layout) -> PathBuf {
    layout.app("gelato").join("auto-update.log")
}

/// Returns true if `auto-update.log` exists and its latest run recorded an error.
#[must_use]
pub fn last_run_had_error(layout: &crate::layout::Layout) -> bool {
    let Ok(text) = std::fs::read_to_string(log_path(layout)) else {
        return false;
    };
    let latest = text.rsplit("=== ").next().unwrap_or(&text);
    latest.lines().any(|line| line.starts_with("error:"))
}

/// Runs `schtasks.exe` (or the stand-in tests name in `GELATO_TEST_SCHTASKS`).
fn schtasks(args: &[&str]) -> Result<()> {
    let program = std::env::var_os("GELATO_TEST_SCHTASKS").unwrap_or_else(|| "schtasks.exe".into());
    let output = Command::new(&program)
        .args(args)
        .output()
        .context("can't run schtasks.exe")?;
    ensure!(
        output.status.success(),
        "schtasks {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// The task: starts the launcher every `schedule.days()` days at noon, from tomorrow, as soon as
/// possible when a start was missed, only with a network, and gives up after two hours.
fn task_xml(schedule: Schedule, launcher: &std::path::Path) -> String {
    let today = jiff::ZonedDateTime::now().date();
    let tomorrow = today.tomorrow().unwrap_or(today);
    let command = escape(&launcher.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Updates the apps installed with gelato (gelato config auto_update off removes this task)</Description>
  </RegistrationInfo>
  <Triggers>
    <CalendarTrigger>
      <StartBoundary>{tomorrow}T12:00:00</StartBoundary>
      <ScheduleByDay>
        <DaysInterval>{days}</DaysInterval>
      </ScheduleByDay>
    </CalendarTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>true</RunOnlyIfNetworkAvailable>
    <ExecutionTimeLimit>PT2H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
    </Exec>
  </Actions>
</Task>
"#,
        days = schedule.days()
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// UTF-16 with a byte order mark, as `schtasks /XML` reads it.
fn utf16(text: &str) -> Vec<u8> {
    std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_settings() {
        assert_eq!(Schedule::parse("Daily").unwrap(), Some(Schedule::Daily));
        assert_eq!(Schedule::parse("weekly").unwrap(), Some(Schedule::Weekly));
        assert_eq!(Schedule::parse("off").unwrap(), None);
        assert_eq!(Schedule::parse("false").unwrap(), None);
        assert!(Schedule::parse("hourly").is_err());
    }

    #[test]
    fn task_definitions_are_escaped_utf16() {
        let xml = task_xml(
            Schedule::Weekly,
            std::path::Path::new(r"C:\a&b\auto-update.exe"),
        );
        assert!(xml.contains(r"<Command>C:\a&amp;b\auto-update.exe</Command>"));
        assert!(xml.contains("<DaysInterval>7</DaysInterval>"));
        let bytes = utf16("ab");
        assert_eq!(bytes, [0xff, 0xfe, b'a', 0, b'b', 0]);
    }
}
