//! Runs manifest scripts (`pre_install`, `installer.script`, ...) in a separate PowerShell,
//! with Scoop's variables and helper functions (see `prelude.ps1`).

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Mutex, Once, OnceLock};

use anyhow::{Context as _, Result, bail};
use sha2::{Digest, Sha256};

use crate::env;
use crate::layout::Layout;
use crate::manifest::Arch;
use crate::output;

const PRELUDE: &str = include_str!("prelude.ps1");

/// What scripts see as `$app`, `$dir`, `$version`, ...
pub struct Context<'a> {
    pub layout: &'a Layout,
    pub app: &'a str,
    pub version: &'a str,
    pub dir: &'a Path,
    pub arch: Arch,
    pub bucket: Option<&'a str>,
    /// `install`, `update` or `uninstall`, as in Scoop's `$cmd`.
    pub cmd: &'a str,
    /// The manifest text, for `$manifest`.
    pub manifest_json: &'a str,
    /// Downloaded file names, for `$fname`.
    pub file_names: &'a [String],
    /// Architecture-resolved download URLs, for `$url`.
    pub urls: &'a [String],
}

/// Runs one hook's script lines. Does nothing if there are none.
pub fn run(hook: &str, lines: &[String], cx: &Context<'_>) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let work = tempfile::Builder::new()
        .prefix("gelato-script-")
        .tempdir()?;
    let script = work.path().join("script.ps1");
    let manifest = work.path().join("manifest.json");
    let env_changed = work.path().join("env-changed");
    // A BOM makes Windows PowerShell read the file as UTF-8.
    std::fs::write(&script, format!("\u{feff}{PRELUDE}\r\n{}", wrap(lines)))?;
    std::fs::write(&manifest, cx.manifest_json)?;

    let mut command = Command::new(powershell(cx.layout));
    env::apply_to(&mut command, cx.layout);
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script)
        .env("GELATO_APP", cx.app)
        .env("GELATO_VERSION", cx.version)
        .env("GELATO_DIR", cx.dir)
        .env("GELATO_PERSIST_DIR", cx.layout.persist(cx.app))
        .env("GELATO_ARCH", cx.arch.as_str())
        .env("GELATO_BUCKET", cx.bucket.unwrap_or_default())
        .env("GELATO_CMD", cx.cmd)
        .env("GELATO_ROOT", &cx.layout.root)
        .env("GELATO_CACHE", &cx.layout.cache)
        .env("GELATO_FNAME", cx.file_names.join("|"))
        .env("GELATO_URL", cx.urls.join("|"))
        .env("GELATO_MANIFEST", &manifest)
        .env("GELATO_ENV_CHANGED_FILE", &env_changed)
        .env("GELATO_EXE", std::env::current_exe()?)
        .env("GELATO_CWD", std::env::current_dir()?);
    let status = run_showing_output(&mut command, &format!("{hook} script for {}", cx.app))
        .context("can't start PowerShell")?;
    if env_changed.is_file() {
        env::mark_changed();
    }
    if !status.success() {
        bail!("{hook} script for '{}' failed ({status})", cx.app);
    }
    Ok(())
}

/// Wraps a hook's lines so that a `break` (or `continue`) outside any loop fails the hook.
/// Manifests use `error "..."; break` to abort, e.g. when an installer needs administrator
/// rights; Scoop then stops the install. In a script run with `-File`, such a `break` would
/// only end the script, with exit code 0, and the install would seem to succeed. Inside this
/// one-pass loop the `break` leaves the loop instead, before the line that marks the end.
/// The lines are not indented, so here-strings in them still close.
fn wrap(lines: &[String]) -> String {
    format!(
        "$__gelato_finished = $false\r\n\
         do {{\r\n{}\r\n$__gelato_finished = $true\r\n}} while ($false)\r\n\
         if (-not $__gelato_finished) {{ exit 1 }}\r\n",
        lines.join("\r\n")
    )
}

