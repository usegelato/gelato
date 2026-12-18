//! Installing, updating and uninstalling apps.
//!
//! An install or update is a transaction on `apps\<app>`:
//!
//! ```text
//! download + verify -> extract into .new -> (update: uninstall hooks, unlink old)
//! -> rename current -> .old, .new -> current -> scripts, link -> delete .old
//! ```
//!
//! `current` is a real directory whose path never changes, so shortcuts and taskbar pins keep
//! working and no old versions pile up. Scripts always see `$dir` as that stable path. A
//! failure after the swap puts the old version back.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::ctx::Ctx;
use crate::download::{self, Request};
use crate::extract::{self, Helper};
use crate::hash::Mismatch;
use crate::installed::{
    INFO_FILE, InstallInfo, Installed, MANIFEST_FILE, PREVIOUS_FILE, Previous, read_previous,
    write_json,
};
use crate::layout::{BACKUP, Layout, STAGING};
use crate::link::{self, App};
use crate::lookup::{self, Found};
use crate::manifest::{Arch, Fields, Installer, Manifest};
use crate::output::{self, Activity, Change};
use crate::script;
use crate::{cache, sys};

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub use_cache: bool,
    pub check_hash: bool,
    pub independent: bool,
    pub arch: Option<Arch>,
}

/// One app to install or update.
pub struct Task {
    pub found: Found,
    pub arch: Arch,
    pub previous: Option<Installed>,
    /// Planned only because another planned app needs it.
    pub dependency: bool,
}

impl Task {
    fn fields(&self) -> Fields {
        self.found.manifest.fields(self.arch)
    }
}

/// Plans installing `queries` and their missing dependencies, dependencies first.
pub fn plan_install(ctx: &Ctx, queries: &[String], options: Options) -> Result<Vec<Task>> {
    let mut planner = Planner::new(ctx, options);
    for query in queries {
        let found = lookup::find(ctx, query)?;
        if let Some(mut installed) = Installed::read(&ctx.layout, &found.name)? {
            if installed.info.dependency {
                // Asked for by name: it stays when the apps that needed it go.
                installed.info.dependency = false;
                installed.save_info()?;
                output::info(format!(
                    "'{}' {} was installed as a dependency; it now stays until you uninstall it",
                    installed.name,
                    installed.version()
                ));
                continue;
            }
            output::warn(format!(
                "'{}' ({}) is already installed; use `gelato update {}` to update it",
                installed.name,
                installed.version(),
                installed.name
            ));
            continue;
        }
        planner.add(found, None, None, false)?;
    }
    Ok(planner.tasks)
}

/// Orders tasks dependencies first, each app once: apps that share a missing dependency get one
/// install of it.
pub struct Planner<'a> {
    ctx: &'a Ctx,
    options: Options,
    tasks: Vec<Task>,
    visiting: Vec<String>,
}

impl<'a> Planner<'a> {
    #[must_use]
    pub fn new(ctx: &'a Ctx, options: Options) -> Self {
        Self {
            ctx,
            options,
            tasks: Vec::new(),
            visiting: Vec::new(),
        }
    }

    /// Plans an update of an installed app (plus any dependencies it now lacks). On error, the
    /// dependencies planned before it stay planned.
    pub fn update(&mut self, previous: Installed, found: Found) -> Result<()> {
        self.add(found, Some(previous), None, false)
    }

    /// Plans installing one app with an optional per-app architecture override and dependency flag.
    pub fn install(&mut self, found: Found, arch: Option<Arch>, dependency: bool) -> Result<()> {
        self.add(found, None, arch, dependency)
    }

    #[must_use]
    pub fn into_tasks(self) -> Vec<Task> {
        self.tasks
    }

    fn add(
        &mut self,
        found: Found,
        previous: Option<Installed>,
        arch_override: Option<Arch>,
        dependency: bool,
    ) -> Result<()> {
        let key = found.name.to_ascii_lowercase();
        if let Some(existing) = self
            .tasks
            .iter_mut()
            .find(|t| t.found.name.eq_ignore_ascii_case(&key))
        {
            if !dependency {
                existing.dependency = false;
            }
            return Ok(());
        }
        ensure!(
            !self.visiting.contains(&key),
            "circular dependency on '{}'",
            found.name
        );
        // An update keeps the architecture the app was installed with.
        let requested_arch = arch_override.or(self.options.arch);
        let preferred = match previous.as_ref().and_then(|p| p.info.arch()) {
            Some(arch) if requested_arch.is_none() => arch,
            _ => self.ctx.arch(requested_arch)?,
        };
        let arch = found
            .manifest
            .supported_arch(preferred)
            .with_context(|| format!("'{}' doesn't support {preferred}", found.name))?;

        if !self.options.independent {
            // Pop even on error: the planner goes on with the next app.
            self.visiting.push(key);
            let planned = self.add_dependencies(&found.manifest, arch);
            self.visiting.pop();
            planned?;
        }
        self.tasks.push(Task {
            found,
            arch,
            previous,
            dependency,
        });
        Ok(())
    }

    fn add_dependencies(&mut self, manifest: &Manifest, arch: Arch) -> Result<()> {
        for dependency in dependencies(&self.ctx.layout, manifest, arch)? {
            let dep = lookup::find(self.ctx, &dependency)?;
            if Installed::read(&self.ctx.layout, &dep.name)?.is_none() {
                self.add(dep, None, None, true)?;
            }
        }
        Ok(())
    }
}

/// The apps an installed app needs: its `depends` and the helpers its archives and scripts use,
/// by name, lowercase.
#[must_use]
pub fn needs(app: &Installed) -> Vec<String> {
    let arch = app.info.arch().unwrap_or_else(Arch::system);
    let helpers = helpers(&app.manifest, arch).unwrap_or_default();
    helpers
        .into_iter()
        .map(str::to_owned)
        .chain(
            app.manifest
                .depends
                .iter()
                .map(|dep| lookup::Query::parse(dep).map_or_else(|_| dep.clone(), |q| q.name())),
        )
        .map(|name| name.to_ascii_lowercase())
        .collect()
}

