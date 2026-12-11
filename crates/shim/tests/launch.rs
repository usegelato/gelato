//! The launcher as users run it: a copy named after the command, next to its `.shim` file.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// Copies the launcher to `<dir>\<name>.exe` and writes `<name>.shim` (unless `shim` is None).
fn shim(dir: &Path, name: &str, shim: Option<&str>) -> PathBuf {
    let exe = dir.join(format!("{name}.exe"));
    std::fs::copy(env!("CARGO_BIN_EXE_gelato-shim"), &exe).unwrap();
    if let Some(text) = shim {
        std::fs::write(dir.join(format!("{name}.shim")), text).unwrap();
    }
    exe
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

const CMD: &str = r"C:\Windows\System32\cmd.exe";

#[test]
fn runs_the_target_with_fixed_and_passed_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let exe = shim(
        dir.path(),
        "say",
        Some(&format!("path = \"{CMD}\"\r\nargs = /c echo fixed\r\n")),
    );
    let output = Command::new(&exe)
        .raw_arg("one \"two three\"")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "fixed one \"two three\"");

    let output = Command::new(&exe).output().unwrap();
    assert_eq!(stdout(&output), "fixed");
}

#[test]
fn passes_the_exit_code_through() {
    let dir = tempfile::tempdir().unwrap();
    let exe = shim(
        dir.path(),
        "code",
        Some(&format!("path = {CMD}\nargs = /c exit")),
    );
    for code in [0, 3, 300] {
        let status = Command::new(&exe).arg(code.to_string()).status().unwrap();
        assert_eq!(status.code(), Some(code));
    }
}

/// Whether process `pid` is running, by `tasklist`.
fn is_running(pid: &str) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
}

/// Killing the shim (as an editor stops a language server) ends the program it runs.
#[test]
fn the_program_ends_with_the_shim() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid.txt");
    let powershell = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
    let args = format!(
        "-NoProfile -Command \"$PID | Set-Content -LiteralPath '{}'; Start-Sleep 60\"",
        pid_file.display()
    );
    let exe = shim(
        dir.path(),
        "sleeper",
        Some(&format!("path = \"{powershell}\"\r\nargs = {args}\r\n")),
    );
    let mut shim = Command::new(&exe).spawn().unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    let pid = loop {
        if let Ok(pid) = std::fs::read_to_string(&pid_file)
            && !pid.trim().is_empty()
        {
            break pid.trim().to_owned();
        }
        assert!(Instant::now() < deadline, "the program never started");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(is_running(&pid));

    shim.kill().unwrap();
    shim.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_running(&pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let survived = is_running(&pid);
    if survived {
        let _ = Command::new("taskkill").args(["/F", "/PID", &pid]).output();
    }
    assert!(!survived, "the program outlived its shim");
}

#[test]
fn explains_what_is_wrong() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("missing", None, "can't read"),
        ("empty", Some("args = x"), "has no path"),
        ("gone", Some(r"path = C:\does\not\exist.exe"), "can't run"),
    ];
    for (name, text, message) in cases {
        let output = Command::new(shim(dir.path(), name, text)).output().unwrap();
        assert!(!output.status.success(), "{name}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{name}: {stderr}");
    }
}

#[test]
fn gui_launcher_has_gui_subsystem_and_runs_targets() {
    let gui_bin = Path::new(env!("CARGO_BIN_EXE_gelato-shim-gui"));
    let bytes = std::fs::read(gui_bin).unwrap();
    let lfanew = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!(&bytes[lfanew..lfanew + 4], b"PE\0\0");
    assert_eq!(&bytes[lfanew + 0x5c..lfanew + 0x5e], &[2, 0]);

    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("gui-say.exe");
    std::fs::copy(gui_bin, &exe).unwrap();
    // Missing `.shim` returns cleanly through ExitCode::FAILURE.
    let missing = Command::new(&exe).output().unwrap();
    assert!(!missing.status.success());

    std::fs::write(
        dir.path().join("gui-say.shim"),
        format!("path = \"{CMD}\"\r\nargs = /c echo quiet\r\n"),
    )
    .unwrap();
    let output = Command::new(&exe).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "quiet");
}