/// Runs a program (a script, an installer) titled `title`, keeping its output (stdout and
/// stderr) off gelato's stdout. Like uv, the output is shown only if the program fails, or
/// live with `--verbose`. `WARN` and `ERROR` lines from the prelude's helpers always show.
pub fn run_showing_output(command: &mut Command, title: &str) -> std::io::Result<ExitStatus> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let show_live = output::verbose();
    let title_shown = Once::new();
    let held = Mutex::new(Vec::new());
    let forward = |stream: &mut dyn Read| {
        let mut reader = BufReader::new(stream);
        let mut bytes = Vec::new();
        while reader.read_until(b'\n', &mut bytes).is_ok_and(|n| n > 0) {
            let line = String::from_utf8_lossy(&bytes).trim_end().to_owned();
            bytes.clear();
            if let Some(message) = line
                .strip_prefix("WARN ")
                .or_else(|| line.strip_prefix("ERROR "))
            {
                output::warn(format!("{title}: {}", message.trim_start()));
            } else if show_live {
                title_shown.call_once(|| output::info(format!("{title}:")));
                output::program_output(&line);
            } else {
                held.lock().expect("not poisoned").push(line);
            }
        }
    };
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    std::thread::scope(|scope| {
        scope.spawn(|| forward(&mut stdout));
        forward(&mut stderr);
    });
    let status = child.wait()?;
    let held = held.into_inner().expect("not poisoned");
    if !status.success() && !held.is_empty() {
        output::failed_program(title, &held);
    }
    Ok(status)
}

/// PowerShell 7 if installed (in Scoop or on PATH), else Windows PowerShell.
#[must_use]
pub fn powershell(layout: &Layout) -> PathBuf {
    static ON_PATH: OnceLock<PathBuf> = OnceLock::new();
    let scoop_pwsh = layout.current("pwsh").join("pwsh.exe");
    if scoop_pwsh.is_file() {
        return scoop_pwsh;
    }
    ON_PATH
        .get_or_init(|| {
            std::env::var_os("PATH")
                .and_then(|path| {
                    std::env::split_paths(&path)
                        .map(|dir| dir.join("pwsh.exe"))
                        .find(|p| p.is_file())
                })
                .unwrap_or_else(|| PathBuf::from("powershell.exe"))
        })
        .clone()
}