/// `depends` plus the helper apps the manifest's archives and scripts need and that aren't
/// there yet.
pub fn dependencies(layout: &Layout, manifest: &Manifest, arch: Arch) -> Result<Vec<String>> {
    let installed_helpers = [Helper::SevenZip, Helper::Innounp, Helper::Dark]
        .into_iter()
        .filter(|h| h.path(layout).is_some())
        .map(Helper::app)
        .collect::<Vec<_>>();
    let mut deps: Vec<String> = helpers(manifest, arch)?
        .into_iter()
        .filter(|h| !installed_helpers.contains(h))
        .map(str::to_owned)
        .collect();
    deps.extend(manifest.depends.iter().cloned());
    Ok(deps)
}

/// The helper apps (7zip, innounp, dark) the manifest's archives and scripts need.
fn helpers(manifest: &Manifest, arch: Arch) -> Result<BTreeSet<&'static str>> {
    let fields = manifest.fields(arch);
    let scripts = fields.scripts();
    let mut helpers = BTreeSet::new();
    for download in fields.downloads()? {
        if let Some(helper) =
            extract::helper(&download.url, &download.file_name, manifest.innosetup)
        {
            helpers.insert(helper.app());
        }
    }
    for (call, helper) in [
        ("Expand-7zipArchive", Helper::SevenZip),
        ("Expand-InnoArchive", Helper::Innounp),
        ("Expand-DarkArchive", Helper::Dark),
    ] {
        if scripts
            .to_ascii_lowercase()
            .contains(&call.to_ascii_lowercase())
        {
            helpers.insert(helper.app());
        }
    }
    Ok(helpers)
}

/// Downloads everything, then installs or updates each task in order. A task that fails (in
/// review, download or install) doesn't stop the others.
/// Returns how many tasks succeeded; failures are reported as they happen.
pub fn run(ctx: &Ctx, tasks: Vec<Task>, options: Options) -> Result<usize> {
    if tasks.is_empty() {
        return Ok(0);
    }
    let start = Instant::now();
    let mut ready = Vec::new();
    for task in tasks {
        match prepare(&task) {
            Ok((downloads, digest)) => ready.push((task, downloads, digest)),
            Err(err) => output::error(&err.context(format!("skipping '{}'", task.found.name))),
        }
    }

    let requests: Vec<Request> = ready
        .iter()
        .flat_map(|(task, downloads, _)| {
            downloads.iter().map(|download| Request {
                app: task.found.name.clone(),
                version: task.found.manifest.version.clone(),
                download: download.clone(),
                cookies: task.found.manifest.cookie.clone(),
            })
        })
        .collect();
    let download_options = download::Options {
        use_cache: options.use_cache,
        check_hash: options.check_hash,
    };
    // Where each task's downloads start in `requests`.
    let offsets: Vec<usize> = ready
        .iter()
        .scan(0, |offset, (_, downloads, _)| {
            let start = *offset;
            *offset += downloads.len();
            Some(start)
        })
        .collect();
    let planned: Vec<&Task> = ready.iter().map(|(task, _, _)| task).collect();
    let after = waits_for(&planned);
    let kept: Mutex<Vec<Option<Vec<String>>>> = Mutex::new(vec![None; ready.len()]);
    let mut succeeded = download::fetch_with(
        ctx.http()?,
        &ctx.layout.cache,
        &requests,
        download_options,
        |stream| {
            let apply_one = |i: usize| {
                let (task, downloads, approved_scripts) = &ready[i];
                let files = (offsets[i]..offsets[i] + downloads.len())
                    .map(|r| stream.wait(r))
                    .collect::<Result<Vec<_>>>();
                let applied = files
                    .and_then(|files| apply(ctx, task, &files, options, approved_scripts.clone()))
                    .map(|keep| {
                        *kept
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .get_mut(i)
                            .expect("one keep list per task") = Some(keep);
                    });
                report_failure(ctx, task, applied)
            };
            run_in_parallel(&after, apply_one)
        },
    );
    let plans = kept.into_inner().unwrap_or_else(PoisonError::into_inner);
    prune_successful(ctx, &planned, &plans, &mut succeeded);
    let done: Vec<Task> = ready
        .into_iter()
        .zip(succeeded)
        .filter_map(|((task, _, _), ok)| ok.then_some(task))
        .collect();

    summarize(start.elapsed(), &done);
    for task in &done {
        show_notes(ctx, task);
    }
    show_suggestions(ctx, &done);
    Ok(done.len())
}

/// How many apps install at once. Most of an install waits on the disk or on another program
/// (PowerShell, an installer), so a few at once overlap well without fighting over the CPU.
const PARALLEL_INSTALLS: usize = 4;

/// Prunes cached downloads for the apps that succeeded, with one cache listing for the whole
/// batch. A prune failure fails its app, as it did when pruning happened inside `apply`.
fn prune_successful(
    ctx: &Ctx,
    tasks: &[&Task],
    plans: &[Option<Vec<String>>],
    succeeded: &mut [bool],
) {
    if !succeeded.iter().any(|ok| *ok) {
        return;
    }
    match cache::list(&ctx.layout.cache) {
        Ok(entries) => {
            for (i, ok) in succeeded.iter_mut().enumerate() {
                if !*ok {
                    continue;
                }
                let task = tasks[i];
                let keep = plans[i].as_deref().unwrap_or_default();
                let keep: Vec<&str> = keep.iter().map(String::as_str).collect();
                if let Err(err) = cache::prune_from(&entries, &task.found.name, &keep) {
                    *ok = report_failure(ctx, task, Err(err));
                }
            }
        }
        Err(err) => {
            for (i, ok) in succeeded.iter_mut().enumerate() {
                if !*ok {
                    continue;
                }
                let task = tasks[i];
                *ok = report_failure(ctx, task, Err(anyhow::anyhow!("{err:#}")));
            }
        }
    }
}

/// Reports a task that failed; returns whether it succeeded.
fn report_failure(ctx: &Ctx, task: &Task, applied: Result<()>) -> bool {
    let Err(err) = applied else {
        return true;
    };
    let name = &task.found.name;
    // A failed first install leaves an empty folder behind; it holds nothing.
    if task.previous.is_none() {
        let _ = std::fs::remove_dir(ctx.layout.app(name));
    }
    let verb = if task.previous.is_some() {
        "update"
    } else {
        "install"
    };
    let mismatch = err.downcast_ref::<Mismatch>().is_some();
    output::error(&err.context(format!("failed to {verb} '{name}'")));
    if mismatch {
        output::hint(crate::mismatch::explain(ctx, &task.found));
    }
    false
}

