//! Connects an installed app to the system and disconnects it again: shims, Start menu
//! shortcuts, persisted data, PATH and environment variables, PowerShell modules.
//!
//! Everything is derived from the installed manifest, which is stored with the app and never
//! changes after install, so unlinking removes exactly what linking created. That works for
//! apps installed by Scoop too.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};

use crate::env;
use crate::extract::merge_into;
use crate::installed::Installed;
use crate::layout::Layout;
use crate::manifest::{Arch, Bin, Manifest};
use crate::output;
use crate::sys;

/// The app being linked.
pub struct App<'a> {
    pub layout: &'a Layout,
    pub name: &'a str,
    pub manifest: &'a Manifest,
    pub arch: Arch,
    /// `apps\<app>\current`
    pub dir: &'a Path,
}

impl App<'_> {
    fn persist_dir(&self) -> PathBuf {
        self.layout.persist(self.name)
    }

    /// Replaces `$dir`, `$persist_dir` and friends, longest names first (like Scoop's `substitute`).
    #[must_use]
    pub fn substitute(&self, text: &str) -> String {
        static ENV_VAR: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"\$env:(\w+)").expect("valid regex"));
        let dir = self.dir.display().to_string();
        let persist = self.persist_dir().display().to_string();
        let root = self.layout.root.display().to_string();
        let out = text
            .replace("$original_dir", &dir)
            .replace("$persist_dir", &persist)
            .replace("$scoopdir", &root)
            .replace("$version", &self.manifest.version)
            .replace("$global", "False")
            .replace("$dir", &dir)
            .replace("$app", self.name);
        ENV_VAR
            .replace_all(&out, |c: &regex::Captures| {
                std::env::var(&c[1]).unwrap_or_default()
            })
            .into_owned()
    }

    /// Creates shims, shortcuts, persisted data links, PowerShell module and environment.
    pub fn link(&self) -> Result<()> {
        let fields = self.manifest.fields(self.arch);
        self.persist()?;
        let bins = fields.bins()?;
        if !bins.is_empty() {
            let shims = self.layout.shims();
            std::fs::create_dir_all(&shims)?;
            env::add_path(&[shims.display().to_string()], false)?;
            let mut launcher_cache = LauncherCache::default();
            for bin in &bins {
                self.create_shim_cached(bin, &mut launcher_cache)?;
            }
        }
        self.shortcuts(true)?;
        self.psmodule(true)?;
        let path_dirs = self.path_dirs()?;
        if !path_dirs.is_empty() {
            env::add_path(&path_dirs, true)?;
        }
        for (name, value) in &fields.env_set {
            let value = self.substitute(value);
            output::detail(format!("setting {name}={value}"));
            env::set(name, Some(&value))?;
        }
        Ok(())
    }

    /// Undoes [`App::link`]. Keeps going past failures and reports the first one.
    pub fn unlink(&self) -> Result<()> {
        let fields = self.manifest.fields(self.arch);
        let mut first_error = None;
        let mut note = |result: Result<()>| {
            if let Err(err) = result {
                output::warn(format!("{err:#}"));
                first_error.get_or_insert(err);
            }
        };
        if let Ok(bins) = fields.bins() {
            for bin in bins {
                note(remove_shim(
                    self.layout,
                    &bin.name.to_lowercase(),
                    &self.layout.app(self.name),
                ));
            }
        }
        note(self.shortcuts(false));
        note(self.psmodule(false));
        note(
            self.path_dirs()
                .and_then(|dirs| env::remove_path(&dirs).map(|_| ())),
        );
        for name in fields.env_set.keys() {
            note(env::set(name, None));
        }
        note(self.unpersist());
        first_error.map_or(Ok(()), Err)
    }

    fn path_dirs(&self) -> Result<Vec<String>> {
        let fields = self.manifest.fields(self.arch);
        Ok(fields
            .env_add_path()?
            .iter()
            .map(|p| {
                self.dir
                    .join(p)
                    .display()
                    .to_string()
                    .trim_end_matches(['\\', '.'])
                    .to_owned()
            })
            .collect())
    }

    fn create_shim(&self, bin: &Bin) -> Result<()> {
        let shims = self.layout.shims();
        std::fs::create_dir_all(&shims)?;
        env::add_path(&[shims.display().to_string()], false)?;
        let mut launcher_cache = LauncherCache::default();
        self.create_shim_cached(bin, &mut launcher_cache)
    }

    fn create_shim_cached(&self, bin: &Bin, launcher_cache: &mut LauncherCache) -> Result<()> {
        let target = self.dir.join(&bin.target);
        let target = if target.is_file() {
            target
        } else if Path::new(&bin.target).is_absolute() && Path::new(&bin.target).is_file() {
            PathBuf::from(&bin.target)
        } else {
            bail!(
                "can't shim '{}': {} doesn't exist",
                bin.name,
                target.display()
            );
        };
        let args = bin.args.as_deref().map(|a| self.substitute(a));
        write_shim(
            self.layout,
            &bin.name.to_lowercase(),
            &target,
            args.as_deref(),
            launcher_cache,
        )
    }

    fn shortcuts(&self, create: bool) -> Result<()> {
        let folder = shortcut_folder()?;
        for shortcut in self.manifest.fields(self.arch).shortcuts()? {
            let link = folder.join(format!("{}.lnk", shortcut.name));
            if !create {
                if link.exists() {
                    std::fs::remove_file(&link)?;
                    remove_empty_parents(&link, &folder);
                }
                continue;
            }
            let target = self.dir.join(&shortcut.target);
            if !target.exists() {
                output::warn(format!(
                    "skipping shortcut '{}': {} doesn't exist",
                    shortcut.name,
                    target.display()
                ));
                continue;
            }
            let icon = shortcut
                .icon
                .map(|i| self.dir.join(i))
                .filter(|i| i.exists());
            let args = shortcut.args.map(|a| self.substitute(&a));
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent)?;
            }
            sys::create_shortcut(&link, &target, args.as_deref(), icon.as_deref())
                .with_context(|| format!("can't create shortcut {}", link.display()))?;
        }
        Ok(())
    }

    fn psmodule(&self, create: bool) -> Result<()> {
        let Some(module) = &self.manifest.psmodule else {
            return Ok(());
        };
        crate::manifest::validate_name(&module.name)?;
        let modules = self.layout.modules();
        let link = modules.join(&module.name);
        if link.exists() || junction::exists(&link).unwrap_or(false) {
            remove_link(&link)?;
        }
        if create {
            std::fs::create_dir_all(&modules)?;
            ensure_in_psmodulepath(&modules)?;
            junction::create(self.dir, &link)
                .with_context(|| format!("can't link {}", link.display()))?;
        }
        Ok(())
    }

    /// Scoop's `persist_data`: data moves to `persist\<app>` and is linked back into the app,
    /// so it survives updates and reinstalls.
    fn persist(&self) -> Result<()> {
        let entries = self.manifest.persist()?;
        if entries.is_empty() {
            return Ok(());
        }
        let persist_dir = self.persist_dir();
        std::fs::create_dir_all(&persist_dir)?;
        for entry in entries {
            let source = self.dir.join(&entry.source);
            let target = persist_dir.join(&entry.target);
            // Already linked (e.g. a partial relink): nothing to move or replace.
            if target.exists()
                && ((target.is_dir() && junction::exists(&source).unwrap_or(false))
                    || (target.is_file()
                        && source.is_file()
                        && is_linked(&source, &target).unwrap_or(false)))
            {
                continue;
            }
            if target.exists() {
                if source.exists() {
                    let original = PathBuf::from(format!("{}.original", source.display()));
                    remove_any(&original)?;
                    std::fs::rename(&source, &original)?;
                }
            } else if source.exists() {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                move_any(&source, &target)?;
            } else {
                // Neither exists: Scoop can't know whether a file or folder is meant; a folder it is.
                std::fs::create_dir_all(&target)?;
            }
            if let Some(parent) = source.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if target.is_dir() {
                junction::create(&target, &source).with_context(|| {
                    format!("can't link {} to {}", source.display(), target.display())
                })?;
            } else {
                std::fs::hard_link(&target, &source).with_context(|| {
                    format!("can't link {} to {}", source.display(), target.display())
                })?;
            }
        }
        Ok(())
    }

    /// Undoes [`App::persist`]. A persisted file is linked into the app as a hard link, which
    /// breaks when the app saves by writing a new file and renaming it over the old one: its
    /// changes then live only in the app's copy. That copy is saved to `persist` first, if it is
    /// the newer one, so the changes aren't lost with the app's folder.
    fn unpersist(&self) -> Result<()> {
        let persist_dir = self.persist_dir();
        for entry in self.manifest.persist()? {
            let source = self.dir.join(&entry.source);
            let target = persist_dir.join(&entry.target);
            if junction::exists(&source).unwrap_or(false) {
                remove_link(&source)?;
            } else if source.is_file() {
                if !is_linked(&source, &target)? {
                    keep_newer_file(&source, &target)?;
                }
                // A hard link: removing this name leaves the persisted file alone.
                std::fs::remove_file(&source)?;
            } else if source.is_dir() {
                // A real folder where the junction was: the app replaced it.
                keep_newer_files(&source, &target)?;
            }
        }
        Ok(())
    }
}

