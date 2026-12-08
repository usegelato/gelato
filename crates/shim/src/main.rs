//! A shim: `<name>.exe` next to `<name>.shim` runs the program the `.shim` file names.
//!
//! Reads Scoop's format (`path = "C:\..."` and an optional `args = ...` line) and passes its
//! own command line through untouched, so quoting survives. Stdio is inherited, Ctrl+C goes
//! to the program, the program ends if the shim is killed, and its exit code becomes the shim's.

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode};

// `.cargo/config.toml` links the C runtime statically. Without it the exe needs
// VCRUNTIME140.dll, which Windows doesn't ship, and fails to start (STATUS_DLL_NOT_FOUND).
#[cfg(target_env = "msvc")]
const _: () = assert!(
    cfg!(target_feature = "crt-static"),
    "build with +crt-static"
);

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("shim: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let exe = std::env::current_exe().map_err(|e| format!("can't find own path: {e}"))?;
    let shim_file = exe.with_extension("shim");
    let text = std::fs::read_to_string(&shim_file)
        .map_err(|e| format!("can't read {}: {e}", shim_file.display()))?;
    let (target, args) =
        parse(&text).ok_or_else(|| format!("{} has no path", shim_file.display()))?;

    let mut command = Command::new(&target);
    if let Some(args) = args {
        command.raw_arg(args);
    }
    let command_line = command_line();
    let passed = arguments(&command_line);
    if !passed.is_empty() {
        command.raw_arg(passed);
    }
    // A shim marked as a GUI program has no console. Its target is normally a GUI program too
    // (the flag doesn't apply to those), except for gelato's scheduled updates: a console
    // program started from it would open a console window.
    if is_gui(&exe) {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    ignore_ctrl_c();
    let mut child = command
        .spawn()
        .map_err(|e| format!("can't run {}: {e}", target.display()))?;
    end_with_shim(&child);
    let status = child
        .wait()
        .map_err(|e| format!("can't wait for {}: {e}", target.display()))?;
    // Exit codes are 32-bit on Windows; ExitCode only takes a u8, so exit directly.
    std::process::exit(status.code().unwrap_or(1));
}

/// Parses `path = "..."` and `args = ...` lines.
fn parse(text: &str) -> Option<(PathBuf, Option<&str>)> {
    let mut path = None;
    let mut args = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "path" => path = Some(PathBuf::from(value.trim_matches('"'))),
            "args" if !value.is_empty() => args = Some(value),
            _ => {}
        }
    }
    path.map(|p| (p, args))
}

/// Whether the PE file at `path` is a Windows GUI program (subsystem 2).
fn is_gui(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 1024];
    let Ok(n) = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) else {
        return false;
    };
    let head = &head[..n];
    let Some(lfanew) = head
        .get(0x3c..0x40)
        .and_then(|b| b.try_into().ok())
        .map(|b| u32::from_le_bytes(b) as usize)
    else {
        return false;
    };
    head.get(lfanew..lfanew + 4) == Some(b"PE\0\0")
        && head.get(lfanew + 0x5c..lfanew + 0x5e) == Some(&[2, 0])
}

/// The raw command line after the program name, as Windows parses it.
fn arguments(command_line: &str) -> &str {
    let rest = if let Some(quoted) = command_line.strip_prefix('"') {
        quoted.split_once('"').map_or("", |(_, rest)| rest)
    } else {
        command_line
            .split_once([' ', '\t'])
            .map_or("", |(_, rest)| rest)
    };
    rest.trim_start_matches([' ', '\t'])
}

