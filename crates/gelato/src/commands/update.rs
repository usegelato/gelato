use std::time::Instant;

use anyhow::{Result, bail};

use crate::bucket::Bucket;
use crate::ctx::Ctx;
use crate::install::{self, Options};
use crate::lookup;
use crate::output;
use crate::selfupdate;
use crate::version;

/// Buckets older than this get fetched before `install`, as in Scoop.
const STALE_AFTER: jiff::SignedDuration = jiff::SignedDuration::from_hours(3);

/// `update`: gelato and the buckets without arguments, else the named (or all) apps.
pub fn run(ctx: &Ctx, apps: &[String], all: bool, force: bool, options: Options) -> Result<()> {
    let _lock = ctx.layout.lock()?;
    if apps.is_empty() && !all {
        if let Err(err) = selfupdate::update(ctx) {
            output::warn(format!("{err:#}"));
        }
        return update_buckets(ctx);
    }
    auto_update(ctx, false)?;

    let mut tasks = Vec::new();
    // Apps that can't be updated don't stop the others; they fail the command at the end.
    let mut unplanned = 0;
    for app in super::installed_apps(ctx, apps, all)? {
        if app.info.hold {
            output::info(format!(
                "'{}' is held at {}; skipping",
                app.name,
                app.version()
            ));
            continue;
        }
        let found = match lookup::for_installed(ctx, &app) {
            Ok(found) => found,
            Err(err) => {
                output::warn(format!("can't update '{}': {err:#}", app.name));
                continue;
            }
        };
        if !force && !version::is_newer(&found.manifest.version, app.version()) {
            if !all && !apps.iter().any(|a| a == "*") {
                output::info(format!("'{}' {} is up to date", app.name, app.version()));
            }
            continue;
        }
        let name = app.name.clone();
        match install::plan_update(ctx, app, found, options) {
            Ok(planned) => tasks.extend(planned),
            Err(err) => {
                unplanned += 1;
                output::error(&err.context(format!("can't update '{name}'")));
            }
        }
    }
    if tasks.is_empty() && unplanned == 0 {
        output::info("Everything is up to date");
        return Ok(());
    }
    let wanted = tasks.len() + unplanned;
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

/// Fetches every bucket in parallel and records the time, like `scoop update`.
pub fn update_buckets(ctx: &Ctx) -> Result<()> {
    let start = Instant::now();
    let buckets = Bucket::all(&ctx.layout)?;
    let results: Vec<(String, Result<bool>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = buckets
            .iter()
            .map(|bucket| {
                let bar = output::spinner(format!("Updating {}", bucket.name));
                scope.spawn(move || {
                    let result = bucket.update();
                    bar.finish_and_clear();
                    (bucket.name.clone(), result)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("bucket update panicked"))
            .collect()
    });

    let mut failed = 0;
    let mut changed = Vec::new();
    for (name, result) in results {
        match result {
            Ok(true) => changed.push(name),
            Ok(false) => {}
            Err(err) => {
                failed += 1;
                output::warn(format!("couldn't update bucket '{name}': {err:#}"));
            }
        }
    }
    output::summary(
        format!(
            "Updated {}",
            output::count(buckets.len() - failed, "bucket")
        ),
        start.elapsed(),
    );
    for name in changed {
        output::change(&output::Change::Updated, &name, "new manifests");
    }
    let mut config = crate::config::Config::load()?;
    config.set(
        "last_update",
        &jiff::ZonedDateTime::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.f%:z")
            .to_string(),
    );
    config.save()
}

/// Scoop updates itself and its buckets before installing when it last did so over 3 hours ago.
pub fn auto_update(ctx: &Ctx, skip: bool) -> Result<()> {
    if skip {
        return Ok(());
    }
    let last = ctx
        .config
        .get_str("last_update")
        .and_then(|s| s.parse::<jiff::Timestamp>().ok());
    let stale = last.is_none_or(|t| jiff::Timestamp::now().duration_since(t) > STALE_AFTER);
    if !stale {
        return Ok(());
    }
    if let Err(err) = selfupdate::update(ctx) {
        output::detail(format!("couldn't check for a gelato update: {err:#}"));
    }
    update_buckets(ctx)
}