/// Persisted paths of an installed app that are no longer linked to their copy in `persist`:
/// the app replaced the link with a file or folder of its own.
#[must_use]
pub fn unlinked_persist(layout: &Layout, app: &Installed) -> Vec<PathBuf> {
    let persist_dir = layout.persist(&app.name);
    app.manifest
        .persist()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| {
            let source = app.dir.join(&entry.source);
            let target = persist_dir.join(&entry.target);
            let unlinked = if source.is_file() {
                !is_linked(&source, &target).unwrap_or(true)
            } else {
                // `exists` fails on a folder that isn't a reparse point at all.
                source.is_dir() && !junction::exists(&source).unwrap_or(false) && target.is_dir()
            };
            unlinked.then_some(source)
        })
        .collect()
}

/// Whether the app's file `source` is still a hard link of the persisted `target`.
fn is_linked(source: &Path, target: &Path) -> Result<bool> {
    if !target.is_file() {
        return Ok(false);
    }
    sys::same_file(source, target)
        .with_context(|| format!("can't compare {} with its persisted copy", source.display()))
}

/// Copies `source` over `target` if `target` is missing or older.
fn keep_newer_file(source: &Path, target: &Path) -> Result<()> {
    let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if target.exists() && modified(source) <= modified(target) {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(source, target).with_context(|| {
        format!(
            "can't save {} to {}",
            source.display(),
            Layout::friendly(target)
        )
    })?;
    output::info(format!(
        "Saved changes to {} that weren't persisted (the app had replaced the link)",
        source.display()
    ));
    Ok(())
}

/// [`keep_newer_file`] for every file in the folder `source`, into `target`.
fn keep_newer_files(source: &Path, target: &Path) -> Result<()> {
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let (from, to) = (entry.path(), target.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() && !junction::exists(&from).unwrap_or(false) {
            keep_newer_files(&from, &to)?;
        } else if kind.is_file() {
            keep_newer_file(&from, &to)?;
        }
    }
    Ok(())
}

/// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Scoop Apps`, shared with Scoop.
pub fn shortcut_folder() -> Result<PathBuf> {
    let appdata = std::env::var_os("APPDATA").context("APPDATA is not set")?;
    Ok(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Scoop Apps"))
}

/// A shim launcher shipped next to gelato.exe (`gelato-shim.exe` or `gelato-shim-gui.exe`).
fn shim_exe(gui: bool) -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let name = if gui {
        "gelato-shim-gui.exe"
    } else {
        "gelato-shim.exe"
    };
    let shim = exe.with_file_name(name);
    if shim.is_file() {
        Ok(shim)
    } else {
        bail!("{name} is missing next to {}", exe.display())
    }
}

#[derive(Default)]
struct LauncherCache {
    console: Option<Vec<u8>>,
    gui: Option<Vec<u8>>,
}

impl LauncherCache {
    fn get(&mut self, gui: bool) -> Result<&[u8]> {
        let slot = if gui {
            &mut self.gui
        } else {
            &mut self.console
        };
        if let Some(bytes) = slot {
            return Ok(bytes);
        }
        let bytes = std::fs::read(shim_exe(gui)?)?;
        Ok(slot.insert(bytes))
    }
}

/// Writes `bytes` to `exe`, skipping unchanged files and renaming a running executable aside
/// to `<exe>.old` first when Windows refuses an in-place overwrite.
pub fn write_exe_replacing(exe: &Path, bytes: &[u8]) -> Result<bool> {
    let aside = PathBuf::from(format!("{}.old", exe.display()));
    let _ = std::fs::remove_file(&aside);
    if std::fs::read(exe).is_ok_and(|current| current == bytes) {
        return Ok(false);
    }
    if std::fs::write(exe, bytes).is_err() {
        std::fs::rename(exe, &aside)
            .and_then(|()| std::fs::write(exe, bytes))
            .with_context(|| format!("can't write {}", exe.display()))?;
    }
    Ok(true)
}

/// Rewrites every program shim (an `.exe` next to a `.shim` file) with the launchers in
/// `launcher_dir`, so a fixed launcher reaches the shims made before. Each keeps the subsystem
/// its target needs. A shim that is running is renamed aside first (Windows allows that for a
/// running program); those leftovers go with the next refresh. Returns how many changed.
pub fn refresh_shims(layout: &Layout, launcher_dir: &Path) -> Result<usize> {
    let console = std::fs::read(launcher_dir.join("gelato-shim.exe")).with_context(|| {
        format!(
            "can't read {}",
            launcher_dir.join("gelato-shim.exe").display()
        )
    })?;
    let gui = std::fs::read(launcher_dir.join("gelato-shim-gui.exe")).with_context(|| {
        format!(
            "can't read {}",
            launcher_dir.join("gelato-shim-gui.exe").display()
        )
    })?;
    let Ok(entries) = std::fs::read_dir(layout.shims()) else {
        return Ok(0);
    };
    let mut refreshed = 0;
    for entry in entries {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.to_ascii_lowercase().ends_with(".exe.old") {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let shim_file = path.with_extension("shim");
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            || !shim_file.is_file()
        {
            continue;
        }
        let gui_target = shim_target(&shim_file).map_or_else(|| is_gui(&path), |t| is_gui(&t));
        let wanted = if gui_target { &gui } else { &console };
        if write_exe_replacing(&path, wanted)? {
            refreshed += 1;
        }
    }
    Ok(refreshed)
}

/// Writes `exe` (and the `.shim` next to it) to run `target` with `args` without a console
/// window, using the pre-built GUI launcher (`gelato-shim-gui.exe`), which starts console
/// programs with `CREATE_NO_WINDOW`.
pub fn write_hidden_launcher(exe: &Path, target: &Path, args: &str) -> Result<()> {
    let launcher = std::fs::read(shim_exe(true)?)?;
    if let Some(dir) = exe.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_exe_replacing(exe, &launcher)?;
    std::fs::write(
        exe.with_extension("shim"),
        format!("path = \"{}\"\r\nargs = {args}\r\n", target.display()),
    )?;
    Ok(())
}

/// Refreshes the GUI launcher binary at `exe` (if it exists) from `launcher_dir`.
pub fn refresh_hidden_launcher(exe: &Path, launcher_dir: &Path) -> Result<()> {
    if !exe.is_file() {
        return Ok(());
    }
    let gui = std::fs::read(launcher_dir.join("gelato-shim-gui.exe")).with_context(|| {
        format!(
            "can't read {}",
            launcher_dir.join("gelato-shim-gui.exe").display()
        )
    })?;
    write_exe_replacing(exe, &gui)?;
    Ok(())
}

/// Creates a shim in Scoop's formats, making sure the shims folder is on PATH.
pub fn create_shim(layout: &Layout, name: &str, target: &Path, args: Option<&str>) -> Result<()> {
    let shims = layout.shims();
    std::fs::create_dir_all(&shims)?;
    env::add_path(&[shims.display().to_string()], false)?;
    let mut launcher_cache = LauncherCache::default();
    write_shim(layout, name, target, args, &mut launcher_cache)
}

fn write_shim(
    layout: &Layout,
    name: &str,
    target: &Path,
    args: Option<&str>,
    launcher_cache: &mut LauncherCache,
) -> Result<()> {
    let shims = layout.shims();
    let base = shims.join(name);
    let path = target.display().to_string();
    let args = args.unwrap_or_default();
    let ext = target
        .extension()
        .map_or_default(|e| e.to_string_lossy().to_ascii_lowercase());
    output::detail(format!("shim {name} -> {path}"));
    let with_ext = |e: &str| PathBuf::from(format!("{}.{e}", base.display()));

    match ext.as_str() {
        "exe" | "com" => {
            remove_stale_shims(&base, &["cmd", "ps1", ""])?;
            let exe = with_ext("exe");
            let bytes = launcher_cache.get(is_gui(target))?;
            write_exe_replacing(&exe, bytes)?;
            let mut text = format!("path = \"{path}\"\r\n");
            if !args.is_empty() {
                let _ = write!(text, "args = {args}\r\n");
            }
            std::fs::write(with_ext("shim"), text)?;
        }
        "bat" | "cmd" => {
            remove_stale_shims(&base, &["exe", "shim", "ps1"])?;
            std::fs::write(
                with_ext("cmd"),
                format!("@rem {path}\r\n@\"{path}\" {args} %*"),
            )?;
            std::fs::write(
                &base,
                format!(
                    "#!/bin/sh\n# {path}\nMSYS2_ARG_CONV_EXCL=/C cmd.exe /C \"{path}\" {args} \"$@\""
                ),
            )?;
        }
        "ps1" => {
            remove_stale_shims(&base, &["exe", "shim"])?;
            std::fs::write(
                with_ext("ps1"),
                format!(
                    "# {path}\r\n$path = \"{path}\"\r\nif ($MyInvocation.ExpectingInput) {{ $input | & $path {args} @args }} else {{ & $path {args} @args }}\r\nexit $LASTEXITCODE"
                ),
            )?;
            std::fs::write(
                with_ext("cmd"),
                format!(
                    "@rem {path}\r\n@echo off\r\nwhere /q pwsh.exe\r\nif %errorlevel% equ 0 (\r\n    pwsh -noprofile -ex unrestricted -file \"{path}\" {args} %*\r\n) else (\r\n    powershell -noprofile -ex unrestricted -file \"{path}\" {args} %*\r\n)"
                ),
            )?;
            std::fs::write(
                &base,
                format!(
                    "#!/bin/sh\n# {path}\nif command -v pwsh.exe > /dev/null 2>&1; then\n    pwsh.exe -noprofile -ex unrestricted -file \"{path}\" {args} \"$@\"\nelse\n    powershell.exe -noprofile -ex unrestricted -file \"{path}\" {args} \"$@\"\nfi"
                ),
            )?;
        }
        "jar" => {
            remove_stale_shims(&base, &["exe", "shim", "ps1"])?;
            let dir = target.parent().map_or_default(|d| d.display().to_string());
            std::fs::write(
                with_ext("cmd"),
                format!("@rem {path}\r\n@pushd {dir}\r\n@java -jar \"{path}\" {args} %*\r\n@popd"),
            )?;
            std::fs::write(
                &base,
                format!("#!/bin/sh\n# {path}\njava.exe -jar \"{path}\" {args} \"$@\""),
            )?;
        }
        "py" => {
            remove_stale_shims(&base, &["exe", "shim", "ps1"])?;
            std::fs::write(
                with_ext("cmd"),
                format!("@rem {path}\r\n@python \"{path}\" {args} %*"),
            )?;
            std::fs::write(
                &base,
                format!("#!/bin/sh\n# {path}\npython.exe \"{path}\" {args} \"$@\""),
            )?;
        }
        _ => {
            remove_stale_shims(&base, &["exe", "shim", "ps1"])?;
            std::fs::write(
                with_ext("cmd"),
                format!("@rem {path}\r\n@bash \"{path}\" {args} %*"),
            )?;
            std::fs::write(
                &base,
                format!("#!/bin/sh\n# {path}\n\"{path}\" {args} \"$@\""),
            )?;
        }
    }
    Ok(())
}

fn remove_stale_shims(base: &Path, exts: &[&str]) -> Result<()> {
    for ext in exts {
        let file = if ext.is_empty() {
            base.to_path_buf()
        } else {
            PathBuf::from(format!("{}.{ext}", base.display()))
        };
        remove_file_if_exists(&file)?;
    }
    Ok(())
}

/// Removes shim `name` if it points into `owner` (another app may have taken the name over).
pub fn remove_shim(layout: &Layout, name: &str, owner: &Path) -> Result<()> {
    let shims = layout.shims();
    let base = shims.join(name);
    let is_owned = |file: &Path| shim_target(file).is_some_and(|t| is_within(&t, owner));
    let shim_file = PathBuf::from(format!("{}.shim", base.display()));
    if is_owned(&shim_file) {
        remove_file_if_exists(&shim_file)?;
        remove_file_if_exists(&PathBuf::from(format!("{}.exe", base.display())))?;
    }
    for ext in ["cmd", "ps1", ""] {
        let file = if ext.is_empty() {
            base.clone()
        } else {
            PathBuf::from(format!("{}.{ext}", base.display()))
        };
        if is_owned(&file) {
            remove_file_if_exists(&file)?;
        }
    }
    Ok(())
}

/// The installed apps whose manifests provide command `name`, in name order.
pub fn providers(layout: &Layout, name: &str) -> Result<Vec<Installed>> {
    Ok(Installed::all(layout)?
        .into_iter()
        .filter(|app| provided_bin(app, name).is_some())
        .collect())
}

/// The first installed app in `apps` whose manifest provides command `name`.
#[must_use]
pub fn first_provider<'a>(apps: &'a [Installed], name: &str) -> Option<&'a Installed> {
    apps.iter().find(|app| provided_bin(app, name).is_some())
}

