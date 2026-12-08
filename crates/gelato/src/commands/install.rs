use std::collections::HashSet;
use std::time::Instant;

use anyhow::{Result, bail};

use crate::cli::FetchArgs;
use crate::ctx::Ctx;
use crate::download::{self, Request};
use crate::install::{self, Options};
use crate::installed::Installed;
use crate::lookup;
use crate::output::{self, Change};

use super::update;

pub fn install(ctx: &Ctx, apps: &[String], independent: bool, fetch: &FetchArgs) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    update::auto_update(ctx, fetch.no_self_update)?;
    let options = Options {
        use_cache: !fetch.no_cache,
        check_hash: !fetch.skip_hash_check,
        independent,
        arch: fetch.arch,
    };
    let tasks = install::plan_install(ctx, apps, options)?;
    let wanted = tasks.len();
    let done = install::run(ctx, tasks, options)?;
    if done < wanted {
        bail!(
            "{} of {} failed",
            wanted - done,
            output::count(wanted, "app")
        );
    }
    Ok(())
}

/// `uninstall`: the named apps, then the dependencies they were the last to need.
pub fn uninstall(ctx: &Ctx, apps: &[String], purge: bool, yes: bool) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    let start = Instant::now();
    let mut removed = Vec::new();
    let mut failed = 0;
    warn_dependents(ctx, apps);
    for name in apps {
        let result = Installed::get(&ctx.layout, name).and_then(|app| {
            install::uninstall(ctx, &app, purge, yes)?;
            Ok(app)
        });
        match result {
            Ok(app) => removed.push(app),
            Err(err) => {
                failed += 1;
                output::error(&err.context(format!("failed to uninstall '{name}'")));
            }
        }
    }
    let needed: HashSet<String> = removed.iter().flat_map(install::needs).collect();
    failed += remove_unneeded(ctx, Some(needed), &mut removed);
    if !removed.is_empty() {
        output::summary(
            format!("Uninstalled {}", output::count(removed.len(), "app")),
            start.elapsed(),
        );
        for app in &removed {
            output::change(&Change::Removed, &app.name, app.version());
        }
    }
    if failed > 0 {
        bail!(
            "{failed} of {} failed",
            output::count(removed.len() + failed, "app")
        );
    }
    Ok(())
}

/// Warns when apps that stay installed need one of the apps being uninstalled.
fn warn_dependents(ctx: &Ctx, names: &[String]) {
    let Ok(installed) = Installed::all(&ctx.layout) else {
        return;
    };
    let leaving: HashSet<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
    for name in &leaving {
        let dependents: Vec<String> = installed
            .iter()
            .filter(|app| !leaving.contains(&app.name.to_ascii_lowercase()))
            .filter(|app| install::needs(app).contains(name))
            .map(|app| format!("'{}'", app.name))
            .collect();
        if !dependents.is_empty() {
            output::warn(format!(
                "'{name}' is needed by {}, which may stop working",
                dependents.join(", ")
            ));
        }
    }
}

/// Uninstalls apps that were installed as dependencies and that no installed app needs
/// anymore; with `among`, only those apps (and in turn what they needed). Adds them to
/// `removed`; returns how many failed.
pub fn remove_unneeded(
    ctx: &Ctx,
    mut among: Option<HashSet<String>>,
    removed: &mut Vec<Installed>,
) -> usize {
    let mut failed = 0;
    let mut tried = HashSet::new();
    // Removing one can leave its own dependencies unneeded: repeat until nothing changes.
    loop {
        let Ok(installed) = Installed::all(&ctx.layout) else {
            return failed;
        };
        let needed: HashSet<String> = installed.iter().flat_map(install::needs).collect();
        let unneeded: Vec<Installed> = installed
            .into_iter()
            .filter(|app| {
                let key = app.name.to_ascii_lowercase();
                app.info.dependency
                    && !needed.contains(&key)
                    && !tried.contains(&key)
                    && among.as_ref().is_none_or(|among| among.contains(&key))
            })
            .collect();
        if unneeded.is_empty() {
            return failed;
        }
        for app in unneeded {
            tried.insert(app.name.to_ascii_lowercase());
            match install::uninstall(ctx, &app, false, false) {
                Ok(()) => {
                    if let Some(among) = &mut among {
                        among.extend(install::needs(&app));
                    }
                    removed.push(app);
                }
                Err(err) => {
                    failed += 1;
                    output::error(&err.context(format!(
                        "failed to uninstall '{}', which nothing needs anymore",
                        app.name
                    )));
                }
            }
        }
    }
}

/// `download`: fetch and verify into the cache only.
pub fn download(ctx: &Ctx, apps: &[String], force: bool, fetch: &FetchArgs) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    update::auto_update(ctx, fetch.no_self_update)?;
    let mut requests = Vec::new();
    for query in apps {
        let found = lookup::find(ctx, query)?;
        let preferred = ctx.arch(fetch.arch)?;
        let Some(arch) = found.manifest.supported_arch(preferred) else {
            bail!("'{}' doesn't support {preferred}", found.name);
        };
        for download in found.manifest.fields(arch).downloads()? {
            requests.push(Request {
                app: found.name.clone(),
                version: found.manifest.version.clone(),
                download,
                cookies: found.manifest.cookie.clone(),
            });
        }
    }
    let options = download::Options {
        use_cache: !force && !fetch.no_cache,
        check_hash: !fetch.skip_hash_check,
    };
    let results = download::fetch(ctx.http()?, &ctx.layout.cache, &requests, options);
    let mut failed = 0;
    for (request, result) in requests.iter().zip(results) {
        match result {
            Ok(path) => anstream::println!("{}", path.display()),
            Err(err) => {
                failed += 1;
                output::error(&err.context(format!("failed to download '{}'", request.app)));
            }
        }
    }
    if failed > 0 {
        bail!(
            "{failed} of {} failed",
            output::count(requests.len(), "download")
        );
    }
    Ok(())
}