/// For each task, the earlier tasks it must wait for, as installing one after the other would:
/// - the apps it depends on or whose helper (7zip, innounp, dark) it uses, when they are
///   installed or updated in the same run (the planner puts those first);
/// - apps that also run an installer or msiexec: Windows runs one installation at a time and
///   fails the others (error 1618), and a script's `msiexec` takes none of gelato's locks;
/// - apps that provide a command of the same name, so the one planned last owns it, as before.
fn waits_for(tasks: &[&Task]) -> Vec<Vec<usize>> {
    let names: Vec<String> = tasks
        .iter()
        .map(|t| t.found.name.to_ascii_lowercase())
        .collect();
    let installs: Vec<bool> = tasks.iter().map(|t| uses_windows_installer(t)).collect();
    let commands: Vec<BTreeSet<String>> = tasks
        .iter()
        .map(|t| {
            t.fields()
                .bins()
                .unwrap_or_default()
                .into_iter()
                .map(|b| b.name.to_lowercase())
                .collect()
        })
        .collect();
    tasks
        .iter()
        .enumerate()
        .map(|(i, task)| {
            let manifest = &task.found.manifest;
            let needs: Vec<String> = helpers(manifest, task.arch)
                .unwrap_or_default()
                .into_iter()
                .map(str::to_owned)
                .chain(
                    manifest
                        .depends
                        .iter()
                        .map(|d| lookup::Query::parse(d).map_or_else(|_| d.clone(), |q| q.name())),
                )
                .map(|n| n.to_ascii_lowercase())
                .collect();
            (0..i)
                .filter(|&j| {
                    needs.contains(&names[j])
                        || (installs[i] && installs[j])
                        || !commands[i].is_disjoint(&commands[j])
                })
                .collect()
        })
        .collect()
}

/// Whether installing (or, for an update, replacing) the app may start a Windows Installer
/// installation: a real installer or uninstaller, or a script that calls msiexec.
fn uses_windows_installer(task: &Task) -> bool {
    let runs = |fields: &Fields| {
        fields.installer.as_ref().is_some_and(|i| i.file.is_some())
            || fields
                .uninstaller
                .as_ref()
                .is_some_and(|i| i.file.is_some())
            || fields.scripts().to_ascii_lowercase().contains("msiexec")
    };
    runs(&task.fields())
        || task
            .previous
            .as_ref()
            .is_some_and(|p| runs(&p.manifest.fields(p.info.arch().unwrap_or(task.arch))))
}

/// Runs `job` for each index, up to [`PARALLEL_INSTALLS`] at once, each only once the jobs it
/// waits for (`after`) have finished. Returns each job's result, in index order.
fn run_in_parallel(after: &[Vec<usize>], job: impl Fn(usize) -> bool + Sync) -> Vec<bool> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Waiting,
        Running,
        Finished(bool),
    }
    let count = after.len();
    let states = Mutex::new(vec![State::Waiting; count]);
    let changed = Condvar::new();
    // The next job whose dependencies are done, if any; `None` from the outer `Option` once
    // nothing is left to start.
    let next = |states: &mut Vec<State>| -> Option<Option<usize>> {
        let mut waiting = false;
        for i in 0..count {
            if states[i] != State::Waiting {
                continue;
            }
            waiting = true;
            if after[i]
                .iter()
                .all(|&j| matches!(states[j], State::Finished(_)))
            {
                states[i] = State::Running;
                return Some(Some(i));
            }
        }
        waiting.then_some(None)
    };
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL_INSTALLS.min(count) {
            scope.spawn(|| {
                loop {
                    let mut guard = states.lock().unwrap_or_else(PoisonError::into_inner);
                    let i = loop {
                        match next(&mut guard) {
                            Some(Some(i)) => break i,
                            Some(None) => {
                                guard = changed.wait(guard).unwrap_or_else(PoisonError::into_inner);
                            }
                            None => return,
                        }
                    };
                    drop(guard);
                    // A panic fails this job (the panic message is already printed) instead of
                    // leaving it running forever, with everything that waits for it.
                    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(i)))
                        .unwrap_or(false);
                    states.lock().unwrap_or_else(PoisonError::into_inner)[i] = State::Finished(ok);
                    changed.notify_all();
                }
            });
        }
    });
    states
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .into_iter()
        .map(|s| s == State::Finished(true))
        .collect()
}

/// Held while linking or unlinking an app (shims, shortcuts, PATH) and while running a real
/// installer: apps that install at once must not race over a shim both provide, and Windows
/// runs one installer at a time.
static EXCLUSIVE: Mutex<()> = Mutex::new(());

fn exclusive_link(app: &App<'_>) -> Result<()> {
    let _exclusive = exclusive();
    app.link()
}