/// Points shim `name` at `app`'s command. Returns the command's path within the app.
pub fn shim_provider(layout: &Layout, app: &Installed, name: &str) -> Result<String> {
    let bin = provided_bin(app, name).context("the app no longer provides it")?;
    let linked = App {
        layout,
        name: &app.name,
        manifest: &app.manifest,
        arch: app.info.arch().unwrap_or_else(Arch::system),
        dir: &app.dir,
    };
    linked.create_shim(&bin)?;
    Ok(bin.target)
}

fn provided_bin(app: &Installed, name: &str) -> Option<Bin> {
    let arch = app.info.arch().unwrap_or_else(Arch::system);
    app.manifest
        .fields(arch)
        .bins()
        .ok()?
        .into_iter()
        .find(|b| b.name.eq_ignore_ascii_case(name))
}

/// Whether any shim file named `name` exists.
#[must_use]
pub fn shim_exists(layout: &Layout, name: &str) -> bool {
    let base = layout.shims().join(name);
    ["shim", "cmd", "ps1"]
        .iter()
        .any(|ext| PathBuf::from(format!("{}.{ext}", base.display())).is_file())
}

/// The program a shim file points to: the `path` of a `.shim`, the `@rem`/`#` comment of the
/// scripts.
#[must_use]
pub fn shim_target(file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    text.lines().find_map(|line| {
        let line = line.trim();
        let target = if let Some(rest) = line.strip_prefix("path =") {
            rest.trim().trim_matches('"')
        } else if let Some(rest) = line.strip_prefix("@rem ") {
            rest.trim()
        } else {
            line.strip_prefix("# ")
                .filter(|r| r.contains(":\\"))?
                .trim()
        };
        Some(PathBuf::from(target))
    })
}

