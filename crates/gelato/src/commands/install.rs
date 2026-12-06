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

pub fn uninstall(ctx: &Ctx, apps: &[String], purge: bool, yes: bool) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    let start = Instant::now();
    let mut removed = Vec::new();
    let mut failed = 0;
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
        bail!("{failed} of {} failed", output::count(apps.len(), "app"));
    }
    Ok(())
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