/// A digest of all scripts, to remember which ones the user approved.
#[must_use]
pub fn digest(scripts: &str) -> String {
    crate::hash::hex(&Sha256::digest(scripts.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_see_scoop_variables() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = Layout {
            root: tmp.path().into(),
            cache: tmp.path().join("cache"),
        };
        let dir = layout.current("demo");
        std::fs::create_dir_all(&dir).unwrap();
        let cx = Context {
            layout: &layout,
            app: "demo",
            version: "1.0",
            dir: &dir,
            arch: Arch::X64,
            bucket: Some("main"),
            cmd: "install",
            manifest_json: r#"{"version":"1.0","description":"d"}"#,
            file_names: &["a.zip".to_owned()],
            urls: &["https://example.com/a.zip".to_owned()],
        };
        let lines = vec![
            r#"Set-Content "$dir\out.txt" "$app|$version|$architecture|$bucket|$fname|$url|$($manifest.description)|$(appdir $app)""#
                .to_owned(),
        ];
        run("post_install", &lines, &cx).unwrap();
        let out = std::fs::read_to_string(dir.join("out.txt")).unwrap();
        let app_dir = layout.app("demo").display().to_string();
        assert_eq!(
            out.trim(),
            format!("demo|1.0|64bit|main|a.zip|https://example.com/a.zip|d|{app_dir}")
        );
        assert!(run("pre_install", &["throw 'boom'".to_owned()], &cx).is_err());

        // `break` outside a loop aborts, as in Scoop; inside the script's own loop it doesn't.
        let lines = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(run("installer", &lines(&["error 'nope'", "break"]), &cx).is_err());
        assert!(run("installer", &lines(&["if ($true) { continue }"]), &cx).is_err());
        let inner = lines(&[
            "foreach ($i in 1..3) { if ($i -eq 2) { break } }",
            "while ($true) { break }",
        ]);
        assert!(run("installer", &inner, &cx).is_ok());
        assert!(run("installer", &lines(&["return", "throw 'unreached'"]), &cx).is_ok());
        let here = lines(&["$s = @'", "text", "'@", "Set-Content \"$dir\\here.txt\" $s"]);
        run("installer", &here, &cx).unwrap();
        let text = std::fs::read_to_string(dir.join("here.txt")).unwrap();
        assert_eq!(text.trim(), "text");

        // Helpers with one candidate are found too: PowerShell once unwrapped 7-Zip's
        // ('7zip', '7z.exe') into two strings, and looked for `apps\7\current\z`.
        let seven = layout.current("7zip");
        std::fs::create_dir_all(&seven).unwrap();
        std::fs::write(seven.join("7z.exe"), b"").unwrap();
        let lines = lines(&[r#"Set-Content "$dir\helper.txt" (Get-HelperPath -Helper 7zip)"#]);
        run("installer", &lines, &cx).unwrap();
        let found = std::fs::read_to_string(dir.join("helper.txt")).unwrap();
        assert_eq!(found.trim(), seven.join("7z.exe").display().to_string());
    }

    #[test]
    fn invoke_external_command_captures_output_and_exit_code() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = Layout {
            root: tmp.path().into(),
            cache: tmp.path().join("cache"),
        };
        let dir = layout.current("demo");
        let plugins = dir.join("$PLUGINSDIR");
        std::fs::create_dir_all(&plugins).unwrap();
        // A helper script with spaces in its name and both stdout and stderr output.
        let tool = plugins.join("my tool.cmd");
        std::fs::write(
            &tool,
            "@echo out %1\r\n@echo err-msg 1>&2\r\n@exit /b %2\r\n",
        )
        .unwrap();
        let cx = Context {
            layout: &layout,
            app: "demo",
            version: "1.0",
            dir: &dir,
            arch: Arch::X64,
            bucket: Some("main"),
            cmd: "install",
            manifest_json: r#"{"version":"1.0","description":"d"}"#,
            file_names: &["a.zip".to_owned()],
            urls: &["https://example.com/a.zip".to_owned()],
        };
        let lines = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

        // Success: merges stdout and stderr into the log file without a separate .err temp file,
        // and resolves a relative executable against PowerShell's current directory.
        let ok = lines(&[
            r#"Set-Location "$dir\`$PLUGINSDIR""#,
            r#"$res = Invoke-ExternalCommand 'my tool.cmd' @('hello world', '0') -LogPath "$dir\`$PLUGINSDIR\tool.log""#,
            "if (-not $res) { throw 'expected success' }",
            "$quiet = Invoke-ExternalCommand 'my tool.cmd' @('hello world', '0') -Quiet",
            "if (-not $quiet) { throw 'expected quiet success' }",
            "$cec = Invoke-ExternalCommand 'my tool.cmd' @('hello world', '7') -ContinueExitCodes @{ 7 = 'acceptable' } -Quiet",
            "if (-not $cec) { throw 'expected continue exit code to succeed' }",
            r#"$fail = Invoke-ExternalCommand 'my tool.cmd' @('hello world', '7') -LogPath "$dir\`$PLUGINSDIR\fail.log""#,
            "if ($fail) { throw 'expected non-zero exit to fail' }",
            "$missing = Invoke-ExternalCommand 'definitely-missing-gelato-tool.exe'",
            "if ($missing) { throw 'expected missing binary to fail' }",
        ]);
        run("pre_install", &ok, &cx).unwrap();

        let log = std::fs::read_to_string(plugins.join("tool.log")).unwrap();
        assert!(log.contains(r#"out "hello world""#), "{log}");
        assert!(log.contains("err-msg"), "{log}");
        assert!(!plugins.join("tool.log.err").exists());
        assert!(!plugins.join("fail.log.err").exists());
    }
}