#[must_use]
pub fn is_within(path: &Path, dir: &Path) -> bool {
    let dir = format!("{}\\", dir.display().to_string().trim_end_matches('\\')).to_lowercase();
    path.display().to_string().to_lowercase().starts_with(&dir)
}

/// PE header offsets: `e_lfanew` at 0x3C, subsystem 0x5C bytes into the NT headers.
fn subsystem_offset(pe: &[u8]) -> Option<usize> {
    let lfanew = u32::from_le_bytes(pe.get(0x3c..0x40)?.try_into().ok()?) as usize;
    (pe.get(lfanew..lfanew + 4)? == b"PE\0\0").then_some(lfanew + 0x5c)
}

fn is_gui(target: &Path) -> bool {
    use std::io::Read;
    let mut head = vec![0; 4096];
    let Ok(n) = std::fs::File::open(target).and_then(|mut f| f.read(&mut head)) else {
        return false;
    };
    head.truncate(n);
    subsystem_offset(&head).and_then(|o| head.get(o..o + 2)) == Some(&[2, 0])
}

fn ensure_in_psmodulepath(modules: &Path) -> Result<()> {
    let dir = modules.display().to_string();
    // Read and change under one hold of the lock, or another app's change could be lost.
    let _lock = env::lock()?;
    let current = env::get("PSModulePath")?.unwrap_or_else(|| {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        format!(r"{home}\Documents\WindowsPowerShell\Modules")
    });
    if !current
        .to_lowercase()
        .split(';')
        .any(|p| p == dir.to_lowercase())
    {
        env::set("PSModulePath", Some(&format!("{dir};{current}")))?;
    }
    Ok(())
}