fn exclusive() -> std::sync::MutexGuard<'static, ()> {
    EXCLUSIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Installed 2 apps in 1.2s` (and updated, rolled back), then a line per app.
fn summarize(elapsed: Duration, done: &[Task]) {
    let (mut installed, mut updated, mut rolled_back) = (0, 0, 0);
    for task in done {
        match &task.previous {
            None => installed += 1,
            Some(p) if crate::version::is_newer(p.version(), &task.found.manifest.version) => {
                rolled_back += 1;
            }
            Some(_) => updated += 1,
        }
    }
    for (verb, count) in [
        ("Installed", installed),
        ("Updated", updated),
        ("Rolled back", rolled_back),
    ] {
        if count > 0 {
            output::summary(format!("{verb} {}", output::count(count, "app")), elapsed);
        }
    }
    for task in done {
        let version = &task.found.manifest.version;
        match &task.previous {
            Some(previous) => output::change(
                &Change::Updated,
                &task.found.name,
                format!("{} -> {version}", previous.version()),
            ),
            None => output::change(&Change::Added, &task.found.name, version),
        }
    }
}

/// The checks before a task's downloads start: administrator rights, then script approval.
/// Returns the downloads and the approved scripts' digest.
fn prepare(task: &Task) -> Result<(Vec<crate::manifest::Download>, Option<String>)> {
    let fields = task.fields();
    let downloads = fields.downloads()?;
    // An update also runs the installed version's uninstall scripts.
    let previous_needs_admin = task.previous.as_ref().is_some_and(|p| {
        let arch = p.info.arch().unwrap_or(task.arch);
        p.manifest.fields(arch).uninstall_needs_admin()
    });
    let verb = if task.previous.is_some() {
        "update"
    } else {
        "install"
    };
    ensure_elevated_if(
        fields.install_needs_admin() || previous_needs_admin,
        &task.found.name,
        verb,
    )?;
    let digest = approve_scripts(
        &task.found,
        &fields,
        task.previous.as_ref().map(|p| &p.info),
    )?;
    Ok((downloads, digest))
}

/// Stops early, before anything is downloaded or changed, when an app's scripts would refuse
/// to run without administrator rights and gelato doesn't have them.
fn ensure_elevated_if(needs_admin: bool, name: &str, verb: &str) -> Result<()> {
    ensure!(
        !needs_admin || sys::is_elevated(),
        "'{name}' needs administrator rights to {verb}: run gelato from a terminal opened \
         with \"Run as administrator\""
    );
    Ok(())
}

/// Asks before running scripts from outside Scoop's known buckets. Returns the digest of the
/// approved scripts, to record so an update with the same scripts doesn't ask again.
fn approve_scripts(
    found: &Found,
    fields: &Fields,
    previous: Option<&InstallInfo>,
) -> Result<Option<String>> {
    let scripts = fields.scripts();
    if scripts.is_empty() || found.trusted {
        return Ok(None);
    }
    let digest = script::digest(&scripts);
    if previous.and_then(|p| p.approved_scripts.as_deref()) == Some(digest.as_str()) {
        return Ok(Some(digest));
    }
    let source = found
        .bucket
        .as_deref()
        .or(found.url.as_deref())
        .unwrap_or("an unknown source");
    let listing = scripts
        .lines()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    output::warn(format!(
        "'{}' from {source} runs PowerShell scripts during install or uninstall:\n{listing}",
        found.name
    ));
    ensure!(
        output::can_ask(),
        "refusing to run unreviewed scripts without a terminal to ask on"
    );
    ensure!(
        output::confirm("Run these scripts?")?,
        "scripts not approved"
    );
    Ok(Some(digest))
}

/// Installs or updates one app whose downloads are in `files` (cache paths, in URL order).
/// Returns the cached versions to keep for this app.
fn apply(
    ctx: &Ctx,
    task: &Task,
    files: &[PathBuf],
    options: Options,
    approved_scripts: Option<String>,
) -> Result<Vec<String>> {
    let layout = &ctx.layout;
    let found = &task.found;
    let name = found.name.as_str();
    let app_dir = layout.app(name);
    let current = layout.current(name);
    let staging = app_dir.join(STAGING);
    recover(layout, name)?;

    let fields = task.fields();
    let downloads = fields.downloads()?;
    let file_names: Vec<String> = downloads.iter().map(|d| d.file_name.clone()).collect();
    let verb = if task.previous.is_some() {
        "Updating"
    } else {
        "Installing"
    };
    output::detail(format!(
        "{verb} {name} {} [{}]",
        found.manifest.version, task.arch
    ));
    let activity = output::activity(format!("{name} {}", found.manifest.version));

    // Fail early: an update can't replace a running app (checked again before the swap).
    if task.previous.is_some() {
        ensure_not_running(layout, name)?;
    }

    // 1. Stage the new version next to the old one.
    if let Err(err) = stage(
        layout,
        &staging,
        task,
        files,
        &file_names,
        options.use_cache,
        &activity,
    ) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }

    // 2. Take the old version out of the system.
    let cmd = if task.previous.is_some() {
        "update"
    } else {
        "install"
    };
    if let Some(previous) = &task.previous {
        // Its uninstaller can't be undone: check first that the swap will be able to move it.
        // Only relink if `unlink` actually ran; otherwise existing persist links (or unsaved
        // edits that broke a hard link) stay untouched.
        let mut unlinked = false;
        let result = ensure_not_running(layout, name)
            .and_then(|()| ensure_movable(&app_dir).map_err(|err| in_use_error(layout, name, err)))
            .and_then(|()| {
                uninstall_hooks_and_unlink(ctx, previous, "update", &activity, &mut unlinked)
            });
        if let Err(err) = result {
            if unlinked {
                relink(ctx, previous);
            }
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err);
        }
    }

    // 3. Swap.
    if let Err(err) = swap(&app_dir) {
        if let Some(previous) = &task.previous {
            relink(ctx, previous);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(in_use_error(layout, name, err));
    }

    // 4. Integrate the new version; on failure put the old one back.
    let integrated = integrate(ctx, task, &file_names, cmd, &activity).and_then(|()| {
        let previous_info = task.previous.as_ref().map_or_default(|p| p.info.clone());
        let info = InstallInfo {
            // An update keeps whether the app was asked for.
            dependency: task
                .previous
                .as_ref()
                .map_or(task.dependency, |p| p.info.dependency),
            bucket: found.bucket.clone(),
            architecture: Some(task.arch.as_str().to_owned()),
            url: found.url.clone(),
            approved_scripts,
            ..previous_info
        };
        std::fs::write(current.join(MANIFEST_FILE), &found.json)?;
        write_json(&current.join(INFO_FILE), &info)?;
        record_previous(task, &app_dir.join(BACKUP), &current)
    });
    let kept_version = match integrated {
        Ok(version) => version,
        Err(err) => return Err(roll_back(ctx, task, err)),
    };

    // 5. Tidy up: the old version and Scoop's version folders. Cached downloads are pruned
    // once for the whole batch by `run`, keeping this version and the one `rollback` goes
    // back to.
    if task.previous.is_some() {
        activity.step("removing the old version");
    }
    remove_all_but_current(&app_dir)?;
    let mut keep: Vec<String> = kept_version.into_iter().collect();
    if options.use_cache {
        keep.push(found.manifest.version.clone());
    }
    Ok(keep)
}

/// Records the version an update replaced in `current`, for `rollback`. Reinstalling the same
/// version keeps the record that version had. Returns the recorded version.
fn record_previous(task: &Task, backup: &Path, current: &Path) -> Result<Option<String>> {
    let Some(replaced) = &task.previous else {
        return Ok(None);
    };
    let record = if replaced.version() == task.found.manifest.version {
        match read_previous(backup) {
            Ok(record) => record,
            Err(err) => {
                output::warn(format!("{err:#}"));
                None
            }
        }
    } else {
        Some(Previous {
            manifest: serde_json::from_str(replaced.json.trim_start_matches('\u{feff}'))?,
            install: replaced.info.clone(),
        })
    };
    let Some(record) = record else {
        return Ok(None);
    };
    write_json(&current.join(PREVIOUS_FILE), &record)?;
    Ok(record.version().map(str::to_owned))
}

/// Moves `.new` into place as `current`, the old version (if any) to `.old`. On failure the old
/// version is back in `current`; a crash between the renames is repaired by `recover`.
fn swap(app_dir: &Path) -> Result<()> {
    let current = app_dir.join("current");
    let backup = app_dir.join(BACKUP);
    let had_current = std::fs::symlink_metadata(&current).is_ok();
    if had_current {
        rename_retrying(&current, &backup)?;
    }
    if let Err(err) = rename_retrying(&app_dir.join(STAGING), &current) {
        if had_current {
            rename_retrying(&backup, &current).with_context(|| {
                format!(
                    "can't put the previous version back from {}",
                    backup.display()
                )
            })?;
        }
        return Err(err).context("can't move the new version into place");
    }
    Ok(())
}

/// Checks that `current` can be moved, by renaming it to `.old` and back: a file open in it (an
/// editor, an Explorer window) prevents that. Should the way back fail, `recover` repairs it.
fn ensure_movable(app_dir: &Path) -> Result<()> {
    let current = app_dir.join("current");
    let backup = app_dir.join(BACKUP);
    rename_retrying(&current, &backup)?;
    rename_retrying(&backup, &current)
        .with_context(|| format!("can't move {} back", current.display()))
}

/// Undoes a failed integration: removes the new version and puts the previous one back.
fn roll_back(ctx: &Ctx, task: &Task, err: anyhow::Error) -> anyhow::Error {
    let layout = &ctx.layout;
    let name = task.found.name.as_str();
    let current = layout.current(name);
    let app = App {
        layout,
        name,
        manifest: &task.found.manifest,
        arch: task.arch,
        dir: &current,
    };
    let _ = {
        let _exclusive = exclusive();
        app.unlink()
    };
    let _ = std::fs::remove_dir_all(&current);
    if let Some(previous) = &task.previous
        && rename_retrying(&layout.app(name).join(BACKUP), &current).is_ok()
    {
        relink(ctx, previous);
        return err.context(format!("rolled back to {name} {}", previous.version()));
    }
    err
}

/// Copies (or links) the downloads into `.new` and extracts them there.
fn stage(
    layout: &Layout,
    staging: &Path,
    task: &Task,
    files: &[PathBuf],
    file_names: &[String],
    use_cache: bool,
    activity: &Activity,
) -> Result<()> {
    if staging.exists() {
        std::fs::remove_dir_all(staging)?;
    }
    std::fs::create_dir_all(staging)?;
    for (cached, file_name) in files.iter().zip(file_names) {
        let target = staging.join(file_name);
        if use_cache {
            if std::fs::hard_link(cached, &target).is_err() {
                std::fs::copy(cached, &target)
                    .with_context(|| format!("can't copy {}", cached.display()))?;
            }
        } else {
            std::fs::rename(cached, &target)
                .or_else(|_| std::fs::copy(cached, &target).map(|_| ()))?;
        }
    }
    let fields = task.fields();
    let mut archive_index = 0;
    for file_name in file_names {
        let Some(method) = extract::method(file_name, task.found.manifest.innosetup) else {
            continue;
        };
        let extract_to = fields
            .extract_to
            .get(archive_index)
            .map_or("", String::as_str);
        let dest = extract::safe_join(staging, extract_to)?;
        let extract_dir = fields.extract_dir.get(archive_index).map(String::as_str);
        activity.step(format!("extracting {file_name}"));
        let progress = |done, total| activity.items(done, total);
        extract::extract(
            layout,
            method,
            &staging.join(file_name),
            &dest,
            extract_dir,
            &progress,
        )?;
        archive_index += 1;
    }
    Ok(())
}

/// Runs the install hooks and links the app, with `$dir` = `current`.
fn integrate(
    ctx: &Ctx,
    task: &Task,
    file_names: &[String],
    cmd: &str,
    activity: &Activity,
) -> Result<()> {
    let layout = &ctx.layout;
    let found = &task.found;
    let dir = layout.current(&found.name);
    let fields = task.fields();
    let cx = script::Context {
        layout,
        app: &found.name,
        version: &found.manifest.version,
        dir: &dir,
        arch: task.arch,
        bucket: found.bucket.as_deref(),
        cmd,
        manifest_json: &found.json,
        file_names,
        urls: &fields.url,
    };
    let app = App {
        layout,
        name: &found.name,
        manifest: &found.manifest,
        arch: task.arch,
        dir: &dir,
    };
    hook(activity, "pre_install", &fields.pre_install, &cx)?;
    if let Some(installer) = &fields.installer {
        run_installer(activity, &app, installer, file_names.first(), false)?;
        hook(activity, "installer", &installer.script, &cx)?;
    }
    activity.step("linking");
    exclusive_link(&app)?;
    hook(activity, "post_install", &fields.post_install, &cx)?;
    Ok(())
}

/// Removes an installed app: hooks, links, files, and with `purge` its persisted data and
/// leftover user-data folders (with confirmation unless `yes` is set).
pub fn uninstall(ctx: &Ctx, app: &Installed, purge: bool, yes: bool) -> Result<()> {
    let layout = &ctx.layout;
    let arch = app.info.arch().unwrap_or_else(Arch::system);
    ensure_elevated_if(
        app.manifest.fields(arch).uninstall_needs_admin(),
        &app.name,
        "uninstall",
    )?;
    ensure_not_running(layout, &app.name)?;
    // The app's folder leaves in one rename, after the uninstall steps; check first that it
    // can, so a file in use stops the uninstall before anything is undone.
    let app_dir = layout.app(&app.name);
    let trash = tempfile::Builder::new()
        .prefix(TRASH)
        .tempdir_in(layout.apps())?;
    let trashed = trash.path().join(&app.name);
    rename_retrying(&app_dir, &trashed)
        .and_then(|()| rename_retrying(&trashed, &app_dir))
        .map_err(|err| in_use_error(layout, &app.name, err.into()))?;

    let activity = output::activity(format!("{} {}", app.name, app.version()));
    let mut unlinked = false;
    uninstall_hooks_and_unlink(ctx, app, "uninstall", &activity, &mut unlinked)?;
    activity.step("removing files");
    rename_retrying(&app_dir, &trashed)
        .map_err(|err| in_use_error(layout, &app.name, err.into()))?;
    let leftover = trash.path().to_path_buf();
    if let Err(err) = trash.close() {
        output::warn(format!(
            "couldn't remove all of {}: {err}",
            leftover.display()
        ));
    }
    let fields = app.manifest.fields(arch);
    hand_over_commands(layout, &fields.bins().unwrap_or_default());
    let cx = script_context(layout, app, arch, "uninstall", &fields.url);
    hook(&activity, "post_uninstall", &fields.post_uninstall, &cx)?;
    if purge {
        let persist = layout.persist(&app.name);
        if persist.exists() {
            std::fs::remove_dir_all(&persist)
                .with_context(|| format!("can't remove {}", persist.display()))?;
        }
        purge_leftovers(layout, app, arch, yes)?;
    }
    cache::prune(&layout.cache, &app.name, &[])?;
    Ok(())
}

/// Scans standard user-data folders for leftovers belonging to `app` and removes them after
/// confirmation (or immediately when `yes` is set). Non-interactive runs without `yes` only
/// report what was found so nothing is deleted unexpectedly.
fn purge_leftovers(layout: &Layout, app: &Installed, arch: Arch, yes: bool) -> Result<()> {
    let still_installed = Installed::all(layout).unwrap_or_default();
    let found = crate::leftovers::find(app, arch, &still_installed);
    if found.is_empty() {
        return Ok(());
    }
    output::info(format!("Found leftover data for '{}':", app.name));
    for item in &found {
        output::info(format!(
            "  {} ({})",
            item.path.display(),
            cache::human_size(item.size)
        ));
    }
    let remove = if yes {
        true
    } else if output::can_ask() {
        output::confirm("Remove these?")?
    } else {
        output::info("Run with --purge --yes to remove them non-interactively");
        false
    };
    if !remove {
        return Ok(());
    }
    for item in &found {
        let result = if item.path.is_dir() {
            std::fs::remove_dir_all(&item.path)
        } else {
            std::fs::remove_file(&item.path)
        };
        if let Err(err) = result {
            output::warn(format!("couldn't remove {}: {err}", item.path.display()));
        }
    }
    Ok(())
}

/// Points the commands an uninstalled app provided at another installed app that provides
/// them too, as Scoop does. A failure only costs the shim, so it is a warning.
fn hand_over_commands(layout: &Layout, bins: &[crate::manifest::Bin]) {
    let mut installed: Option<Vec<Installed>> = None;
    for bin in bins {
        let name = bin.name.to_lowercase();
        if link::shim_exists(layout, &name) {
            continue;
        }
        let apps = match &installed {
            Some(apps) => apps,
            None => match Installed::all(layout) {
                Ok(apps) => installed.insert(apps),
                Err(_) => return,
            },
        };
        if let Some(next) = link::first_provider(apps, &name) {
            match link::shim_provider(layout, next, &name) {
                Ok(target) => output::info(format!("'{name}' now runs {}'s {target}", next.name)),
                Err(err) => output::warn(format!("can't point '{name}' at {}: {err:#}", next.name)),
            }
        }
    }
}

/// The uninstall half shared by updates and uninstalls: `pre_uninstall`, the uninstaller,
/// unlinking. (`post_uninstall` runs once the files are gone.)
fn uninstall_hooks_and_unlink(
    ctx: &Ctx,
    app: &Installed,
    cmd: &str,
    activity: &Activity,
    unlinked: &mut bool,
) -> Result<()> {
    let layout = &ctx.layout;
    let arch = app.info.arch().unwrap_or_else(Arch::system);
    let fields = app.manifest.fields(arch);
    if fields.has_scripts()
        && app
            .info
            .bucket
            .as_deref()
            .is_none_or(|b| !is_trusted_bucket(ctx, b))
    {
        let found = found_for_installed(app);
        approve_scripts(&found, &fields, Some(&app.info))?;
    }
    let cx = script_context(layout, app, arch, cmd, &fields.url);
    hook(activity, "pre_uninstall", &fields.pre_uninstall, &cx)?;
    let linked = App {
        layout,
        name: &app.name,
        manifest: &app.manifest,
        arch,
        dir: &app.dir,
    };
    if let Some(uninstaller) = &fields.uninstaller {
        run_installer(activity, &linked, uninstaller, None, true)?;
        hook(activity, "uninstaller", &uninstaller.script, &cx)?;
    }
    activity.step("unlinking");
    {
        let _exclusive = exclusive();
        *unlinked = true;
        linked.unlink()?;
    }
    if cmd == "update" {
        hook(activity, "post_uninstall", &fields.post_uninstall, &cx)?;
    }
    Ok(())
}

/// Runs a hook's script lines, naming the hook on the activity line.
fn hook(activity: &Activity, name: &str, lines: &[String], cx: &script::Context<'_>) -> Result<()> {
    if !lines.is_empty() {
        activity.step(format!("running {name} script"));
    }
    script::run(name, lines, cx)
}

fn script_context<'a>(
    layout: &'a Layout,
    app: &'a Installed,
    arch: Arch,
    cmd: &'a str,
    urls: &'a [String],
) -> script::Context<'a> {
    script::Context {
        layout,
        app: &app.name,
        version: app.version(),
        dir: &app.dir,
        arch,
        bucket: app.info.bucket.as_deref(),
        cmd,
        manifest_json: &app.json,
        file_names: &[],
        urls,
    }
}

fn found_for_installed(app: &Installed) -> Found {
    Found {
        name: app.name.clone(),
        bucket: app.info.bucket.clone(),
        url: app.info.url.clone(),
        manifest: app.manifest.clone(),
        json: app.json.clone(),
        trusted: false,
    }
}

fn is_trusted_bucket(ctx: &Ctx, name: &str) -> bool {
    crate::bucket::Bucket::find(&ctx.layout, name)
        .ok()
        .flatten()
        .is_some_and(|b| ctx.trusts(&b))
}

/// Best-effort re-linking of a version that is being restored.
fn relink(ctx: &Ctx, app: &Installed) {
    let arch = app.info.arch().unwrap_or_else(Arch::system);
    let linked = App {
        layout: &ctx.layout,
        name: &app.name,
        manifest: &app.manifest,
        arch,
        dir: &app.dir,
    };
    if let Err(err) = exclusive_link(&linked) {
        output::warn(format!("couldn't fully restore '{}': {err:#}", app.name));
    }
}

/// Runs `installer.file`/`uninstaller.file` with its `args`, like Scoop's `Invoke-Installer`.
fn run_installer(
    activity: &Activity,
    app: &App<'_>,
    installer: &Installer,
    first_download: Option<&String>,
    uninstall: bool,
) -> Result<()> {
    if installer.file.is_none() && installer.args.is_empty() {
        return Ok(());
    }
    let file = installer
        .file
        .as_ref()
        .or(first_download)
        .context("the manifest's installer names no file")?;
    let program = extract::safe_join(app.dir, file)
        .context("the installer must be inside the app directory")?;
    ensure!(
        program.is_file(),
        "installer {} is missing",
        program.display()
    );
    let args: Vec<String> = installer.args.iter().map(|a| app.substitute(a)).collect();
    let kind = if uninstall {
        "uninstaller"
    } else {
        "installer"
    };
    activity.step(format!("running the {kind}"));
    let mut command = if program
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ps1"))
    {
        let mut c = Command::new(script::powershell(app.layout));
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&program);
        c
    } else {
        Command::new(&program)
    };
    crate::env::apply_to(&mut command, app.layout);
    for arg in &args {
        // NSIS reads `/D=` raw: quoting a path with spaces would break it.
        if arg.starts_with("/D=") {
            std::os::windows::process::CommandExt::raw_arg(&mut command, arg);
        } else {
            command.arg(arg);
        }
    }
    let _exclusive = exclusive();
    // An installer may be (or start) Windows Installer: not alongside msiexec unpacking an MSI.
    let _msiexec = sys::NamedLock::acquire(extract::MSIEXEC_LOCK)?;
    let status = script::run_showing_output(&mut command, &format!("{kind} for {}", app.name))
        .with_context(|| format!("can't run {}", program.display()))?;
    ensure!(status.success(), "{} failed ({status})", program.display());
    if !uninstall && !installer.keep {
        let _ = std::fs::remove_file(&program);
    }
    Ok(())
}

/// Refuses to touch an app while one of its programs runs.
fn ensure_not_running(layout: &Layout, name: &str) -> Result<()> {
    let running = sys::processes_under(&layout.app(name))?;
    if running.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = running
        .iter()
        .map(|(pid, path)| format!("  {} (pid {pid})", path.display()))
        .collect();
    bail!(
        "'{name}' is running; close it and try again:\n{}",
        list.join("\n")
    )
}

fn in_use_error(layout: &Layout, name: &str, err: anyhow::Error) -> anyhow::Error {
    let hint = sys::processes_under(&layout.app(name))
        .ok()
        .filter(|p| !p.is_empty())
        .map_or_else(
            || {
                ": a file in it is in use (close the app, or Explorer windows showing it)"
                    .to_owned()
            },
            |p| {
                let list: Vec<String> = p
                    .iter()
                    .map(|(pid, path)| format!("  {} (pid {pid})", path.display()))
                    .collect();
                format!(": in use by\n{}", list.join("\n"))
            },
        );
    err.context(format!("can't replace '{name}'{hint}"))
}

/// Prefix of the folders in `apps` that uninstalled apps are moved into to be deleted.
const TRASH: &str = ".gelato-trash-";

/// How long [`rename_retrying`] waits in all before giving up on a file in use.
const RENAME_PATIENCE: Duration = Duration::from_millis(1500);

/// Renames, retrying for a moment while something holds a file open. Antivirus scanners and the
/// search indexer open files right after they are written, and Windows won't move a folder
/// while a file in it is open; those handles go away within moments, a running app's don't.
fn rename_retrying(from: &Path, to: &Path) -> std::io::Result<()> {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION
    const IN_USE: [i32; 2] = [5, 32];
    let deadline = Instant::now() + RENAME_PATIENCE;
    let mut delay = Duration::from_millis(25);
    loop {
        match std::fs::rename(from, to) {
            Err(err)
                if err
                    .raw_os_error()
                    .is_some_and(|code| IN_USE.contains(&code))
                    && Instant::now() + delay < deadline =>
            {
                std::thread::sleep(delay);
                delay *= 2;
            }
            result => return result,
        }
    }
}

/// Repairs an interrupted transaction: restores `.old` if `current` is missing, drops leftovers.
fn recover(layout: &Layout, name: &str) -> Result<()> {
    let app_dir = layout.app(name);
    let current = layout.current(name);
    let backup = app_dir.join(BACKUP);
    if backup.exists() && !current.exists() {
        rename_retrying(&backup, &current).context("can't restore the previous version")?;
    }
    for leftover in [app_dir.join(STAGING), backup] {
        if leftover.exists() || std::fs::symlink_metadata(&leftover).is_ok() {
            std::fs::remove_dir_all(&leftover)
                .with_context(|| format!("can't remove {}", leftover.display()))?;
        }
    }
    Ok(())
}

/// Brings `apps\<app>` to gelato's shape: finishes an interrupted transaction, turns Scoop's
/// `current` junction into the real directory (shims and shortcuts already point at
/// `current`, so nothing else changes) and deletes old versions.
pub fn tidy(layout: &Layout, name: &str) -> Result<()> {
    recover(layout, name)?;
    let current = layout.current(name);
    if std::fs::symlink_metadata(&current).is_ok_and(|m| m.is_symlink())
        || junction::exists(&current).unwrap_or(false)
    {
        let target = junction::get_target(&current)
            .with_context(|| format!("can't read {}", current.display()))?;
        // A version folder of this app, nothing else: the rename below moves it.
        ensure!(
            crate::link::is_within(&target, &layout.app(name)) && target.exists(),
            "{} points outside the app's folder",
            current.display()
        );
        ensure_not_running(layout, name)?;
        junction::delete(&current)?;
        std::fs::remove_dir(&current)?;
        if let Err(err) = rename_retrying(&target, &current) {
            junction::create(&target, &current)?;
            return Err(in_use_error(layout, name, err.into()));
        }
    }
    remove_all_but_current(&layout.app(name))
}

/// Deletes everything in `apps\<app>` but `current`: `.old` and Scoop's version folders.
fn remove_all_but_current(app_dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(app_dir)? {
        let entry = entry?;
        if entry.file_name() == "current" {
            continue;
        }
        let path = entry.path();
        let result = if entry.file_type()?.is_dir() || entry.file_type()?.is_symlink() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(err) = result {
            output::warn(format!("couldn't remove {}: {err}", path.display()));
        }
    }
    Ok(())
}

fn show_notes(ctx: &Ctx, task: &Task) {
    if task.found.manifest.notes.is_empty() || output::quiet() {
        return;
    }
    let dir = ctx.layout.current(&task.found.name);
    let app = App {
        layout: &ctx.layout,
        name: &task.found.name,
        manifest: &task.found.manifest,
        arch: task.arch,
        dir: &dir,
    };
    output::info(format!("\nNotes for {}:", task.found.name));
    for line in task.found.manifest.notes.iter() {
        output::info(format!("  {}", app.substitute(line)));
    }
}

fn show_suggestions(ctx: &Ctx, done: &[Task]) {
    if done.iter().all(|t| t.found.manifest.suggest.is_empty()) {
        return;
    }
    let installed: std::collections::HashSet<String> = crate::installed::app_dirs(&ctx.layout)
        .unwrap_or_default()
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    for task in done {
        for (feature, apps) in &task.found.manifest.suggest {
            let names: Vec<String> = apps
                .iter()
                .map(|a| lookup::Query::parse(a).map_or_else(|_| a.clone(), |q| q.name()))
                .collect();
            if !names
                .iter()
                .any(|n| installed.contains(&n.to_ascii_lowercase()))
            {
                output::info(format!(
                    "'{}' suggests installing {} ({feature})",
                    task.found.name,
                    apps.join(" or ")
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> (tempfile::TempDir, Layout) {
        let root = tempfile::tempdir().unwrap();
        let layout = Layout {
            root: root.path().to_path_buf(),
            cache: root.path().join("cache"),
        };
        (root, layout)
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn tidy_turns_scoops_junction_into_the_real_folder() {
        let (_root, layout) = scratch();
        let app = layout.app("demo");
        std::fs::create_dir_all(app.join("1.0")).unwrap();
        std::fs::write(app.join("1.0").join("demo.exe"), b"new").unwrap();
        std::fs::create_dir_all(app.join("0.9")).unwrap();
        junction::create(app.join("1.0"), layout.current("demo")).unwrap();

        tidy(&layout, "demo").unwrap();

        let current = layout.current("demo");
        assert!(!junction::exists(&current).unwrap_or(false));
        assert_eq!(std::fs::read(current.join("demo.exe")).unwrap(), b"new");
        assert_eq!(entries(&app), ["current"]);
    }

    /// Opens `path` the way an antivirus scanner might: sharing nothing, not even delete.
    fn hold(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    #[test]
    fn renames_wait_for_a_file_to_be_closed() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        std::fs::create_dir(&from).unwrap();
        std::fs::write(from.join("file"), b"x").unwrap();

        let held = hold(&from.join("file"));
        let start = Instant::now();
        let err = rename_retrying(&from, &dir.path().join("to")).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(5), "{err}");
        assert!(start.elapsed() >= RENAME_PATIENCE / 2);

        let released = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        rename_retrying(&from, &dir.path().join("to")).unwrap();
        released.join().unwrap();
        assert!(dir.path().join("to").join("file").is_file());
    }

    #[test]
    fn a_new_version_that_cant_move_leaves_the_old_one_in_place() {
        let (_root, layout) = scratch();
        let app = layout.app("demo");
        std::fs::create_dir_all(layout.current("demo")).unwrap();
        std::fs::write(layout.current("demo").join("demo.exe"), b"old").unwrap();
        std::fs::create_dir_all(app.join(STAGING)).unwrap();
        std::fs::write(app.join(STAGING).join("demo.exe"), b"new").unwrap();

        let held = hold(&app.join(STAGING).join("demo.exe"));
        let err = swap(&app).unwrap_err();
        drop(held);

        assert!(format!("{err:#}").contains("new version"), "{err:#}");
        assert_eq!(
            std::fs::read(layout.current("demo").join("demo.exe")).unwrap(),
            b"old"
        );
        assert_eq!(entries(&app), [STAGING, "current"]);

        swap(&app).unwrap();
        assert_eq!(
            std::fs::read(layout.current("demo").join("demo.exe")).unwrap(),
            b"new"
        );
        assert_eq!(entries(&app), [BACKUP, "current"]);
    }

    #[test]
    fn recover_restores_the_backup_after_an_interrupted_swap() {
        let (_root, layout) = scratch();
        let app = layout.app("demo");
        std::fs::create_dir_all(app.join(BACKUP)).unwrap();
        std::fs::write(app.join(BACKUP).join("demo.exe"), b"old").unwrap();
        std::fs::create_dir_all(app.join(STAGING)).unwrap();

        recover(&layout, "demo").unwrap();

        assert_eq!(
            std::fs::read(layout.current("demo").join("demo.exe")).unwrap(),
            b"old"
        );
        assert_eq!(entries(&app), ["current"]);
    }
}