#[allow(unsafe_code)]
fn command_line() -> String {
    // SAFETY: GetCommandLineW returns a valid, NUL-terminated string owned by the process.
    unsafe {
        let ptr = windows_sys::Win32::System::Environment::GetCommandLineW();
        let mut len = 0;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

/// Puts the program in a job that ends it when the shim ends, so a killed shim (an editor
/// stopping a language server, a CI timeout) doesn't leave the program running on its own.
/// Processes the program starts break away from the job: a server it launches in the
/// background outlives the shim as it would outlive the program. Best effort: without the job,
/// the program still runs.
#[allow(unsafe_code)]
fn end_with_shim(child: &Child) {
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    let size = u32::try_from(size_of_val(&limits)).expect("small struct");
    // SAFETY: the limits struct is valid for the size passed and outlives the call, and the
    // child's handle is open while `child` lives. The job handle is never closed on purpose:
    // Windows closes it when the shim exits, however it exits, and that ends the program.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return;
        }
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size,
        ) != 0
        {
            AssignProcessToJobObject(job, child.as_raw_handle());
        }
    }
}

/// Ctrl+C reaches the child through the shared console; the shim just waits for it to exit.
#[allow(unsafe_code)]
fn ignore_ctrl_c() {
    // SAFETY: a null handler with TRUE makes this process ignore Ctrl+C; no pointers involved.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scoop_shim_files() {
        let (path, args) =
            parse("path = \"C:\\apps\\x\\current\\x.exe\"\r\nargs = --flag \"a b\"\r\n").unwrap();
        assert_eq!(path, PathBuf::from("C:\\apps\\x\\current\\x.exe"));
        assert_eq!(args, Some("--flag \"a b\""));
        assert_eq!(parse("path = C:\\x.exe").unwrap().1, None);
        assert!(parse("args = x").is_none());
    }

    /// The program runs normally in its job. (`tests/launch.rs` checks from outside that the job
    /// ends it with the shim. A shim that launches its program leaves through
    /// `std::process::exit`, which writes no coverage data, so this runs the function here.)
    #[test]
    fn programs_in_the_job_run_normally() {
        let mut child = Command::new(r"C:\Windows\System32\cmd.exe")
            .args(["/c", "ping -n 2 127.0.0.1 >nul & exit 7"])
            .spawn()
            .unwrap();
        end_with_shim(&child);
        assert_eq!(child.wait().unwrap().code(), Some(7));
    }

    #[test]
    fn tells_gui_programs_from_console_ones() {
        assert!(!is_gui(&std::env::current_exe().unwrap()));
        assert!(is_gui(std::path::Path::new(r"C:\Windows\explorer.exe")));
        assert!(!is_gui(std::path::Path::new(r"C:\does\not\exist.exe")));
        let dir = std::env::temp_dir().join(format!("shim-pe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("short.exe"), b"MZ").unwrap();
        assert!(!is_gui(&dir.join("short.exe")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn splits_off_the_program_name() {
        assert_eq!(arguments("\"C:\\a b\\x.exe\"  --v \"q r\""), "--v \"q r\"");
        assert_eq!(arguments("x.exe a"), "a");
        assert_eq!(arguments("x.exe"), "");
    }

    proptest::proptest! {
        /// Whatever follows the program name is passed on byte for byte.
        #[test]
        fn passes_the_rest_through(
            program in r"[A-Za-z]:\\[A-Za-z0-9 \\]{0,20}\.exe",
            rest in r"[^\x00]{0,40}",
        ) {
            let rest = rest.trim_start_matches([' ', '\t']);
            let quoted = format!("\"{program}\" {rest}");
            proptest::prop_assert_eq!(arguments(&quoted), rest);
            if !program.contains(' ') {
                let unquoted = format!("{program}\t{rest}");
                proptest::prop_assert_eq!(arguments(&unquoted), rest);
            }
        }

        /// The fields gelato writes are read back.
        #[test]
        fn reads_what_gelato_writes(
            path in r"[A-Za-z]:\\[A-Za-z0-9 ._\\-]{1,30}",
            args in r"[^\r\n]{0,30}",
        ) {
            let text = format!("path = \"{path}\"\r\nargs = {args}\r\n");
            let (parsed, parsed_args) = parse(&text).unwrap();
            proptest::prop_assert_eq!(parsed, PathBuf::from(path));
            let args = args.trim();
            proptest::prop_assert_eq!(parsed_args, (!args.is_empty()).then_some(args));
        }
    }
}