/// Removes a junction (not what it points to).
fn remove_link(path: &Path) -> Result<()> {
    std::fs::remove_dir(path)
        .or_else(|_| std::fs::remove_file(path))
        .with_context(|| format!("can't remove link {}", path.display()))
}

fn remove_any(path: &Path) -> Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

fn move_any(from: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if from.is_dir() {
        merge_into(from, to)?;
        std::fs::remove_dir_all(from)?;
    } else {
        std::fs::copy(from, to)?;
        std::fs::remove_file(from)?;
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("can't remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn remove_empty_parents(file: &Path, stop: &Path) {
    let mut dir = file.parent();
    while let Some(d) = dir {
        if d == stop || std::fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn junctions_are_not_followed_when_deleting() {
        // The safety of every app removal rests on this: persisted data is linked into the
        // app directory, which then gets deleted recursively.
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("persist");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("settings.ini"), "keep me").unwrap();
        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        junction::create(&data, app.join("data")).unwrap();
        std::fs::hard_link(data.join("settings.ini"), app.join("settings.ini")).unwrap();

        std::fs::remove_dir_all(&app).unwrap();
        assert_eq!(
            std::fs::read_to_string(data.join("settings.ini")).unwrap(),
            "keep me"
        );
    }

    #[test]
    fn reads_shim_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let shim = tmp.path().join("x.shim");
        std::fs::write(
            &shim,
            "path = \"C:\\s\\apps\\x\\current\\x.exe\"\r\nargs = -v",
        )
        .unwrap();
        assert_eq!(
            shim_target(&shim).unwrap(),
            Path::new("C:\\s\\apps\\x\\current\\x.exe")
        );
        assert!(is_within(
            &shim_target(&shim).unwrap(),
            Path::new("C:\\S\\apps\\x")
        ));
        assert!(!is_within(
            &shim_target(&shim).unwrap(),
            Path::new("C:\\s\\apps\\xy")
        ));
        let cmd = tmp.path().join("y.cmd");
        std::fs::write(&cmd, "@rem C:\\s\\apps\\y\\current\\y.bat\r\n@\"...\"").unwrap();
        assert_eq!(
            shim_target(&cmd).unwrap(),
            Path::new("C:\\s\\apps\\y\\current\\y.bat")
        );
    }

    #[test]
    fn substitutes_variables() {
        let layout = Layout {
            root: "C:\\s".into(),
            cache: "C:\\s\\cache".into(),
        };
        let manifest = Manifest::from_json(r#"{"version":"1.2"}"#).unwrap();
        let dir = layout.current("x");
        let app = App {
            layout: &layout,
            name: "x",
            manifest: &manifest,
            arch: Arch::X64,
            dir: &dir,
        };
        assert_eq!(
            app.substitute("$dir\\bin;$persist_dir;$version;$original_dir"),
            "C:\\s\\apps\\x\\current\\bin;C:\\s\\persist\\x;1.2;C:\\s\\apps\\x\\current"
        );
    }

    #[test]
    fn detects_pe_subsystem_and_replaces_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let mut pe = vec![0u8; 0x200];
        pe[0x3c] = 0x80;
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x80 + 0x5c] = 3;
        let console = tmp.path().join("c.exe");
        std::fs::write(&console, &pe).unwrap();
        assert!(!is_gui(&console));
        pe[0x80 + 0x5c] = 2;
        assert!(write_exe_replacing(&console, &pe).unwrap());
        assert!(is_gui(&console));
        assert!(!write_exe_replacing(&console, &pe).unwrap());
    }
}
